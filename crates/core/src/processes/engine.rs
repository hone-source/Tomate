//! Lanzamiento y supervisión del proceso del motor, sobre [`super::child`].
//!
//! Si el motor muere o deja de latir, el supervisor lo relanza y le reenvía los remotos de
//! PipeWire, las stream keys de los destinos habilitados, el enlace con el browser-host, un canal de
//! vista previa nuevo y el spec completo.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use tomate_protocol::PROTOCOL_VERSION;
use tomate_protocol::engine::{CoreToEngine, EngineSpec, EngineToCore, Id, Secret};
use tomate_protocol::wire;

use super::child::{ChildEvent, Hooks, Link, Protocol, Supervisor};
use super::media_link::MediaLink;
use super::preview::{self, PreviewSink};

/// Lo que el supervisor del motor publica hacia el resto del núcleo.
pub type HostEvent = ChildEvent<EngineToCore>;

struct EngineProtocol;

impl Protocol for EngineProtocol {
    type Out = CoreToEngine;
    type In = EngineToCore;
    const NAME: &'static str = "motor";

    fn hello() -> CoreToEngine {
        CoreToEngine::Hello {
            version: PROTOCOL_VERSION.into(),
        }
    }
    fn heartbeat() -> CoreToEngine {
        CoreToEngine::Heartbeat
    }
    fn shutdown() -> CoreToEngine {
        CoreToEngine::Shutdown
    }
    fn hello_version(msg: &EngineToCore) -> Option<&str> {
        match msg {
            EngineToCore::Hello { version } => Some(version),
            _ => None,
        }
    }
    fn is_heartbeat(msg: &EngineToCore) -> bool {
        matches!(msg, EngineToCore::Heartbeat)
    }
}

#[derive(Default)]
struct State {
    spec: Option<EngineSpec>,
    keys: HashMap<Id, Secret>,
    /// Remoto de PipeWire de cada pantalla, con el node id de su sesión.
    remotes: HashMap<Id, (OwnedFd, u32)>,
    link: Option<Link>,
}

pub struct EngineHost {
    state: Arc<Mutex<State>>,
    media: Arc<MediaLink>,
    supervisor: Option<Supervisor>,
}

impl EngineHost {
    /// Ruta del binario del motor: `TOMATE_ENGINE` o `tomate-engine` junto al ejecutable actual.
    pub fn default_engine_path() -> PathBuf {
        if let Some(p) = std::env::var_os("TOMATE_ENGINE") {
            return p.into();
        }
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("tomate-engine")))
            .unwrap_or_else(|| "tomate-engine".into())
    }

    /// Con `preview`, cada arranque del motor abre un canal de vista previa cuyo lector entrega
    /// los frames a ese sink.
    pub fn spawn(
        engine: PathBuf,
        preview: Option<PreviewSink>,
    ) -> (EngineHost, mpsc::Receiver<HostEvent>) {
        let state: Arc<Mutex<State>> = Arc::default();
        let media: Arc<MediaLink> = Arc::default();
        let (s1, s2, m1, m2) = (state.clone(), state.clone(), media.clone(), media.clone());
        let hooks = Hooks {
            // Reenvío del estado bajo el cerrojo, para que ningún `apply` se cuele en medio.
            // Los envíos solo se encolan: un error aquí es un canal ya roto.
            on_start: Box::new(move |tx: Link| {
                let mut st = s1.lock().unwrap();
                for (source, (fd, node_id)) in &st.remotes {
                    let msg = CoreToEngine::PipeWireRemote {
                        source: source.clone(),
                        node_id: *node_id,
                    };
                    tx.send_with_fds(msg, &[fd.as_fd()])
                        .map_err(|e| format!("reenviar remoto: {e}"))?;
                }
                for (destination, key) in &st.keys {
                    tx.send(CoreToEngine::Credentials {
                        destination: destination.clone(),
                        key: key.clone(),
                    })
                    .map_err(|e| format!("reenviar credenciales: {e}"))?;
                }
                // El enlace con el browser-host va antes del spec: la primera reconciliación ya
                // lo tiene.
                m1.engine_started(&tx);
                if let Some(sink) = &preview {
                    open_preview(&tx, sink.clone())?;
                }
                if let Some(spec) = &st.spec {
                    tx.send(CoreToEngine::ApplySpec(spec.clone()))
                        .map_err(|e| format!("reenviar spec: {e}"))?;
                }
                st.link = Some(tx);
                Ok(())
            }),
            on_stop: Box::new(move || {
                s2.lock().unwrap().link = None;
                m2.engine_stopped();
            }),
        };
        let (supervisor, events) =
            Supervisor::spawn::<EngineProtocol>(engine, Vec::new(), hooks, None);
        (
            EngineHost {
                state,
                media,
                supervisor: Some(supervisor),
            },
            events,
        )
    }

    /// Enlace de medios compartido con el supervisor del browser-host.
    pub fn media(&self) -> Arc<MediaLink> {
        self.media.clone()
    }

    /// Fija el spec deseado y se lo envía al motor si está conectado. Como el resto de envíos,
    /// no espera al motor: solo lo encola.
    pub fn apply(&self, spec: EngineSpec) {
        let mut st = self.state.lock().unwrap();
        if let Some(link) = &st.link {
            let _ = link.send(CoreToEngine::ApplySpec(spec.clone()));
        }
        st.spec = Some(spec);
    }

    /// Remoto de PipeWire de una fuente de pantalla y el node id de su sesión. El supervisor
    /// conserva el original y envía duplicados, también en cada reinicio del motor (sin volver a
    /// pedir permiso al portal). Se envía antes que el spec con ese nodo: el motor espera a que
    /// coincidan para abrir la captura.
    pub fn set_remote(&self, source: Id, fd: OwnedFd, node_id: u32) {
        let mut st = self.state.lock().unwrap();
        if let Some(link) = &st.link {
            let msg = CoreToEngine::PipeWireRemote {
                source: source.clone(),
                node_id,
            };
            let _ = link.send_with_fds(msg, &[fd.as_fd()]);
        }
        st.remotes.insert(source, (fd, node_id));
    }

    pub fn forget_remote(&self, source: &Id) {
        self.state.lock().unwrap().remotes.remove(source);
    }

    /// Entrega la stream key de un destino al motor, justo antes de habilitarlo (regla 9). Se
    /// conserva solo mientras el destino esté habilitado, para reenviarla si el motor se reinicia.
    pub fn set_key(&self, destination: Id, key: Secret) {
        let mut st = self.state.lock().unwrap();
        if let Some(link) = &st.link {
            let _ = link.send(CoreToEngine::Credentials {
                destination: destination.clone(),
                key: key.clone(),
            });
        }
        st.keys.insert(destination, key);
    }

    pub fn forget_key(&self, destination: &Id) {
        self.state.lock().unwrap().keys.remove(destination);
    }

    /// Orden puntual: recargar la página de una fuente web. Falso si el motor no está conectado.
    /// Verdadero significa que la orden quedó en cola, no que el motor la haya recibido.
    pub fn reload_browser(&self, source: Id) -> bool {
        let st = self.state.lock().unwrap();
        st.link
            .as_ref()
            .is_some_and(|l| l.send(CoreToEngine::ReloadBrowser { source }).is_ok())
    }

    /// Pide al motor que termine y espera al supervisor.
    pub fn shutdown(mut self) {
        if let Some(s) = self.supervisor.take() {
            s.shutdown();
        }
    }
}

/// Crea el canal de vista previa de este arranque del motor: un extremo para el motor y el otro
/// para un lector nuevo. El lector anterior termina solo cuando el motor viejo cierra el suyo.
fn open_preview(tx: &Link, sink: PreviewSink) -> Result<(), String> {
    let (engine_end, app_end) =
        wire::socketpair().map_err(|e| format!("canal de vista previa: {e}"))?;
    // Si el envío no llega a escribirse, el duplicado del extremo del motor se cierra con la cola
    // y el lector termina al ver el canal cerrado.
    tx.send_with_fds(CoreToEngine::PreviewLink, &[engine_end.as_fd()])
        .map_err(|e| format!("enviar el canal de vista previa: {e}"))?;
    preview::spawn(app_end, sink);
    Ok(())
}
