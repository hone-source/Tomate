//! Canal de vista previa motor → app (sección 10 de `docs/Arquitectura.md`).
//!
//! El núcleo crea el socketpair cada vez que arranca el motor y le entrega un extremo con
//! [`crate::engine::CoreToEngine::PreviewLink`]; el otro lo lee un hilo de la app, nunca el hilo
//! del núcleo. Empieza con un `Hello` con versión exacta en cada sentido y no lleva latidos propios:
//! el núcleo vigila al motor por su canal de control.
//!
//! Cada frame viaja en un memfd propio (BGRx) adjunto al mensaje. Como mucho hay uno en vuelo: el
//! motor descarta los frames que salen mientras la app no haya respondido [`AppToEngine::Done`] al
//! anterior. La vista previa es lo primero que se sacrifica y nunca frena al pipeline de producción.

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub enum EngineToApp {
    Hello {
        version: String,
    },
    /// Un frame. Lleva un memfd adjunto con `stride * height` bytes en BGRx.
    Frame(PreviewFrame),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewFrame {
    pub seq: u64,
    /// Instante del frame del lienzo en `CLOCK_MONOTONIC`, en ns.
    pub clock_ns: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// Frames descartados por el motor desde el anterior enviado (uno en vuelo o enlace sin
    /// handshake).
    pub dropped: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum AppToEngine {
    Hello {
        version: String,
    },
    /// La app ya leyó el frame `seq`: el motor puede enviar el siguiente.
    Done {
        seq: u64,
    },
}
