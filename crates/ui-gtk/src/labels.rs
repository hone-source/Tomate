//! Textos, iconos y clases CSS con que la UI presenta los tipos del núcleo. El núcleo no sabe cómo
//! se pintan sus datos: solo da el estado.

use tomate_core::client::{Activity, Snapshot, SourceKind, Twitch, TwitchConnection};
use tomate_protocol::engine::VideoPath;

pub fn source_kind(kind: &SourceKind) -> &'static str {
    match kind {
        SourceKind::Screen => "Pantalla",
        SourceKind::Window => "Ventana",
        SourceKind::Microphone => "Micrófono",
        SourceKind::AppAudio(_) => "Audio de aplicación",
        SourceKind::Browser { .. } => "Navegador",
        SourceKind::MediaFile { .. } => "Archivo de vídeo",
        SourceKind::Image { .. } => "Imagen",
    }
}

pub fn source_icon(kind: &SourceKind) -> &'static str {
    match kind {
        SourceKind::Screen => "video-display-symbolic",
        SourceKind::Window => "focus-windows-symbolic",
        SourceKind::Microphone => "audio-input-microphone-symbolic",
        SourceKind::AppAudio(_) => "audio-speakers-symbolic",
        SourceKind::Browser { .. } => "web-browser-symbolic",
        SourceKind::MediaFile { .. } => "video-x-generic-symbolic",
        SourceKind::Image { .. } => "image-x-generic-symbolic",
    }
}

/// Dispositivo, pantalla o tamaño, para los subtítulos.
pub fn source_detail(kind: &SourceKind) -> String {
    match kind {
        SourceKind::Screen | SourceKind::Window => "elegida en el portal".into(),
        SourceKind::Microphone => "dispositivo predeterminado".into(),
        SourceKind::AppAudio(app) => app.name.clone(),
        SourceKind::Browser { width, height, .. } => format!("{width}×{height}"),
        SourceKind::MediaFile { path, .. } | SourceKind::Image { path } => file_name(path),
    }
}

/// Nombre del archivo de una ruta, para mostrarlo sin los directorios.
pub fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

pub fn activity(a: Activity) -> &'static str {
    match a {
        Activity::Always => "Siempre activa",
        Activity::WhenVisible => "Solo si es visible",
        Activity::Standby => "En espera",
    }
}

/// Descripción corta de la ruta de vídeo del motor.
pub fn video_path(s: &Snapshot) -> String {
    match &s.capabilities {
        None => "sin datos del motor".into(),
        Some(c) => match &c.video_path {
            Some(VideoPath::Va) => "VA (vacompositor + vah264enc)".into(),
            Some(VideoPath::Software) => "software (compositor + x264enc)".into(),
            None => format!("no disponible: falta {}", c.missing.join(", ")),
        },
    }
}

/// Estado de la sesión de Twitch, en Ajustes: la cuenta conectada (del núcleo) junto con la sesión
/// del chat (`signed_in`, del panel del chat). Para el usuario es una sola.
pub fn twitch_status(t: &Twitch, signed_in: bool) -> String {
    match (&t.connection, &t.account) {
        (TwitchConnection::Requesting, _) => "Pidiendo un código a Twitch…".into(),
        (TwitchConnection::Waiting { .. }, _) => {
            "Autoriza a Jito en la ventana de Twitch que se ha abierto.".into()
        }
        (TwitchConnection::Idle, Some(account)) if signed_in => {
            format!("Sesión iniciada como «{account}».")
        }
        (TwitchConnection::Idle, Some(account)) => format!(
            "Cuenta «{account}» conectada, pero el chat no tiene tu sesión: inicia sesión aquí, \
             en Jito, para verlo y escribir en él."
        ),
        (TwitchConnection::Idle, None) => "Sin sesión.".into(),
    }
}
