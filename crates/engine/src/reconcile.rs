//! Reconciliación del estado real con el spec (sección 6): el motor compara cada objeto por
//! revisión, aplica lo que cambió, reporta la revisión aplicada y reintenta lo que falló con
//! espera creciente.

use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tomate_protocol::browser::{FrameMode, ViewSpec, ViewState};
use tomate_protocol::engine::{
    Capabilities, CoreToEngine, DestinationState, EngineSpec, EngineToCore, Id, ObjectRef,
    ObjectState, Rev, Secret, SourceKind, VideoPath,
};

use crate::browser::BrowserLink;
use crate::ctx::{Ctx, Event, log};
use crate::destination::{self, DEFAULT_MAX_BACKOFF, DestHandle, DestParams};
use crate::preview::PreviewLink;
use crate::production::Production;
use crate::scene;
use crate::source::Source;

const RETRY_MAX: Duration = Duration::from_secs(30);
/// Un objeto que lleva esto funcionando antes de fallar vuelve a la espera mínima.
const STABLE: Duration = Duration::from_secs(60);

/// Reintentos con espera exponencial de un objeto que falló al aplicarse.
#[derive(Default)]
struct Retry {
    rev: Rev,
    attempts: u32,
    next: Option<Instant>,
}

impl Retry {
    fn due(&self, rev: Rev) -> bool {
        self.rev != rev || self.next.is_none_or(|t| Instant::now() >= t)
    }

    fn fail(&mut self, rev: Rev) {
        if self.rev != rev {
            self.rev = rev;
            self.attempts = 0;
        }
        self.attempts += 1;
        let wait = Duration::from_secs(1 << (self.attempts - 1).min(5)).min(RETRY_MAX);
        self.next = Some(Instant::now() + wait);
    }

    /// Arrancó bien: no hay reintento pendiente, pero se conserva el número de intentos hasta
    /// que el objeto demuestre estar estable.
    fn started(&mut self) {
        self.next = None;
    }
}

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
    /// Remotos de PipeWire de las fuentes de pantalla, entregados por el núcleo.
    remotes: HashMap<Id, OwnedFd>,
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
            CoreToEngine::PipeWireRemote { source } => {
                let Some(fd) = fds.into_iter().next() else {
                    self.ctx.error(
                        Some(ObjectRef::Source(source)),
                        true,
                        "remoto de PipeWire sin descriptor".into(),
                    );
                    return;
                };
                self.remotes.insert(source.clone(), fd);
                // Una captura con el remoto anterior se reabre con el nuevo.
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

    fn source_failed(&mut self, id: Id, rev: Rev, reason: String) {
        if self.sources.get(&id).is_some_and(|s| s.rev == rev) {
            let src = self.sources.remove(&id).unwrap();
            let retry = self.source_retry.entry(id.clone()).or_default();
            if src.started.elapsed() > STABLE {
                *retry = Retry::default();
            }
            retry.fail(rev);
            src.stop(&self.ctx);
            self.ctx
                .error(Some(ObjectRef::Source(id.clone())), true, reason.clone());
            self.report(ObjectRef::Source(id), rev, ObjectState::Failed { reason });
        }
    }

    /// Estado de una fuente web en marcha según el enlace y su vista.
    fn web_status(&self, id: &Id) -> ObjectState {
        if self.browser.is_none() {
            return ObjectState::Waiting {
                reason: "sin browser-host".into(),
            };
        }
        match self.web_states.get(id) {
            Some(ViewState::Loaded) => ObjectState::Ok,
            _ => ObjectState::Waiting {
                reason: "cargando la página".into(),
            },
        }
    }

    /// Informa del estado de las fuentes web en marcha tras un cambio del enlace con el
    /// browser-host.
    fn report_web_sources(&mut self) {
        let running: Vec<(Id, Rev)> = self
            .sources
            .values()
            .filter(|s| s.is_web())
            .map(|s| (s.id.clone(), s.rev))
            .collect();
        for (id, rev) in running {
            let st = self.web_status(&id);
            self.report(ObjectRef::Source(id), rev, st);
        }
    }

    /// Declara al browser-host las vistas de las fuentes web en marcha. Una fuente oculta en
    /// programa sigue abierta a frecuencia reducida, para no perder alertas (sección 5).
    fn sync_views(&mut self, spec: &EngineSpec, layouts: &HashMap<Id, scene::Layout>) {
        let Some(link) = self.browser.as_mut() else {
            return;
        };
        let mode = match self.prod.as_ref().map(|p| &p.path) {
            Some(VideoPath::Software) => FrameMode::Shm,
            _ => FrameMode::DmaBuf,
        };
        let views = spec
            .sources
            .iter()
            .filter(|s| self.sources.contains_key(&s.id))
            .filter_map(|s| match &s.kind {
                SourceKind::Browser { url, width, height } => Some(ViewSpec {
                    id: s.id.clone(),
                    url: url.clone(),
                    width: *width,
                    height: *height,
                    fps: spec.canvas.fps,
                    hidden: !layouts
                        .get(&s.id)
                        .and_then(|l| l.video)
                        .is_some_and(|v| v.shown),
                    mode,
                }),
                _ => None,
            })
            .collect();
        link.send_views(views);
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

    /// La rama de vista previa existe mientras el núcleo la pide y hay canal con la app.
    fn reconcile_preview(&mut self, spec: &EngineSpec) {
        let p = &spec.preview;
        let link = self.ctx.preview.lock().unwrap().is_some();
        let want = (p.enabled && p.width > 0 && p.height > 0 && p.fps > 0)
            .then_some((p.width, p.height, p.fps));
        let Some(prod) = self.prod.as_mut() else {
            return;
        };
        let (want, idle) = match want {
            None => (None, ObjectState::Inactive),
            Some(_) if !link => (
                None,
                ObjectState::Waiting {
                    reason: "sin canal con la app".into(),
                },
            ),
            // Falló hace poco: sigue retirada hasta el reintento.
            Some(_) if !self.preview_retry.due(p.rev) => return,
            Some(w) => (Some(w), ObjectState::Ok),
        };
        match prod.set_preview(&self.ctx, want) {
            Ok(()) => {
                if want.is_some() {
                    self.preview_retry.started();
                }
                self.report(ObjectRef::Preview, p.rev, idle);
            }
            Err(reason) => {
                log(format!("vista previa: {reason}"));
                self.preview_retry.fail(p.rev);
                self.report(ObjectRef::Preview, p.rev, ObjectState::Failed { reason });
            }
        }
    }

    fn reconcile_sources(&mut self, spec: &EngineSpec, layouts: &HashMap<Id, scene::Layout>) {
        let stale: Vec<Id> = self
            .sources
            .iter()
            .filter(|(id, s)| {
                !spec
                    .sources
                    .iter()
                    .find(|n| &n.id == *id)
                    .is_some_and(|n| n.rev == s.rev && scene::wanted(n, layouts.get(*id)))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.sources.remove(&id).unwrap().stop(&self.ctx);
        }
        self.source_retry
            .retain(|id, _| spec.sources.iter().any(|s| &s.id == id));

        for src in &spec.sources {
            let object = ObjectRef::Source(src.id.clone());
            let layout = layouts[&src.id];
            if let Some(s) = self.sources.get(&src.id) {
                s.set_layout(layout);
                continue;
            }
            if !scene::wanted(src, Some(&layout)) {
                self.report(object, src.rev, ObjectState::Inactive);
                continue;
            }
            if !self
                .source_retry
                .get(&src.id)
                .is_none_or(|r| r.due(src.rev))
            {
                continue;
            }
            let remote = match &src.kind {
                SourceKind::Screen { .. } => match self.remotes.get(&src.id) {
                    Some(fd) => match fd.try_clone() {
                        Ok(fd) => Some(fd),
                        Err(e) => {
                            let reason = format!("duplicar el remoto de PipeWire: {e}");
                            self.report(object, src.rev, ObjectState::Failed { reason });
                            continue;
                        }
                    },
                    None => {
                        let reason = "falta el remoto de PipeWire".to_string();
                        self.report(object, src.rev, ObjectState::Waiting { reason });
                        continue;
                    }
                },
                _ => None,
            };
            let prod = self.prod.as_ref().unwrap();
            match Source::start(&self.ctx, prod, src, layout, remote) {
                Ok(s) => {
                    let web = s.is_web();
                    let app = s.app_node.is_some();
                    self.sources.insert(src.id.clone(), s);
                    if let Some(r) = self.source_retry.get_mut(&src.id) {
                        r.started();
                    }
                    let state = if web {
                        // El estado lo da la vista: el browser-host lo reenvía al declararla.
                        self.web_states.remove(&src.id);
                        self.web_status(&src.id)
                    } else if app {
                        // El hilo de PipeWire avisa en cuanto tenga streams enlazados.
                        app_state(false)
                    } else {
                        ObjectState::Ok
                    };
                    self.report(object, src.rev, state);
                }
                Err(reason) => {
                    log(format!("fuente «{}»: {reason}", src.id));
                    self.source_retry
                        .entry(src.id.clone())
                        .or_default()
                        .fail(src.rev);
                    self.report(object, src.rev, ObjectState::Failed { reason });
                }
            }
        }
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

    fn reconcile_destinations(&mut self, spec: &EngineSpec) {
        let gone: Vec<Id> = self
            .dests
            .keys()
            .filter(|id| !spec.destinations.iter().any(|d| &d.id == *id))
            .cloned()
            .collect();
        for id in gone {
            self.dests.remove(&id).unwrap().stop();
        }

        for d in &spec.destinations {
            let object = ObjectRef::Destination(d.id.clone());
            let profile = spec.profiles.iter().find(|p| p.id == d.profile);
            let want = match profile {
                _ if !d.enabled => Err(ObjectState::Inactive),
                None => Err(ObjectState::Waiting {
                    reason: format!("perfil desconocido «{}»", d.profile),
                }),
                Some(_) if d.uses_key && !self.keys.contains_key(&d.id) => {
                    Err(ObjectState::Waiting {
                        reason: "falta la stream key".into(),
                    })
                }
                Some(p) => Ok((p.video.clone(), p.audio.clone())),
            };
            if let Some(h) = self.dests.get(&d.id) {
                let same = want
                    .as_ref()
                    .is_ok_and(|(v, a)| *v == h.venc && *a == h.aenc && h.rev == d.rev);
                if !same {
                    self.dests.remove(&d.id).unwrap().stop();
                }
            }
            match want {
                Err(state) => self.report(object, d.rev, state),
                Ok(_) if self.dests.contains_key(&d.id) => {}
                Ok((venc, aenc)) => {
                    let prod = self.prod.as_mut().unwrap();
                    if let Err(reason) = prod
                        .ensure_video(&venc)
                        .and_then(|_| prod.ensure_audio(&aenc))
                    {
                        self.report(object, d.rev, ObjectState::Failed { reason });
                        continue;
                    }
                    let params = DestParams {
                        id: d.id.clone(),
                        rev: d.rev,
                        url: d.url.clone(),
                        key: if d.uses_key {
                            self.keys.get(&d.id).cloned()
                        } else {
                            None
                        },
                        venc,
                        aenc,
                        max_backoff: d
                            .reconnect_max_s
                            .map_or(DEFAULT_MAX_BACKOFF, |s| Duration::from_secs(s.into())),
                    };
                    let handle = destination::spawn(
                        self.ctx.clone(),
                        prod.router.clone(),
                        prod.base_time,
                        params,
                    );
                    self.dests.insert(d.id.clone(), handle);
                    // El hilo del destino reporta su estado; esto solo sirve para que un
                    // `Inactive` posterior no se tome por repetido.
                    self.reported.insert(
                        object,
                        (
                            d.rev,
                            ObjectState::Destination(DestinationState::Connecting { attempt: 0 }),
                        ),
                    );
                }
            }
        }

        let used_v: HashSet<_> = self.dests.values().map(|h| h.venc.clone()).collect();
        let used_a: HashSet<_> = self.dests.values().map(|h| h.aenc.clone()).collect();
        if let Some(prod) = self.prod.as_mut() {
            prod.retain_branches(&used_v, &used_a);
        }
        for p in &spec.profiles {
            self.report(ObjectRef::Profile(p.id.clone()), p.rev, ObjectState::Ok);
        }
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

/// Estado de una fuente de aplicación según tenga o no streams enlazados.
fn app_state(linked: bool) -> ObjectState {
    if linked {
        ObjectState::Ok
    } else {
        ObjectState::Waiting {
            reason: "La aplicación no está emitiendo audio".into(),
        }
    }
}
