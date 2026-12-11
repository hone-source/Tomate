//! Reconciliación del estado real con el spec (sección 6): el motor compara cada objeto por
//! revisión, aplica lo que cambió, reporta la revisión aplicada y reintenta lo que falló con
//! espera creciente.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Instant;

use tomate_protocol::browser::ViewState;
use tomate_protocol::engine::{
    Capabilities, CoreToEngine, EngineSpec, EngineToCore, Id, ObjectRef, ObjectState, Rev, Secret,
};

use crate::ctx::{Ctx, Event, log};
use crate::destinations::DestHandle;
use crate::production::Production;
use crate::production::preview::PreviewLink;
use crate::scene;
use crate::sources::Source;
use crate::sources::web::BrowserLink;

use self::retry::{Retry, STABLE};
use self::sources::app_state;

mod destinations;
mod preview;
mod retry;
mod sources;

pub(crate) struct Engine {
    ctx: Arc<Ctx>,
    caps: Capabilities,
    spec: Option<EngineSpec>,
    prod: Option<Production>,
    generation: u64,
    canvas_rev: Option<Rev>,
    prod_retry: Retry,
    sources: HashMap<Id, Source>,
    source_retry: HashMap<Id, Retry>,
    dests: HashMap<Id, DestHandle>,
    /// Remotos de PipeWire de las fuentes de pantalla, entregados por el núcleo, con el node id
    /// de su sesión.
    remotes: HashMap<Id, (OwnedFd, u32)>,
    /// Stream keys de los destinos habilitados. Se olvidan al deshabilitarlos (regla 9).
    keys: HashMap<Id, Secret>,
    /// Enlace de medios con el browser-host, entregado por el núcleo.
    browser: Option<BrowserLink>,
    browser_gen: u64,
    /// Último estado de cada vista web en el enlace actual.
    web_states: HashMap<Id, ViewState>,
    /// Generación del canal de vista previa en `ctx.preview`.
    preview_gen: u64,
    preview_retry: Retry,
    /// Último estado reportado de cada objeto, para no repetir mensajes.
    reported: HashMap<ObjectRef, (Rev, ObjectState)>,
}

impl Engine {
    pub fn new(ctx: Arc<Ctx>, caps: Capabilities) -> Engine {
        Engine {
            ctx,
            caps,
            spec: None,
            prod: None,
            generation: 0,
            canvas_rev: None,
            prod_retry: Retry::default(),
            sources: HashMap::new(),
            source_retry: HashMap::new(),
            dests: HashMap::new(),
            remotes: HashMap::new(),
            keys: HashMap::new(),
            browser: None,
            browser_gen: 0,
            web_states: HashMap::new(),
            preview_gen: 0,
            preview_retry: Retry::default(),
            reported: HashMap::new(),
        }
    }

    pub fn handle(&mut self, ev: Event) {
        match ev {
            Event::Core(msg, fds) => self.handle_core(msg, fds),
            Event::AudioApps(apps) => self.ctx.send(&EngineToCore::AudioApps(apps)),
            Event::AppLinked { id, node, linked } => {
                let Some(s) = self
                    .sources
                    .get(&id)
                    .filter(|s| s.app_node.as_deref() == Some(node.as_str()))
                else {
                    return;
                };
                let rev = s.rev;
                self.report(ObjectRef::Source(id), rev, app_state(linked));
            }
            Event::SourceFailed { id, rev, reason } => self.source_failed(id, rev, reason),
            Event::SourceEnded { id, rev } => {
                if self.sources.get(&id).is_some_and(|s| s.rev == rev) {
                    let reason = "La reproducción terminó".to_string();
                    self.report(ObjectRef::Source(id), rev, ObjectState::Waiting { reason });
                }
            }
            Event::WebState {
                generation,
                view,
                state,
            } => {
                if generation != self.browser_gen || self.browser.is_none() {
                    return;
                }
                self.web_states.insert(view.clone(), state.clone());
                let Some(rev) = self.sources.get(&view).map(|s| s.rev) else {
                    return;
                };
                match state {
                    // La vista se retira y se vuelve a crear con la espera creciente de las
                    // fuentes: equivale a recargarla.
                    ViewState::Failed { reason } | ViewState::Crashed { reason } => {
                        self.web_states.remove(&view);
                        self.source_failed(view, rev, format!("página web: {reason}"));
                        self.reconcile();
                    }
                    _ => {
                        let st = self.web_status(&view);
                        self.report(ObjectRef::Source(view), rev, st);
                    }
                }
            }
            Event::BrowserClosed { generation, reason } => {
                if generation != self.browser_gen || self.browser.is_none() {
                    return;
                }
                log(format!("enlace con el browser-host cerrado: {reason}"));
                self.browser = None;
                self.web_states.clear();
                let web: Vec<_> = self.ctx.web.lock().unwrap().values().cloned().collect();
                for w in web {
                    w.detach();
                }
                self.report_web_sources();
            }
            Event::ProductionFailed { generation, reason } => {
                if generation == self.generation && self.prod.is_some() {
                    self.ctx
                        .error(Some(ObjectRef::Canvas), true, reason.clone());
                    let rev = self.canvas_rev.unwrap_or(0);
                    if self
                        .prod
                        .as_ref()
                        .is_some_and(|p| p.started.elapsed() > STABLE)
                    {
                        self.prod_retry = Retry::default();
                    }
                    self.teardown(Some("producción caída; se reintenta"));
                    self.prod_retry.fail(rev);
                    self.report(ObjectRef::Canvas, rev, ObjectState::Failed { reason });
                }
            }
            Event::PreviewClosed { generation, reason } => {
                if generation != self.preview_gen {
                    return;
                }
                let had = self.ctx.preview.lock().unwrap().take().is_some();
                if had {
                    log(format!("canal de vista previa cerrado: {reason}"));
                    self.reconcile();
                }
            }
            Event::PreviewFailed { generation, reason } => {
                if generation != self.generation {
                    return;
                }
                let rev = self.spec.as_ref().map_or(0, |s| s.preview.rev);
                if let Some(prod) = self.prod.as_mut() {
                    let _ = prod.set_preview(&self.ctx, None);
                }
                self.preview_retry.fail(rev);
                log(format!("vista previa: {reason}"));
                self.report(ObjectRef::Preview, rev, ObjectState::Failed { reason });
            }
            Event::CoreClosed(_) => {}
        }
    }

    fn handle_core(&mut self, msg: CoreToEngine, fds: Vec<OwnedFd>) {
        match msg {
            CoreToEngine::ApplySpec(spec) => {
                if let Some(old) = &self.spec {
                    for d in old.destinations.iter().filter(|d| d.enabled) {
                        if !spec.destinations.iter().any(|n| n.id == d.id && n.enabled) {
                            self.keys.remove(&d.id);
                        }
                    }
                    for s in &old.sources {
                        if !spec.sources.iter().any(|n| n.id == s.id) {
                            self.remotes.remove(&s.id);
                        }
                    }
                }
                self.spec = Some(spec);
                self.reconcile();
            }
            CoreToEngine::PipeWireRemote { source, node_id } => {
                let Some(fd) = fds.into_iter().next() else {
                    self.ctx.error(
                        Some(ObjectRef::Source(source)),
                        true,
                        "remoto de PipeWire sin descriptor".into(),
                    );
                    return;
                };
                self.remotes.insert(source.clone(), (fd, node_id));
                // Una captura con el remoto anterior se reabre con el nuevo, pero solo cuando el
                // spec traiga su nodo: el remoto llega antes.
                if let Some(s) = self.sources.remove(&source) {
                    s.stop(&self.ctx);
                }
                self.source_retry.remove(&source);
                self.reconcile();
            }
            CoreToEngine::Credentials { destination, key } => {
                self.keys.insert(destination, key);
                self.reconcile();
            }
            CoreToEngine::BrowserLink => {
                let Some(fd) = fds.into_iter().next() else {
                    self.ctx.error(
                        None,
                        true,
                        "enlace con el browser-host sin descriptor".into(),
                    );
                    return;
                };
                self.browser_gen += 1;
                // El enlace anterior, si lo hay, se cierra al soltarlo; su lector avisará con una
                // generación vieja y se ignorará.
                self.browser = None;
                self.web_states.clear();
                match BrowserLink::open(&self.ctx, fd, self.browser_gen) {
                    Ok(l) => {
                        log(format!(
                            "enlace con el browser-host (generación {})",
                            self.browser_gen
                        ));
                        self.browser = Some(l);
                    }
                    Err(e) => {
                        self.ctx
                            .error(None, true, format!("enlace con el browser-host: {e}"))
                    }
                }
                self.report_web_sources();
                self.reconcile();
            }
            CoreToEngine::PreviewLink => {
                let Some(fd) = fds.into_iter().next() else {
                    self.ctx
                        .error(None, true, "canal de vista previa sin descriptor".into());
                    return;
                };
                self.preview_gen += 1;
                // Soltar el anterior lo cierra; su lector avisará con una generación vieja.
                self.ctx.preview.lock().unwrap().take();
                match PreviewLink::open(&self.ctx, fd, self.preview_gen) {
                    Ok(l) => *self.ctx.preview.lock().unwrap() = Some(Arc::new(l)),
                    Err(e) => self
                        .ctx
                        .error(None, true, format!("canal de vista previa: {e}")),
                }
                self.reconcile();
            }
            CoreToEngine::ReloadBrowser { source } => {
                let result = match &self.browser {
                    Some(l) if self.sources.get(&source).is_some_and(|s| s.is_web()) => {
                        l.reload(source.clone())
                    }
                    Some(_) => Err(format!("«{source}» no es una fuente web en marcha")),
                    None => Err("no hay enlace con el browser-host".into()),
                };
                if let Err(e) = result {
                    self.ctx.error(
                        Some(ObjectRef::Source(source)),
                        true,
                        format!("recargar: {e}"),
                    );
                }
            }
            CoreToEngine::Hello { .. } => log("Hello repetido del núcleo; se ignora"),
            CoreToEngine::Heartbeat | CoreToEngine::Shutdown => {}
        }
    }

    /// Momento del próximo reintento pendiente.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.source_retry
            .values()
            .chain([&self.prod_retry, &self.preview_retry])
            .filter_map(|r| r.next)
            .min()
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        if self.next_deadline().is_some_and(|t| t <= now) {
            self.reconcile();
            // Los plazos vencidos ya tuvieron su intento: si volvió a fallar, `fail` puso uno
            // nuevo. Uno que siga vencido es de un objeto que ya no se pide (vista previa oculta,
            // fuente fuera de programa) y dejaría el bucle de control girando sin espera.
            for r in self
                .source_retry
                .values_mut()
                .chain([&mut self.prod_retry, &mut self.preview_retry])
            {
                if r.next.is_some_and(|t| t <= now) {
                    r.next = None;
                }
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.teardown(None);
    }

    fn report(&mut self, object: ObjectRef, rev: Rev, state: ObjectState) {
        if self
            .reported
            .get(&object)
            .is_some_and(|(r, s)| *r == rev && *s == state)
        {
            return;
        }
        self.reported.insert(object.clone(), (rev, state.clone()));
        self.ctx.status(object, rev, state);
    }

    /// Para todo lo que cuelga de `P`. Con `reason`, informa de cada destino y fuente parados: el
    /// hilo de un destino ya no informa tras pararlo y el núcleo conservaría su último `Live`.
    fn teardown(&mut self, reason: Option<&str>) {
        let dests: Vec<_> = self.dests.drain().collect();
        for (id, d) in dests {
            if let Some(reason) = reason {
                let state = ObjectState::Waiting {
                    reason: reason.into(),
                };
                self.report(ObjectRef::Destination(id), d.rev, state);
            }
            d.stop();
        }
        let sources: Vec<_> = self.sources.drain().collect();
        for (id, s) in sources {
            if let Some(reason) = reason {
                let state = ObjectState::Waiting {
                    reason: reason.into(),
                };
                self.report(ObjectRef::Source(id), s.rev, state);
            }
            s.stop(&self.ctx);
        }
        if let Some(p) = self.prod.take() {
            p.stop();
        }
        self.canvas_rev = None;
    }

    fn reconcile(&mut self) {
        let Some(spec) = self.spec.clone() else {
            return;
        };
        let Some(path) = self.caps.video_path.clone() else {
            let reason = format!("faltan elementos: {}", self.caps.missing.join(", "));
            self.report(
                ObjectRef::Canvas,
                spec.canvas.rev,
                ObjectState::Failed { reason },
            );
            return;
        };
        // 1. Pipeline de producción. Cambiar el lienzo lo reconstruye todo; el núcleo no lo
        //    permite con un destino transmitiendo (regla 8).
        if self.prod.is_none() || self.canvas_rev != Some(spec.canvas.rev) {
            if self.prod.is_some() {
                self.teardown(None);
            }
            if !self.prod_retry.due(spec.canvas.rev) {
                return;
            }
            self.generation += 1;
            match Production::build(&self.ctx, path, &spec.canvas, self.generation) {
                Ok(p) => {
                    self.prod = Some(p);
                    self.canvas_rev = Some(spec.canvas.rev);
                    self.prod_retry.started();
                    self.report(ObjectRef::Canvas, spec.canvas.rev, ObjectState::Ok);
                }
                Err(reason) => {
                    self.prod_retry.fail(spec.canvas.rev);
                    self.report(
                        ObjectRef::Canvas,
                        spec.canvas.rev,
                        ObjectState::Failed { reason },
                    );
                    return;
                }
            }
        }
        let layouts = scene::layouts(&spec);
        self.reconcile_sources(&spec, &layouts);
        self.sync_views(&spec, &layouts);
        self.reconcile_scenes(&spec);
        self.reconcile_destinations(&spec);
        self.reconcile_preview(&spec);
        self.report_removed(&spec);
    }

    fn reconcile_scenes(&mut self, spec: &EngineSpec) {
        // La disposición ya se aplicó a los pads en `reconcile_sources`.
        for s in &spec.scenes {
            self.report(ObjectRef::Scene(s.id.clone()), s.rev, ObjectState::Ok);
        }
        let state = match &spec.program.scene {
            Some(id) if !spec.scenes.iter().any(|s| &s.id == id) => ObjectState::Waiting {
                reason: format!("escena desconocida «{id}»"),
            },
            _ => ObjectState::Ok,
        };
        self.report(ObjectRef::Program, spec.program.rev, state);
    }

    /// Reporta `Removed` para los objetos que ya no están en el spec.
    fn report_removed(&mut self, spec: &EngineSpec) {
        let present = |o: &ObjectRef| match o {
            ObjectRef::Canvas | ObjectRef::Program | ObjectRef::Preview => true,
            ObjectRef::Source(id) => spec.sources.iter().any(|s| &s.id == id),
            ObjectRef::Scene(id) => spec.scenes.iter().any(|s| &s.id == id),
            ObjectRef::Profile(id) => spec.profiles.iter().any(|p| &p.id == id),
            ObjectRef::Destination(id) => spec.destinations.iter().any(|d| &d.id == id),
        };
        let gone: Vec<(ObjectRef, Rev)> = self
            .reported
            .iter()
            .filter(|(o, _)| !present(o))
            .map(|(o, (r, _))| (o.clone(), *r))
            .collect();
        for (o, rev) in gone {
            self.reported.remove(&o);
            self.ctx.status(o, rev, ObjectState::Removed);
        }
    }
}
