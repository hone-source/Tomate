//! Núcleo: única fuente de verdad del estado. No depende de `ui-gtk` ni de GStreamer.
//!
//! La UI usa [`CoreHandle`] y los tipos de [`client`]. Los módulos `processes`, `services` y
//! `spec` son públicos para `tomate-dev`, que lanza el motor sin la UI.

pub mod client;
mod model;
pub mod processes;
mod runtime;
pub mod services;
pub mod spec;

pub use processes::preview::{PreviewImage, PreviewSink};
pub use runtime::{Config, CoreHandle, Sink};
