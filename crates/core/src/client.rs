//! Frontera núcleo ↔ UI. La UI envía órdenes y se redibuja con la
//! instantánea que publica el núcleo; cada instantánea lleva un número de revisión que sube con
//! cada cambio. Ningún tipo de GStreamer aparece aquí y la stream key solo viaja de la UI
//! al núcleo.

use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use tomate_protocol::engine::Secret;
pub use tomate_protocol::engine::{AudioApp, AudioLevel, Capabilities};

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
    /// Canal de Twitch del panel del chat.
    pub chat_channel: Option<String>,
    /// Cuenta de Twitch que rellena el canal y la stream key (regla 17).
    pub twitch: Twitch,
}

impl Snapshot {
    /// Hay algún destino habilitado (transmitiendo o intentándolo).
    pub fn is_live(&self) -> bool {
        self.destinations.iter().any(|d| d.enabled)
    }

    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    /// Nombre que se propone para una fuente nueva de ese tipo, sin repetir ninguno.
    pub fn suggest_source_name(&self, kind: &SourceKind) -> String {
        crate::model::suggest_source_name(kind, self.sources.iter().map(|s| s.name.as_str()))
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
    /// Entra en la pista VOD de Twitch.
    pub in_vod: bool,
    /// Estado que no es «funcionando» (esperando, fallida, sin permiso del portal…).
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SourceKind {
    /// Pantalla elegida en el portal de captura.
    Screen,
    /// Ventana de una aplicación, elegida en el portal de captura.
    Window,
    /// Micrófono predeterminado de PipeWire.
    Microphone,
    /// Audio de una aplicación, elegida entre las que suenan ([`Snapshot::audio_apps`]).
    AppAudio(AudioApp),
    Browser {
        url: String,
        width: u32,
        height: u32,
    },
    /// Archivo de vídeo; con `looping` vuelve a empezar al terminar.
    MediaFile { path: String, looping: bool },
    /// Imagen fija o GIF animado.
    Image { path: String },
}

impl SourceKind {
    pub fn has_video(&self) -> bool {
        matches!(
            self,
            SourceKind::Screen
                | SourceKind::Window
                | SourceKind::Browser { .. }
                | SourceKind::MediaFile { .. }
                | SourceKind::Image { .. }
        )
    }

    pub fn has_audio(&self) -> bool {
        matches!(
            self,
            SourceKind::Microphone
                | SourceKind::AppAudio(_)
                | SourceKind::Browser { .. }
                | SourceKind::MediaFile { .. }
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

#[derive(Clone, Debug, PartialEq)]
pub struct Destination {
    pub id: Id,
    pub name: String,
    /// URL sin la stream key.
    pub url: String,
    pub profile: Id,
    /// Solo se sabe si hay key guardada; el valor nunca llega a la UI (regla 9).
    pub has_key: bool,
    /// El servidor es de Twitch: solo entonces se ofrece la pista VOD.
    pub twitch: bool,
    /// Envía la pista VOD de Twitch (si el servidor es de Twitch).
    pub twitch_vod: bool,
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

/// Cuenta de Twitch. Conectarla trae el canal del chat y la stream key del destino de Twitch; no
/// queda ninguna sesión guardada (regla 17).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Twitch {
    /// Hay Client ID de la aplicación: se puede conectar la cuenta.
    pub available: bool,
    /// Cuenta de la que se trajeron los datos la última vez.
    pub account: Option<String>,
    pub connection: TwitchConnection,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TwitchConnection {
    #[default]
    Idle,
    /// Pidiendo el código a Twitch.
    Requesting,
    /// Esperando a que el usuario autorice a Jito en `verification_uri` (la UI la abre en su
    /// ventana de Twitch, con el código ya puesto, o en el navegador del sistema).
    /// El código no es un token: solo vale junto al código de dispositivo, que no sale del núcleo.
    Waiting {
        user_code: String,
        verification_uri: String,
    },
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
    /// Crea una escena vacía con ese nombre, que no puede estar vacío ni repetido.
    AddScene {
        name: String,
    },
    RemoveScene(Id),
    /// Cambia el nombre de una escena, con la misma validación que `AddScene`.
    RenameScene {
        id: Id,
        name: String,
    },
    /// Sube (hacia el principio de la lista) o baja una escena.
    MoveScene {
        id: Id,
        up: bool,
    },
    /// Crea una fuente global nueva y la añade a la escena. Una pantalla abre antes el diálogo
    /// del portal: la fuente aparece cuando el usuario la elige (o un aviso si cancela).
    AddSource {
        scene: Id,
        kind: SourceKind,
        name: String,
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
    /// Posición y tamaño de un elemento de vídeo en esa escena. Puede salirse del lienzo. La UI
    /// conserva la proporción del elemento al redimensionarlo en la vista previa.
    SetItemRect {
        scene: Id,
        source: Id,
        rect: Rect,
    },
    UpdateSource {
        id: Id,
        name: String,
        activity: Activity,
        kind: SourceKind,
    },
    /// Vuelve a abrir el diálogo del portal para elegir otra pantalla u otra ventana.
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
    /// La fuente entra o no en la pista VOD de Twitch. Se puede cambiar en vivo.
    SetInVod {
        source: Id,
        in_vod: bool,
    },
    SetCanvas(Canvas),
    /// Conecta la cuenta de Twitch: el núcleo pide un código, espera a que el usuario autorice a
    /// Jito con él y guarda el canal y la stream key. Una conexión en curso empieza
    /// de nuevo.
    ConnectTwitch,
    CancelTwitch,
    /// Olvida la cuenta y el canal del chat (la UI lo envía al cerrar sesión); la stream key se
    /// queda en su destino, porque sigue sirviendo para emitir.
    ForgetTwitch,
    UpdateProfile(Profile),
    AddDestination,
    RemoveDestination(Id),
    UpdateDestination {
        id: Id,
        name: String,
        url: String,
        profile: Id,
        /// Pista VOD de Twitch; se ignora si el servidor no es de Twitch.
        twitch_vod: bool,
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
    /// Niveles de audio, unas 20 veces por segundo. Telemetría de ejecución: va fuera de la
    /// instantánea y sin revisión, para no resincronizar la UI con cada medida.
    Levels(Arc<Levels>),
}

/// Niveles de audio de un intervalo, en dBFS por canal. Una fuente que no aparece no entregó
/// audio (inactiva, fuera de programa o motor reiniciándose).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
    /// Mezcla del programa, tras el volumen de cada fuente: lo que se transmite.
    pub program: Option<AudioLevel>,
    /// Cada fuente antes de su volumen y de su silencio (antes del fader).
    pub sources: Vec<(Id, AudioLevel)>,
}

impl Levels {
    pub fn source(&self, id: &str) -> Option<&AudioLevel> {
        self.sources.iter().find(|(s, _)| s == id).map(|(_, l)| l)
    }
}
