//! Reconciliación de las fuentes: las arranca y las retira según el spec y la escena de
//! programa, y declara al browser-host las vistas de las fuentes web.

use std::collections::HashMap;

use tomate_protocol::browser::{FrameMode, ViewSpec, ViewState};
use tomate_protocol::engine::{
    EngineSpec, Id, ObjectRef, ObjectState, Rev, SourceKind, SourceSpec, VideoPath,
};

use super::Engine;
use super::retry::{Retry, STABLE};
use crate::ctx::log;
use crate::scene;
use crate::sources::Source;

impl Engine {
    pub(super) fn source_failed(&mut self, id: Id, rev: Rev, reason: String) {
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
    pub(super) fn web_status(&self, id: &Id) -> ObjectState {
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
    pub(super) fn report_web_sources(&mut self) {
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
    pub(super) fn sync_views(&mut self, spec: &EngineSpec, layouts: &HashMap<Id, scene::Layout>) {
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

    pub(super) fn reconcile_sources(
        &mut self,
        spec: &EngineSpec,
        layouts: &HashMap<Id, scene::Layout>,
    ) {
        // Las que ya no están en el spec o cambiaron de revisión se paran antes de arrancar su
        // versión nueva.
        let stale: Vec<Id> = self
            .sources
            .iter()
            .filter(|(id, s)| !spec.sources.iter().any(|n| &n.id == *id && n.rev == s.rev))
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.sources.remove(&id).unwrap().stop(&self.ctx);
        }
        self.source_retry
            .retain(|id, _| spec.sources.iter().any(|s| &s.id == id));

        // Primero las fuentes que se ven, y al final las que se ocultan o se paran. La que sale de
        // programa suelta su pad en el acto, y la que entra lo enlaza con un frame que llega a `P`
        // poco después: en el orden del spec, con la que sale antes, el compositor de la ruta de
        // CPU sacó un frame solo con el fondo en 1 de 20 cortes de escena (medido el 11 de
        // diciembre de 2026).
        let mut order: Vec<&SourceSpec> = spec.sources.iter().collect();
        order.sort_by_key(|s| !layouts[&s.id].shown());
        let mut unwanted = Vec::new();
        for src in order {
            let object = ObjectRef::Source(src.id.clone());
            let layout = layouts[&src.id];
            let wanted = scene::wanted(src, Some(&layout));
            if let Some(s) = self.sources.get(&src.id) {
                if wanted {
                    s.set_layout(layout);
                } else {
                    unwanted.push(src);
                }
                continue;
            }
            if !wanted {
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
                // Otra sesión del portal no ve el nodo de la anterior: con un remoto y un nodo de
                // sesiones distintas, `pipewiresrc` bloquearía el hilo de control hasta fallar.
                SourceKind::Screen { node_id } => match self.remotes.get(&src.id) {
                    Some((fd, node)) if node == node_id => match fd.try_clone() {
                        Ok(fd) => Some(fd),
                        Err(e) => {
                            let reason = format!("duplicar el remoto de PipeWire: {e}");
                            self.report(object, src.rev, ObjectState::Failed { reason });
                            continue;
                        }
                    },
                    Some(_) => {
                        let reason = "esperando la sesión nueva del portal".to_string();
                        self.report(object, src.rev, ObjectState::Waiting { reason });
                        continue;
                    }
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
        for src in unwanted {
            self.sources.remove(&src.id).unwrap().stop(&self.ctx);
            self.report(
                ObjectRef::Source(src.id.clone()),
                src.rev,
                ObjectState::Inactive,
            );
        }
    }
}

/// Estado de una fuente de aplicación según tenga o no streams enlazados.
pub(super) fn app_state(linked: bool) -> ObjectState {
    if linked {
        ObjectState::Ok
    } else {
        ObjectState::Waiting {
            reason: "La aplicación no está emitiendo audio".into(),
        }
    }
}
