//! Contrato núcleo ↔ motor (sección 6 de `docs/Arquitectura.md`).
//!
//! El núcleo envía el [`EngineSpec`] completo en cada cambio. Cada objeto lleva su revisión; el
//! motor compara por revisión, aplica solo lo que cambió y reporta un [`Status`] con la revisión
//! aplicada. Las únicas órdenes imperativas son las de la sección 6 (se añadirán con las fuentes
//! que las necesitan).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Revisión de un objeto del spec. El núcleo las asigna crecientes.
pub type Rev = u64;

/// Identificador de una fuente, escena, perfil o destino.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(pub String);

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Id {
    fn from(s: &str) -> Id {
        Id(s.to_string())
    }
}

/// Valor secreto (stream key). No se imprime nunca: `Debug` muestra `***` y no implementa
/// `Display`. Solo viaja del núcleo al motor (regla 9).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Secret {
        Secret(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

// ───────────────────────── Spec ─────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineSpec {
    pub canvas: CanvasSpec,
    pub program: ProgramSpec,
    pub sources: Vec<SourceSpec>,
    pub scenes: Vec<SceneSpec>,
    pub profiles: Vec<EncodingProfile>,
    pub destinations: Vec<DestinationSpec>,
    pub preview: PreviewSpec,
}

/// Lienzo. Resolución y fps son inmutables mientras haya un destino transmitiendo (regla 8).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasSpec {
    #[serde(default)]
    pub rev: Rev,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for CanvasSpec {
    fn default() -> CanvasSpec {
        CanvasSpec {
            rev: 0,
            width: 1920,
            height: 1080,
            fps: 30,
        }
    }
}

/// Vista previa del programa (sección 10): rama de baja resolución en el pipeline de producción,
/// entregada por el canal de [`crate::preview`]. No es una salida y no se persiste: el núcleo la
/// habilita mientras la UI la muestra.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewSpec {
    #[serde(default)]
    pub rev: Rev,
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Escena en programa.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProgramSpec {
    #[serde(default)]
    pub rev: Rev,
    pub scene: Option<Id>,
}

/// Fuente global; las escenas solo la referencian (regla 14).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceSpec {
    pub id: Id,
    #[serde(default)]
    pub rev: Rev,
    pub kind: SourceKind,
    #[serde(default)]
    pub activity: Activity,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceKind {
    /// Vídeo sintético (`videotestsrc`), para desarrollo.
    TestVideo {
        pattern: String,
        width: u32,
        height: u32,
    },
    /// Tono sintético; `freq_hz` 0 es silencio. Para desarrollo.
    TestAudio { freq_hz: u32 },
    /// Pantalla por el portal. El núcleo entrega el remoto de PipeWire con
    /// [`CoreToEngine::PipeWireRemote`] para esta misma fuente y este mismo nodo.
    Screen {
        #[serde(default)]
        node_id: u32,
    },
    /// Captura de audio de PipeWire; sin `target`, el dispositivo por defecto.
    AudioCapture {
        #[serde(default)]
        target: Option<String>,
    },
    /// Audio de una aplicación: el motor enlaza los streams de reproducción que coincidan con
    /// [`AudioApp`] a una captura propia de PipeWire (spike 4).
    AppAudio { app: AudioApp },
    /// Página web del browser-host (vídeo y audio). La URL puede llevar un token: no se registra
    /// entera en los logs.
    Browser {
        url: String,
        width: u32,
        height: u32,
    },
    /// Archivo de vídeo (vídeo y audio, si los tiene). Con `looping` vuelve al principio sin
    /// hueco; sin él, al terminar suelta sus pads hasta que la fuente se vuelve a abrir.
    MediaFile { path: String, looping: bool },
    /// Imagen fija (PNG, JPEG, WebP) o GIF animado, que se repite sin fin. El motor la decodifica
    /// entera al abrirla y entrega el cuadro que toca a la frecuencia del lienzo.
    Image { path: String },
}

impl SourceKind {
    pub fn has_video(&self) -> bool {
        matches!(
            self,
            SourceKind::TestVideo { .. }
                | SourceKind::Screen { .. }
                | SourceKind::Browser { .. }
                | SourceKind::MediaFile { .. }
                | SourceKind::Image { .. }
        )
    }

    pub fn has_audio(&self) -> bool {
        matches!(
            self,
            SourceKind::TestAudio { .. }
                | SourceKind::AudioCapture { .. }
                | SourceKind::AppAudio { .. }
                | SourceKind::Browser { .. }
                | SourceKind::MediaFile { .. }
        )
    }
}

/// Aplicación que reproduce audio, tal como la identifica PipeWire en el stream o en su cliente.
/// Con `binary` se compara solo el binario (`application.process.binary`); sin él, el nombre
/// (`application.name`). Las comparaciones no distinguen mayúsculas.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AudioApp {
    #[serde(default)]
    pub binary: Option<String>,
    pub name: String,
}

impl AudioApp {
    pub fn matches(&self, binary: Option<&str>, name: Option<&str>) -> bool {
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        match &self.binary {
            Some(b) => binary.is_some_and(|x| same(x, b)),
            None => name.is_some_and(|x| same(x, &self.name)),
        }
    }
}

/// Modo de actividad (sección 5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    #[default]
    Always,
    /// Solo mientras está visible en la escena de programa.
    WhenVisible,
    /// Abierta a baja frecuencia. Por ahora el motor la trata como `Always`.
    Standby,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneSpec {
    pub id: Id,
    #[serde(default)]
    pub rev: Rev,
    pub items: Vec<SceneItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneItem {
    pub source: Id,
    /// Posición y tamaño en el lienzo (se ignora en fuentes de audio).
    #[serde(default)]
    pub rect: Option<Rect>,
    /// Orden de apilado: mayor queda encima.
    #[serde(default)]
    pub z: u32,
    #[serde(default = "yes")]
    pub visible: bool,
    /// Volumen lineal de las fuentes de audio.
    #[serde(default = "one")]
    pub volume: f64,
    /// La fuente de audio entra también en la mezcla de la pista VOD (sección 5). Con `false`
    /// suena en el directo pero no queda en la VOD de Twitch.
    #[serde(default = "yes")]
    pub vod: bool,
}

fn yes() -> bool {
    true
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Perfil de codificación. Los destinos cuyo perfil tiene la misma codificación comparten un
/// solo encoder (regla 13), aunque los perfiles tengan ids distintos.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EncodingProfile {
    pub id: Id,
    #[serde(default)]
    pub rev: Rev,
    pub video: VideoEncoding,
    pub audio: AudioEncoding,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoEncoding {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
    /// Distancia entre keyframes, en segundos.
    pub keyframe_interval_s: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AudioEncoding {
    pub codec: AudioCodec,
    pub bitrate_kbps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    Aac,
}

/// Destino de red. La stream key no va aquí: llega aparte con [`CoreToEngine::Credentials`]
/// justo antes de habilitarlo (regla 9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DestinationSpec {
    pub id: Id,
    #[serde(default)]
    pub rev: Rev,
    /// URL RTMP sin la key (por ejemplo `rtmp://live.twitch.tv/app`).
    pub url: String,
    /// Si es cierto, el motor añade la key a la URL y no conecta hasta tenerla.
    pub uses_key: bool,
    pub profile: Id,
    /// Tope de la espera entre reintentos de conexión, en segundos. Sin valor, el del motor
    /// (provisional: la sección 8 lo deja por decidir).
    #[serde(default)]
    pub reconnect_max_s: Option<u32>,
    /// Envía, además del audio del programa, la mezcla VOD como segunda pista de audio
    /// (Enhanced RTMP multipista, pista 1): la pista VOD de Twitch (sección 5).
    #[serde(default)]
    pub vod_track: bool,
    /// Ninguna salida arranca sola: el núcleo nunca persiste este campo a cierto (regla 10).
    #[serde(default)]
    pub enabled: bool,
}

// ───────────────────────── Mensajes ─────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub enum CoreToEngine {
    Hello {
        version: String,
    },
    Heartbeat,
    ApplySpec(EngineSpec),
    /// Remoto de PipeWire de una fuente de pantalla, con el node id de su sesión del portal. Lleva
    /// un descriptor adjunto. Llega antes que el spec con ese nodo: el motor solo abre la captura
    /// cuando el nodo del remoto y el del spec coinciden (otra sesión no ve el nodo de la anterior
    /// y `pipewiresrc` bloquearía el hilo de control hasta fallar).
    PipeWireRemote {
        source: Id,
        node_id: u32,
    },
    /// Stream key de un destino. El motor la olvida al deshabilitarlo o quitarlo.
    Credentials {
        destination: Id,
        key: Secret,
    },
    /// Extremo del enlace de medios con el browser-host (ver [`crate::browser`]). Lleva un
    /// descriptor adjunto y sustituye al enlace anterior.
    BrowserLink,
    /// Extremo del canal de vista previa con la app (ver [`crate::preview`]). Lleva un
    /// descriptor adjunto y sustituye al anterior.
    PreviewLink,
    /// Orden puntual: recargar la página de una fuente web (regla 7).
    ReloadBrowser {
        source: Id,
    },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum EngineToCore {
    Hello {
        version: String,
    },
    Heartbeat,
    Capabilities(Capabilities),
    Status(Status),
    Error(EngineError),
    /// Aplicaciones que tienen ahora algún stream de reproducción, sin duplicados y ordenadas.
    /// Se envía al arrancar y cada vez que cambia.
    AudioApps(Vec<AudioApp>),
    /// Tamaño real de la imagen de una pantalla o una ventana, ya recortada a su zona válida. Se
    /// envía con el primer frame y cada vez que cambia. Estado de ejecución: no se persiste.
    SourceSize {
        source: Id,
        width: u32,
        height: u32,
    },
    /// Niveles de audio del último intervalo ([`LEVEL_INTERVAL_MS`]). Telemetría de ejecución:
    /// no es estado ni lleva revisión.
    Levels(Levels),
}

/// Intervalo de medida de los niveles de audio, en milisegundos.
pub const LEVEL_INTERVAL_MS: u64 = 50;
/// Nivel mínimo que reporta el motor, en dBFS.
pub const LEVEL_FLOOR_DB: f32 = -100.0;

/// Niveles de audio de un intervalo. Una fuente que no aparece no entregó audio en él (inactiva,
/// fuera de programa o sin streams).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Levels {
    /// Mezcla del programa, tras el volumen de cada fuente: lo que llega a los encoders.
    pub program: Option<AudioLevel>,
    /// Cada fuente de audio antes de su volumen (antes del fader).
    pub sources: Vec<(Id, AudioLevel)>,
}

/// Nivel de un intervalo, con un valor por canal en dBFS. El motor no baja de [`LEVEL_FLOOR_DB`]
/// (el silencio digital sería −∞).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioLevel {
    pub peak_db: Vec<f32>,
    pub rms_db: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoPath {
    /// `vacompositor` + `vah264enc`: el frame no sale de la GPU.
    Va,
    /// `compositor` + `x264enc`.
    Software,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Ruta de vídeo elegida; `None` si faltan elementos imprescindibles.
    pub video_path: Option<VideoPath>,
    pub video_encoders: Vec<String>,
    /// Elementos imprescindibles que faltan.
    pub missing: Vec<String>,
    /// La ruta elegida mezcla el alfa por píxel de las fuentes web. En la ruta VA hace falta el
    /// `vacompositor` parcheado (`tools/gst-va`); sin él las fuentes web se ven opacas.
    pub web_alpha: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectRef {
    Canvas,
    Program,
    Source(Id),
    Scene(Id),
    Profile(Id),
    Destination(Id),
    Preview,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub object: ObjectRef,
    pub applied_rev: Rev,
    pub state: ObjectState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ObjectState {
    /// Aplicado y funcionando.
    Ok,
    /// Inactivo por diseño (fuente «solo si es visible» fuera de programa, destino deshabilitado).
    Inactive,
    /// Esperando algo que falta (remoto de PipeWire, stream key, perfil).
    Waiting {
        reason: String,
    },
    /// Falló al aplicarse; el motor reintenta con espera creciente.
    Failed {
        reason: String,
    },
    Destination(DestinationState),
    /// El objeto ya no está en el spec y el motor lo ha retirado.
    Removed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DestinationState {
    Connecting {
        attempt: u32,
    },
    Live,
    Reconnecting {
        attempt: u32,
        retry_in_ms: u64,
        reason: String,
    },
    /// Error no recuperable (por ejemplo, stream key rechazada): no se reintenta.
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineError {
    pub object: Option<ObjectRef>,
    pub recoverable: bool,
    pub message: String,
}
