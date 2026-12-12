//! Tipos de mensajes compartidos y tramas de los canales internos (sección 7 de
//! `docs/Arquitectura.md`).

pub mod browser;
pub mod engine;
pub mod preview;
pub mod shm;
pub mod wire;

/// Versión del protocolo interno. El handshake exige igualdad exacta: todos los procesos se
/// distribuyen juntos y no se mantiene compatibilidad entre versiones. Súbela con cada cambio de
/// los mensajes.
pub const PROTOCOL_VERSION: &str = concat!("tomate-ipc/7 (", env!("CARGO_PKG_VERSION"), ")");

/// Intervalo entre latidos, en milisegundos.
pub const HEARTBEAT_INTERVAL_MS: u64 = 1000;
/// Sin ningún mensaje del otro extremo durante este tiempo, se considera colgado.
pub const HEARTBEAT_TIMEOUT_MS: u64 = 3000;
