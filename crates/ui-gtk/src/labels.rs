//! Textos, iconos y clases CSS con que la UI presenta los tipos del núcleo. El núcleo no sabe cómo
//! se pintan sus datos: solo da el estado.

use tomate_core::client::{Activity, DestState, Profile, Snapshot, SourceKind};
use tomate_protocol::engine::VideoPath;

pub fn source_kind(kind: &SourceKind) -> &'static str {
    match kind {
        SourceKind::Screen => "Pantalla",
        SourceKind::Microphone => "Micrófono",
        SourceKind::AppAudio(_) => "Audio de aplicación",
        SourceKind::Browser { .. } => "Navegador",
    }
}

pub fn source_icon(kind: &SourceKind) -> &'static str {
    match kind {
        SourceKind::Screen => "video-display-symbolic",
        SourceKind::Microphone => "audio-input-microphone-symbolic",
        SourceKind::AppAudio(_) => "audio-speakers-symbolic",
        SourceKind::Browser { .. } => "web-browser-symbolic",
    }
}

/// Dispositivo, pantalla o tamaño, para los subtítulos.
pub fn source_detail(kind: &SourceKind) -> String {
    match kind {
        SourceKind::Screen => "elegida en el portal".into(),
        SourceKind::Microphone => "dispositivo predeterminado".into(),
        SourceKind::AppAudio(app) => app.name.clone(),
        SourceKind::Browser { width, height, .. } => format!("{width}×{height}"),
    }
}

pub fn activity(a: Activity) -> &'static str {
    match a {
        Activity::Always => "Siempre activa",
        Activity::WhenVisible => "Solo si es visible",
        Activity::Standby => "En espera",
    }
}

pub fn profile_summary(p: &Profile, fps: u32) -> String {
    format!("{}p{fps} · {} kbps · H.264", p.height, p.bitrate_kbps)
}

pub fn dest_state(s: &DestState) -> &'static str {
    match s {
        DestState::Stopped => "Detenido",
        DestState::Starting | DestState::Waiting { .. } => "Esperando",
        DestState::Connecting { .. } => "Conectando",
        DestState::Live => "En vivo",
        DestState::Reconnecting { .. } => "Reconectando",
        DestState::Failed { .. } => "Fallido",
    }
}

/// Clase CSS de la píldora de estado de un destino.
pub fn dest_state_css(s: &DestState) -> &'static str {
    match s {
        DestState::Stopped => "stopped",
        DestState::Starting | DestState::Waiting { .. } | DestState::Connecting { .. } => {
            "connecting"
        }
        DestState::Live => "live",
        DestState::Reconnecting { .. } => "reconnecting",
        DestState::Failed { .. } => "failed",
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
