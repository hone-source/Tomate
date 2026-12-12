//! Contratos del browser-host (sección 7 de `docs/Arquitectura.md`).
//!
//! El browser-host tiene dos canales:
//!
//! - **Control con el núcleo** ([`CoreToBrowser`], [`BrowserToCore`]): handshake, latidos y la
//!   entrega del enlace de medios. El núcleo solo lanza y supervisa el proceso.
//! - **Enlace de medios con el motor** ([`EngineToBrowser`], [`BrowserToEngine`]): el motor declara
//!   las vistas que quiere y recibe frames y audio. El núcleo crea el socketpair cada vez que uno
//!   de los dos procesos arranca y entrega un extremo a cada uno. Empieza con un `Hello` con versión
//!   exacta y no lleva latidos propios: el núcleo vigila los dos procesos por su canal de control.

use serde::{Deserialize, Serialize};

use crate::engine::Id;

/// `DRM_FORMAT_ARGB8888` («AR24»): en memoria B, G, R, A, igual que el BGRA de CEF.
pub const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;
/// `DRM_FORMAT_ABGR8888` («AB24»): en memoria R, G, B, A, igual que el RGBA de CEF.
pub const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241;

// ───────────────────────── Control núcleo ↔ browser-host ─────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub enum CoreToBrowser {
    Hello {
        version: String,
    },
    Heartbeat,
    /// Extremo del enlace de medios con el motor. Lleva un descriptor adjunto y sustituye al
    /// enlace anterior; las vistas siguen abiertas hasta que el motor declare las suyas.
    EngineLink,
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum BrowserToCore {
    Hello { version: String },
    Heartbeat,
    Error { message: String },
}

// ───────────────────────── Enlace de medios motor ↔ browser-host ─────────────────────────

/// Cómo entrega los frames una vista.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameMode {
    /// Textura compartida de CEF (`on_accelerated_paint`): un descriptor DMA-BUF por frame.
    DmaBuf,
    /// Plan B (`on_paint`): los píxeles BGRA, con alfa directo, se copian a una plaza de un pool de
    /// memfd de la vista ([`ShmPool`](BrowserToEngine::ShmPool)), que el motor devuelve con
    /// [`FrameDone`](EngineToBrowser::FrameDone).
    Shm,
}

/// Vista web deseada. El id es el de la fuente del motor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewSpec {
    pub id: Id,
    pub url: String,
    pub width: u32,
    pub height: u32,
    /// Frecuencia de pintado. Con la vista visible es la del lienzo y el browser-host fuerza un
    /// frame si la página no pinta (una página estática no puede dejar un pad mudo).
    pub fps: u32,
    /// Fuera de programa: frecuencia reducida, sin cadencia forzada.
    pub hidden: bool,
    pub mode: FrameMode,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum EngineToBrowser {
    Hello {
        version: String,
    },
    /// Conjunto completo de vistas deseadas. Una vista con la misma URL, tamaño y modo no se
    /// recarga, para que un reinicio del motor no pierda el estado de la página.
    Views(Vec<ViewSpec>),
    Reload {
        view: Id,
    },
    /// El motor ya no usa esa plaza: el browser-host puede volver a escribir en ella. Llega uno por
    /// cada frame `Shm` recibido, también si el motor lo descarta.
    FrameDone {
        view: Id,
        slot: ShmSlot,
    },
}

/// Plaza de un pool de memfd: el id del pool (único en el proceso del browser-host) y su índice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShmSlot {
    pub pool: u32,
    pub index: u32,
}

/// Un frame de una vista. En modo `DmaBuf` lleva un descriptor adjunto para el plano 0; en modo
/// `Shm`, ninguno: los píxeles están en la plaza `slot`, a partir del byte 0.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    pub view: Id,
    pub seq: u64,
    /// `CLOCK_MONOTONIC` al recibirlo de CEF, en ns.
    pub capture_ns: u64,
    pub mode: FrameMode,
    pub width: u32,
    pub height: u32,
    pub drm_format: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    pub size: u64,
    /// Plaza del pool con los píxeles (solo en modo `Shm`).
    pub slot: Option<ShmSlot>,
}

/// Paquete de audio de una vista: PCM f32 little-endian entrelazado.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioPacket {
    pub view: Id,
    /// `CLOCK_MONOTONIC` al recibirlo de CEF, en ns.
    pub capture_ns: u64,
    /// `pts` que da CEF, en ms (se envía para medir en qué reloj va).
    pub cef_pts_ms: i64,
    pub rate: u32,
    pub channels: u32,
    #[serde(with = "serde_bytes")]
    pub samples: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ViewState {
    Loading,
    Loaded,
    /// La página principal no cargó.
    Failed {
        reason: String,
    },
    /// El renderizador de la vista murió.
    Crashed {
        reason: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum BrowserToEngine {
    Hello {
        version: String,
    },
    /// Pool de memfd nuevo de una vista, con un descriptor adjunto por plaza, cada una de
    /// `stride * height` bytes en BGRA. Sustituye al anterior de la vista y llega antes que
    /// cualquier frame que lo use.
    ShmPool {
        view: Id,
        pool: u32,
        width: u32,
        height: u32,
        stride: u32,
        slots: u32,
    },
    Frame(Frame),
    Audio(AudioPacket),
    /// La página dejó de emitir audio.
    AudioStopped {
        view: Id,
    },
    ViewState {
        view: Id,
        state: ViewState,
    },
}
