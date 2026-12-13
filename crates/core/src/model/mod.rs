//! Modelo persistente del usuario: ajustes, colección (escenas y fuentes) y perfiles
//! (codificación y destinos). Las operaciones de edición, con su validación, están en [`edit`];
//! la escritura en disco, en [`persist`], y la derivación al spec del motor, en `crate::spec`. El
//! estado de ejecución (destinos habilitados, estado del motor, sesiones del portal) no está aquí y
//! no se persiste.

use serde::{Deserialize, Serialize};
use tomate_protocol::engine::AudioApp;

use crate::client::{Activity, Canvas, Id, Profile, Rect, SourceKind};
use crate::services::portal::CaptureKind;

mod edit;
pub(crate) use edit::suggest_source_name;
pub mod persist;

/// Servidor de Twitch que elige solo el más cercano.
pub const TWITCH_INGEST: &str = "rtmp://live.twitch.tv/app";

/// Tamaño de una fuente web: de 16×16 a 3840×2160, los mismos límites que los campos de
/// Propiedades.
const BROWSER_MIN: u32 = 16;
const BROWSER_MAX_WIDTH: u32 = 3840;
const BROWSER_MAX_HEIGHT: u32 = 2160;

/// Versión de los tres archivos. Súbela y añade una migración en `persist` al cambiar el formato.
pub const SCHEMA_VERSION: u32 = 1;

/// `Ok(Some(aviso))` cuando la orden se aplicó con algo que contar.
pub type Outcome = Result<Option<String>, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub settings: Settings,
    pub collection: Collection,
    pub profiles: Profiles,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub schema_version: u32,
    pub canvas: Canvas,
    /// Canal de Twitch del panel del chat (solo lectura, regla 16). No es un secreto.
    #[serde(default)]
    pub chat_channel: Option<String>,
    /// Cuenta de Twitch de la que se trajeron el canal y la stream key (regla 17). Solo el nombre
    /// que se muestra: no hay ninguna sesión guardada.
    #[serde(default)]
    pub twitch_account: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub schema_version: u32,
    pub program: Id,
    #[serde(default)]
    pub sources: Vec<SourceDoc>,
    pub scenes: Vec<SceneDoc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceDoc {
    pub id: Id,
    pub name: String,
    pub kind: SourceKindDoc,
    #[serde(default)]
    pub activity: Activity,
    #[serde(default)]
    pub volume_db: f64,
    #[serde(default)]
    pub muted: bool,
    /// Entra en la pista VOD de Twitch. Se quita, por ejemplo, a la fuente de la música.
    #[serde(default = "yes")]
    pub in_vod: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceKindDoc {
    /// `restore_token` del portal: permite reabrir la misma pantalla sin diálogo (sección 5).
    Screen {
        #[serde(default)]
        restore_token: Option<String>,
    },
    /// Ventana de una aplicación, con su propio `restore_token`. Para el motor es una pantalla
    /// más (sección 5).
    Window {
        #[serde(default)]
        restore_token: Option<String>,
    },
    Microphone,
    /// Audio de una aplicación: binario y nombre tal como los da PipeWire (spike 4).
    AppAudio {
        #[serde(default)]
        binary: Option<String>,
        name: String,
    },
    Browser {
        url: String,
        width: u32,
        height: u32,
    },
    /// Archivo de vídeo. Dentro de Flatpak, la ruta es la del portal de documentos.
    MediaFile {
        path: String,
        #[serde(default = "yes")]
        looping: bool,
    },
    /// Imagen fija o GIF animado. Dentro de Flatpak, la ruta es la del portal de documentos.
    Image {
        path: String,
    },
}

impl SourceKindDoc {
    /// Tipo que se guarda para el que pide la UI, ya validado: es la única validación de los tipos
    /// de fuente, al crearlas y al editarlas. Una pantalla o una ventana salen sin
    /// `restore_token`, que lo pone el portal.
    pub fn from_client(kind: &SourceKind) -> Result<SourceKindDoc, String> {
        Ok(match kind {
            SourceKind::Screen => SourceKindDoc::Screen {
                restore_token: None,
            },
            SourceKind::Window => SourceKindDoc::Window {
                restore_token: None,
            },
            SourceKind::Microphone => SourceKindDoc::Microphone,
            // El nombre se guarda tal cual, sin recortar: el motor lo compara con el que da
            // PipeWire.
            SourceKind::AppAudio(app) => {
                if app.name.trim().is_empty() {
                    return Err("Falta la aplicación".into());
                }
                SourceKindDoc::AppAudio {
                    binary: app.binary.clone(),
                    name: app.name.clone(),
                }
            }
            SourceKind::Browser { url, width, height } => {
                let url = url.trim();
                if url.is_empty() {
                    return Err("La URL no puede estar vacía".into());
                }
                if !(BROWSER_MIN..=BROWSER_MAX_WIDTH).contains(width)
                    || !(BROWSER_MIN..=BROWSER_MAX_HEIGHT).contains(height)
                {
                    return Err(format!(
                        "Tamaño fuera de rango ({BROWSER_MIN}×{BROWSER_MIN} a \
                         {BROWSER_MAX_WIDTH}×{BROWSER_MAX_HEIGHT})"
                    ));
                }
                SourceKindDoc::Browser {
                    url: url.to_string(),
                    width: *width,
                    height: *height,
                }
            }
            SourceKind::MediaFile { path, looping } => SourceKindDoc::MediaFile {
                path: media_path(path)?,
                looping: *looping,
            },
            SourceKind::Image { path } => SourceKindDoc::Image {
                path: media_path(path)?,
            },
        })
    }

    pub fn to_client(&self) -> SourceKind {
        match self {
            SourceKindDoc::Screen { .. } => SourceKind::Screen,
            SourceKindDoc::Window { .. } => SourceKind::Window,
            SourceKindDoc::Microphone => SourceKind::Microphone,
            SourceKindDoc::AppAudio { binary, name } => SourceKind::AppAudio(AudioApp {
                binary: binary.clone(),
                name: name.clone(),
            }),
            SourceKindDoc::Browser { url, width, height } => SourceKind::Browser {
                url: url.clone(),
                width: *width,
                height: *height,
            },
            SourceKindDoc::MediaFile { path, looping } => SourceKind::MediaFile {
                path: path.clone(),
                looping: *looping,
            },
            SourceKindDoc::Image { path } => SourceKind::Image { path: path.clone() },
        }
    }

    /// Pantalla o ventana: lo que se pide al portal de captura.
    pub fn capture(&self) -> Option<CaptureKind> {
        match self {
            SourceKindDoc::Screen { .. } => Some(CaptureKind::Screen),
            SourceKindDoc::Window { .. } => Some(CaptureKind::Window),
            _ => None,
        }
    }

    pub fn is_capture(&self) -> bool {
        self.capture().is_some()
    }

    /// Fuente de captura del tipo dado, con el token que devolvió el portal.
    pub fn capture_with(kind: CaptureKind, restore_token: Option<String>) -> SourceKindDoc {
        match kind {
            CaptureKind::Screen => SourceKindDoc::Screen { restore_token },
            CaptureKind::Window => SourceKindDoc::Window { restore_token },
        }
    }

    /// Token del portal de una pantalla o una ventana.
    pub fn restore_token(&self) -> Option<&str> {
        match self {
            SourceKindDoc::Screen { restore_token } | SourceKindDoc::Window { restore_token } => {
                restore_token.as_deref()
            }
            _ => None,
        }
    }

    pub fn is_browser(&self) -> bool {
        matches!(self, SourceKindDoc::Browser { .. })
    }

    /// Tiene imagen: ocupa un rect en las escenas.
    pub fn has_video(&self) -> bool {
        match self {
            SourceKindDoc::Screen { .. }
            | SourceKindDoc::Window { .. }
            | SourceKindDoc::Browser { .. }
            | SourceKindDoc::MediaFile { .. }
            | SourceKindDoc::Image { .. } => true,
            SourceKindDoc::Microphone | SourceKindDoc::AppAudio { .. } => false,
        }
    }

    /// Se encaja a su tamaño real: entra a lienzo completo, el núcleo la encaja en cuanto el motor
    /// anuncia su tamaño (`SourceSize`) y, al añadirla a otra escena, conserva el rect que ya
    /// tiene. Una pantalla se queda a lienzo completo.
    pub fn fits_to_size(&self) -> bool {
        match self {
            SourceKindDoc::Window { .. }
            | SourceKindDoc::MediaFile { .. }
            | SourceKindDoc::Image { .. } => true,
            SourceKindDoc::Screen { .. }
            | SourceKindDoc::Microphone
            | SourceKindDoc::AppAudio { .. }
            | SourceKindDoc::Browser { .. } => false,
        }
    }

    /// Ruta de un vídeo o una imagen.
    pub fn file_path(&self) -> Option<&str> {
        match self {
            SourceKindDoc::MediaFile { path, .. } | SourceKindDoc::Image { path } => Some(path),
            _ => None,
        }
    }
}

/// Ruta de un archivo de vídeo o de imagen: absoluta, porque el motor no comparte el directorio de
/// trabajo.
fn media_path(path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Falta el archivo".into());
    }
    if !std::path::Path::new(path).is_absolute() {
        return Err("La ruta del archivo debe ser absoluta".into());
    }
    Ok(path.to_string())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneDoc {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub items: Vec<ItemDoc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemDoc {
    pub source: Id,
    #[serde(default)]
    pub rect: Option<Rect>,
    #[serde(default = "yes")]
    pub visible: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profiles {
    pub schema_version: u32,
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub destinations: Vec<DestinationDoc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DestinationDoc {
    pub id: Id,
    pub name: String,
    /// URL sin la stream key.
    pub url: String,
    pub profile: Id,
    /// Referencia a la key en el almacén de secretos; el valor nunca va al archivo (regla 9).
    #[serde(default)]
    pub key_ref: Option<String>,
    /// Envía la pista VOD de Twitch (solo en un servidor de Twitch).
    #[serde(default)]
    pub twitch_vod: bool,
}

impl Default for Document {
    /// Primer arranque: lienzo 1080p30, una escena vacía, un perfil y un destino de Twitch sin key.
    fn default() -> Document {
        Document {
            settings: Settings {
                schema_version: SCHEMA_VERSION,
                canvas: Canvas {
                    width: 1920,
                    height: 1080,
                    fps: 30,
                },
                chat_channel: None,
                twitch_account: None,
            },
            collection: Collection {
                schema_version: SCHEMA_VERSION,
                program: "escena-1".into(),
                sources: Vec::new(),
                scenes: vec![SceneDoc {
                    id: "escena-1".into(),
                    name: "Escena".into(),
                    items: Vec::new(),
                }],
            },
            profiles: Profiles {
                schema_version: SCHEMA_VERSION,
                profiles: vec![Profile {
                    id: "perfil-1".into(),
                    name: "1080p".into(),
                    width: 1920,
                    height: 1080,
                    bitrate_kbps: 6000,
                    keyframe_s: 2,
                    audio_kbps: 160,
                }],
                destinations: vec![DestinationDoc {
                    id: "destino-1".into(),
                    name: "Twitch".into(),
                    url: TWITCH_INGEST.into(),
                    profile: "perfil-1".into(),
                    key_ref: None,
                    twitch_vod: false,
                }],
            },
        }
    }
}

impl Document {
    pub fn source(&self, id: &str) -> Option<&SourceDoc> {
        self.collection.sources.iter().find(|s| s.id == id)
    }

    pub fn destination(&self, id: &str) -> Option<&DestinationDoc> {
        self.profiles.destinations.iter().find(|d| d.id == id)
    }

    /// Primer destino cuyo servidor es de Twitch.
    pub fn twitch_destination(&self) -> Option<&DestinationDoc> {
        self.profiles
            .destinations
            .iter()
            .find(|d| is_twitch_url(&d.url))
    }

    pub fn source_mut(&mut self, id: &str) -> Result<&mut SourceDoc, String> {
        self.collection
            .sources
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| "Fuente desconocida".into())
    }

    pub fn destination_mut(&mut self, id: &str) -> Result<&mut DestinationDoc, String> {
        self.profiles
            .destinations
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| "Destino desconocido".into())
    }

    fn scene_mut(&mut self, id: &str) -> Result<&mut SceneDoc, String> {
        self.collection
            .scenes
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| "Escena desconocida".into())
    }

    /// Repara referencias rotas de un archivo editado a mano: programa inexistente, elementos de
    /// fuentes que no existen, perfiles que faltan.
    pub fn repair(&mut self) {
        if self.collection.scenes.is_empty() {
            *self = Document {
                settings: self.settings.clone(),
                profiles: self.profiles.clone(),
                ..Document::default()
            };
        }
        let c = &mut self.collection;
        if !c.scenes.iter().any(|s| s.id == c.program) {
            c.program = c.scenes[0].id.clone();
        }
        let sources: Vec<Id> = c.sources.iter().map(|s| s.id.clone()).collect();
        for sc in &mut c.scenes {
            sc.items.retain(|i| sources.contains(&i.source));
        }
        if self.profiles.profiles.is_empty() {
            self.profiles.profiles = Document::default().profiles.profiles;
        }
        for p in &mut self.profiles.profiles {
            if is_auto_name(&p.name) {
                p.name = auto_name(p.height);
            }
        }
        let first = self.profiles.profiles[0].id.clone();
        let profiles: Vec<Id> = self
            .profiles
            .profiles
            .iter()
            .map(|p| p.id.clone())
            .collect();
        for d in &mut self.profiles.destinations {
            if !profiles.contains(&d.profile) {
                d.profile = first.clone();
            }
        }
    }
}

/// El host de la URL es de Twitch: `twitch.tv` o sus ingestas (`*.contribute.live-video.net`).
pub(crate) fn is_twitch_url(url: &str) -> bool {
    let rest = url.trim().split_once("://").map_or("", |(_, r)| r);
    let host = rest
        .split(['/', ':', '?'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "twitch.tv"
        || host.ends_with(".twitch.tv")
        || host.ends_with(".contribute.live-video.net")
}

/// Nombre automático de un perfil según su altura («720p»). Un nombre con esa forma se considera
/// automático y sigue a la resolución; cualquier otro lo puso el usuario y se respeta.
fn auto_name(height: u32) -> String {
    format!("{height}p")
}

fn is_auto_name(name: &str) -> bool {
    name.strip_suffix('p')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
