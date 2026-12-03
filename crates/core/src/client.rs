//! Frontera núcleo ↔ UI (regla 4 y sección 9). La UI envía órdenes y se redibuja con la
//! instantánea que publica el núcleo; cada instantánea lleva un número de revisión que sube con
//! cada cambio. Ningún tipo de GStreamer aparece aquí (regla 1) y la stream key solo viaja de la UI
//! al núcleo (regla 9).

use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use tomate_protocol::engine::Secret;
pub use tomate_protocol::engine::{AudioApp, Capabilities};

pub type Id = String;

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Sube con cada instantánea distinta de la anterior. La UI descarta las que lleguen con una
    /// revisión menor o igual a la que ya tiene.
    pub rev: u64,
    pub canvas: Canvas,
    /// Escena en programa. Sin modo estudio, es también la que se edita.
    pub program: Id,
    pub sources: Vec<Source>,
    pub scenes: Vec<Scene>,
    pub profiles: Vec<Profile>,
    pub destinations: Vec<Destination>,
    /// Desde cuándo hay algún destino habilitado; la UI cuenta el tiempo en vivo por su cuenta.
    pub live_since: Option<Instant>,
    pub engine: ProcessState,
    pub browser_host: ProcessState,
    /// Lo que informó el motor al arrancar.
    pub capabilities: Option<Capabilities>,
    /// Aplicaciones que reproducen audio ahora, según el motor (vacía si no está en marcha).
    pub audio_apps: Vec<AudioApp>,
}

impl Snapshot {
    /// Hay algún destino habilitado (transmitiendo o intentándolo).
    pub fn is_live(&self) -> bool {
        self.destinations.iter().any(|d| d.enabled)
    }

    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    pub fn program_scene(&self) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.id == self.program)
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn destination(&self, id: &str) -> Option<&Destination> {
        self.destinations.iter().find(|d| d.id == id)
    }

    /// Otros destinos con el mismo perfil: comparten una sola codificación (regla 13).
    pub fn sharing_with(&self, d: &Destination) -> Vec<&Destination> {
        self.destinations
            .iter()
            .filter(|o| o.id != d.id && o.profile == d.profile)
            .collect()
    }

    /// Descripción corta de la ruta de vídeo del motor.
    pub fn video_path(&self) -> String {
        use tomate_protocol::engine::VideoPath;
        match &self.capabilities {
            None => "sin datos del motor".into(),
            Some(c) => match &c.video_path {
                Some(VideoPath::Va) => "VA (vacompositor + vah264enc)".into(),
                Some(VideoPath::Software) => "software (compositor + x264enc)".into(),
                None => format!("no disponible: falta {}", c.missing.join(", ")),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Fuente global; las escenas solo la referencian (regla 14).
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: Id,
    pub name: String,
    pub kind: SourceKind,
    pub activity: Activity,
    pub volume_db: f64,
    pub muted: bool,
    /// Estado que no es «funcionando» (esperando, fallida, sin permiso del portal…).
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SourceKind {
    /// Pantalla elegida en el portal de captura.
    Screen,
    /// Micrófono predeterminado de PipeWire.
    Microphone,
    /// Audio de una aplicación, elegida entre las que suenan ([`Snapshot::audio_apps`]).
    AppAudio(AudioApp),
    Browser {
        url: String,
        width: u32,
        height: u32,
    },
}

impl SourceKind {
    pub fn label(&self) -> &'static str {
        match self {
            SourceKind::Screen => "Pantalla",
            SourceKind::Microphone => "Micrófono",
            SourceKind::AppAudio(_) => "Audio de aplicación",
            SourceKind::Browser { .. } => "Navegador",
        }
    }

    pub fn icon(&self) -> &'static str {
        match self {
            SourceKind::Screen => "video-display-symbolic",
            SourceKind::Microphone => "audio-input-microphone-symbolic",
            SourceKind::AppAudio(_) => "audio-speakers-symbolic",
            SourceKind::Browser { .. } => "web-browser-symbolic",
        }
    }

    /// Dispositivo, pantalla o tamaño, para los subtítulos.
    pub fn detail(&self) -> String {
        match self {
            SourceKind::Screen => "elegida en el portal".into(),
            SourceKind::Microphone => "dispositivo predeterminado".into(),
            SourceKind::AppAudio(app) => app.name.clone(),
            SourceKind::Browser { width, height, .. } => format!("{width}×{height}"),
        }
    }

    pub fn has_video(&self) -> bool {
        matches!(self, SourceKind::Screen | SourceKind::Browser { .. })
    }

    pub fn has_audio(&self) -> bool {
        matches!(
            self,
            SourceKind::Microphone | SourceKind::AppAudio(_) | SourceKind::Browser { .. }
        )
    }
}

/// Modo de actividad de una fuente (sección 5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    #[default]
    Always,
    WhenVisible,
    Standby,
}

impl Activity {
    pub const ALL: [Activity; 3] = [Activity::Always, Activity::WhenVisible, Activity::Standby];

    pub fn label(self) -> &'static str {
        match self {
            Activity::Always => "Siempre activa",
            Activity::WhenVisible => "Solo si es visible",
            Activity::Standby => "En espera",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub id: Id,
    pub name: String,
    pub items: Vec<SceneItem>,
}

/// Elemento de una escena. El orden del vector es el de apilado: el último queda encima.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneItem {
    pub source: Id,
    /// Sin valor en las fuentes solo de audio.
    pub rect: Option<Rect>,
    pub visible: bool,
}

/// Posición y tamaño relativos al lienzo (0 a 1), para que no dependan de la resolución.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Perfil de codificación. En la v1 el vídeo es siempre H.264 y el audio AAC.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: Id,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
    pub keyframe_s: u32,
    pub audio_kbps: u32,
}

impl Profile {
    pub fn summary(&self, fps: u32) -> String {
        format!("{}p{fps} · {} kbps · H.264", self.height, self.bitrate_kbps)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Destination {
    pub id: Id,
    pub name: String,
    /// URL sin la stream key.
    pub url: String,
    pub profile: Id,
    /// Solo se sabe si hay key guardada; el valor nunca llega a la UI (regla 9).
    pub has_key: bool,
    /// Habilitado (o leyendo su key para habilitarse). No se persiste (regla 10).
    pub enabled: bool,
    pub state: DestState,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DestState {
    Stopped,
    /// Leyendo la stream key del almacén de secretos.
    Starting,
    /// Habilitado, pero el motor espera algo (perfil, key, el propio motor).
    Waiting {
        reason: String,
    },
    Connecting {
        attempt: u32,
    },
    Live,
    Reconnecting {
        attempt: u32,
        retry_in_ms: u64,
        reason: String,
    },
    /// Error no recuperable: no se reintenta.
    Failed {
        reason: String,
    },
}

impl DestState {
    pub fn label(&self) -> &'static str {
        match self {
            DestState::Stopped => "Detenido",
            DestState::Starting | DestState::Waiting { .. } => "Esperando",
            DestState::Connecting { .. } => "Conectando",
            DestState::Live => "En vivo",
            DestState::Reconnecting { .. } => "Reconectando",
            DestState::Failed { .. } => "Fallido",
        }
    }

    /// Clase CSS de la píldora de estado.
    pub fn css(&self) -> &'static str {
        match self {
            DestState::Stopped => "stopped",
            DestState::Starting | DestState::Waiting { .. } | DestState::Connecting { .. } => {
                "connecting"
            }
            DestState::Live => "live",
            DestState::Reconnecting { .. } => "reconnecting",
            DestState::Failed { .. } => "failed",
        }
    }
}

/// Estado de un proceso hijo (motor o browser-host).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessState {
    /// No hace falta (browser-host sin fuentes web).
    Stopped,
    Starting,
    Running,
    /// Terminó o se colgó; el supervisor lo relanza.
    Restarting {
        reason: String,
    },
}

/// Órdenes de la UI al núcleo.
#[derive(Debug)]
pub enum Command {
    /// Identificador de la ventana de la UI (`wayland:<handle>` o `x11:<xid>`) del que cuelgan los
    /// diálogos del portal.
    SetParentWindow(Option<String>),
    SetProgram(Id),
    /// La UI muestra (o deja de mostrar) la vista previa. No se persiste.
    SetPreview(bool),
    AddScene,
    RemoveScene(Id),
    /// Crea una fuente global nueva y la añade a la escena. Una pantalla abre antes el diálogo
    /// del portal: la fuente aparece cuando el usuario la elige (o un aviso si cancela).
    AddSource {
        scene: Id,
        kind: SourceKind,
    },
    /// Añade a la escena una fuente que ya existe (regla 14).
    AddExisting {
        scene: Id,
        source: Id,
    },
    RemoveItem {
        scene: Id,
        source: Id,
    },
    SetItemVisible {
        scene: Id,
        source: Id,
        visible: bool,
    },
    /// Sube (hacia arriba en el apilado) o baja un elemento.
    MoveItem {
        scene: Id,
        source: Id,
        up: bool,
    },
    UpdateSource {
        id: Id,
        name: String,
        activity: Activity,
        kind: SourceKind,
    },
    /// Vuelve a abrir el diálogo del portal para elegir otra pantalla.
    ChooseScreen(Id),
    /// Orden imperativa de la sección 6.
    ReloadBrowser(Id),
    SetVolume {
        source: Id,
        db: f64,
    },
    SetMuted {
        source: Id,
        muted: bool,
    },
    SetCanvas(Canvas),
    UpdateProfile(Profile),
    AddDestination,
    RemoveDestination(Id),
    UpdateDestination {
        id: Id,
        name: String,
        url: String,
        profile: Id,
    },
    /// La key viaja en un solo sentido: el núcleo no la devuelve nunca (regla 9).
    SetStreamKey {
        destination: Id,
        key: Secret,
    },
    SetDestinationEnabled {
        id: Id,
        enabled: bool,
    },
    StartAll,
    StopAll,
}

/// Respuesta a una orden, con la instantánea ya actualizada.
#[derive(Debug)]
pub struct Reply {
    /// `Ok(Some(aviso))` cuando la orden se aplicó con algo que contar.
    pub result: Result<Option<String>, String>,
    pub snapshot: Arc<Snapshot>,
}

/// Lo que el núcleo publica por su cuenta (cambios del motor, resultados asíncronos).
#[derive(Debug)]
pub enum CoreEvent {
    Snapshot(Arc<Snapshot>),
    /// Aviso para el usuario (portal cancelado, key rechazada, error del motor…).
    Notice(String),
}
