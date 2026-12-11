//! Servicios del sistema que pueden bloquear y por eso corren fuera del hilo del núcleo: el portal
//! de captura de pantalla, el almacén de secretos y la conexión de la cuenta de Twitch.

pub mod portal;
pub mod secrets;
pub mod twitch;
