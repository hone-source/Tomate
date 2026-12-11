//! Contexto compartido por los hilos del motor: canal hacia el núcleo, cola de eventos del hilo de
//! control y reloj maestro.

use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, mpsc};

use gstreamer as gst;
use gstreamer::prelude::*;
use tomate_protocol::browser::ViewState;
use tomate_protocol::engine::{
    AudioApp, CoreToEngine, EngineError, EngineToCore, Id, ObjectRef, ObjectState, Rev, Status,
};
use tomate_protocol::wire::Sender;

use crate::production::preview::PreviewLink;
use crate::sources::app_audio::AppWatcher;
use crate::sources::web::WebRegistry;

/// Eventos que recibe el hilo de control.
pub(crate) enum Event {
    Core(CoreToEngine, Vec<OwnedFd>),
    /// El núcleo cerró el canal (o la trama no se pudo leer).
    CoreClosed(Option<String>),
    /// El pipeline de una fuente publicó un error o terminó.
    SourceFailed {
        id: Id,
        rev: Rev,
        reason: String,
    },
    /// Un archivo sin bucle llegó al final.
    SourceEnded {
        id: Id,
        rev: Rev,
    },
    /// El pipeline de producción publicó un error.
    ProductionFailed {
        generation: u64,
        reason: String,
    },
    /// Estado de una vista del browser-host (por el enlace de medios de esa generación).
    WebState {
        generation: u64,
        view: Id,
        state: ViewState,
    },
    /// El enlace de medios de esa generación se cerró.
    BrowserClosed {
        generation: u64,
        reason: String,
    },
    /// El canal de vista previa de esa generación se cerró.
    PreviewClosed {
        generation: u64,
        reason: String,
    },
    /// La rama de vista previa del `P` de esa generación publicó un error.
    PreviewFailed {
        generation: u64,
        reason: String,
    },
    /// Aplicaciones que reproducen audio ahora (hilo de PipeWire).
    AudioApps(Vec<AudioApp>),
    /// La captura `node` de la fuente de aplicación `id` tiene (o ya no tiene) streams enlazados.
    AppLinked {
        id: Id,
        node: String,
        linked: bool,
    },
}

pub(crate) struct Ctx {
    ipc: Arc<Sender>,
    pub events: mpsc::Sender<Event>,
    /// Reloj maestro: el monotónico del sistema, común a todos los pipelines.
    pub clock: gst::Clock,
    /// Fuentes web en marcha, para el lector del enlace con el browser-host.
    pub web: WebRegistry,
    /// Canal de vista previa con la app, para la rama de vista previa de `P`.
    pub preview: Mutex<Option<Arc<PreviewLink>>>,
    /// Hilo de PipeWire de las fuentes de aplicación, o por qué no arrancó.
    pub apps: Result<AppWatcher, String>,
}

impl Ctx {
    pub fn new(ipc: Arc<Sender>, events: mpsc::Sender<Event>) -> Arc<Ctx> {
        // El reloj del sistema de GStreamer es `CLOCK_MONOTONIC` por defecto.
        let clock = gst::SystemClock::obtain();
        let apps = AppWatcher::start(events.clone());
        if let Err(e) = &apps {
            log(format!("sin audio por aplicación: {e}"));
        }
        Arc::new(Ctx {
            ipc,
            events,
            clock,
            web: WebRegistry::default(),
            preview: Mutex::default(),
            apps,
        })
    }

    pub fn send(&self, msg: &EngineToCore) {
        if let Err(e) = self.ipc.send(msg) {
            log(format!("no se pudo enviar al núcleo: {e}"));
        }
    }

    pub fn status(&self, object: ObjectRef, applied_rev: Rev, state: ObjectState) {
        self.send(&EngineToCore::Status(Status {
            object,
            applied_rev,
            state,
        }));
    }

    pub fn error(&self, object: Option<ObjectRef>, recoverable: bool, message: String) {
        log(format!("error: {message}"));
        self.send(&EngineToCore::Error(EngineError {
            object,
            recoverable,
            message,
        }));
    }
}

/// Registro del motor en stderr. Nunca debe recibir una stream key.
pub(crate) fn log(msg: impl AsRef<str>) {
    eprintln!("[tomate-engine] {}", msg.as_ref());
}

/// Texto de un mensaje de error del bus, con el elemento que lo publicó.
pub(crate) fn bus_error(msg: &gst::Message) -> Option<String> {
    let src = msg
        .src()
        .map(|s| s.path_string().to_string())
        .unwrap_or_default();
    match msg.view() {
        gst::MessageView::Error(e) => Some(format!(
            "{src}: {} [{}]",
            e.error(),
            e.debug().as_deref().unwrap_or("")
        )),
        gst::MessageView::Eos(_) => Some(format!("{src}: fin de flujo inesperado")),
        _ => None,
    }
}
