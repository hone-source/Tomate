//! Procesos hijos del núcleo (reglas 5 y 6): supervisión genérica, motor, browser-host, el enlace
//! de medios entre los dos y el lector del canal de vista previa.

pub mod browser;
pub mod child;
pub mod engine;
pub mod media_link;
pub mod preview;
