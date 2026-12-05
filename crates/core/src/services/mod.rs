//! Servicios del sistema que pueden bloquear y por eso corren fuera del hilo del núcleo: el portal
//! de captura de pantalla y el almacén de secretos.

pub mod portal;
pub mod secrets;
