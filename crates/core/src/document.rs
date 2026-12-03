//! Modelo persistente del usuario (sección 9): ajustes, colección (escenas y fuentes) y perfiles
//! (codificación y destinos). Aquí viven las operaciones de edición, con su validación, y la
//! derivación al [`EngineSpec`] del motor. El estado de ejecución (destinos habilitados, estado
//! del motor, sesiones del portal) no está aquí y no se persiste (regla 10).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use tomate_protocol::engine::{
    self as proto, AudioApp, AudioCodec, AudioEncoding, CanvasSpec, DestinationSpec,
    EncodingProfile, EngineSpec, ProgramSpec, SceneSpec, SourceSpec, VideoCodec, VideoEncoding,
};

use crate::client::{Activity, Canvas, Id, Profile, Rect, SourceKind};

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
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceKindDoc {
    /// `restore_token` del portal: permite reabrir la misma pantalla sin diálogo (sección 5).
    Screen {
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
}

impl SourceKindDoc {
    pub fn to_client(&self) -> SourceKind {
        match self {
            SourceKindDoc::Screen { .. } => SourceKind::Screen,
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
        }
    }

    pub fn is_screen(&self) -> bool {
        matches!(self, SourceKindDoc::Screen { .. })
    }

    pub fn is_browser(&self) -> bool {
        matches!(self, SourceKindDoc::Browser { .. })
    }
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
                    url: "rtmp://live.twitch.tv/app".into(),
                    profile: "perfil-1".into(),
                    key_ref: None,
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

    // ───────────────────────── Escenas ─────────────────────────

    pub fn set_program(&mut self, id: &str) -> Outcome {
        self.scene_mut(id)?;
        self.collection.program = id.to_string();
        Ok(None)
    }

    pub fn add_scene(&mut self) -> Outcome {
        let c = &mut self.collection;
        let name = unique_name("Escena", c.scenes.iter().map(|s| s.name.as_str()));
        let id = new_id("escena", c.scenes.iter().map(|s| s.id.as_str()));
        c.scenes.push(SceneDoc {
            id,
            name,
            items: Vec::new(),
        });
        Ok(None)
    }

    /// Quita una escena. Devuelve las fuentes que se quedan sin escena y desaparecen.
    pub fn remove_scene(&mut self, id: &str) -> Result<Vec<SourceDoc>, String> {
        if self.collection.scenes.len() <= 1 {
            return Err("Tiene que quedar al menos una escena".into());
        }
        self.scene_mut(id)?;
        let c = &mut self.collection;
        c.scenes.retain(|s| s.id != id);
        if c.program == id {
            c.program = c.scenes[0].id.clone();
        }
        Ok(self.drop_orphans())
    }

    // ───────────────────────── Fuentes ─────────────────────────

    /// Crea una fuente global y la añade a la escena. Devuelve su id.
    pub fn add_source(&mut self, scene: &str, kind: SourceKindDoc) -> Result<Id, String> {
        self.scene_mut(scene)?;
        let c = &mut self.collection;
        let label = match &kind {
            SourceKindDoc::AppAudio { name, .. } => format!("Audio de {name}"),
            k => k.to_client().label().to_string(),
        };
        let name = unique_name(&label, c.sources.iter().map(|s| s.name.as_str()));
        let id = new_id("fuente", c.sources.iter().map(|s| s.id.as_str()));
        let rect = default_rect(&kind);
        c.sources.push(SourceDoc {
            id: id.clone(),
            name,
            kind,
            activity: Activity::Always,
            volume_db: 0.0,
            muted: false,
        });
        self.scene_mut(scene)?.items.push(ItemDoc {
            source: id.clone(),
            rect,
            visible: true,
        });
        Ok(id)
    }

    pub fn add_existing(&mut self, scene: &str, source: &str) -> Outcome {
        let rect = default_rect(&self.source_mut(source)?.kind);
        let sc = self.scene_mut(scene)?;
        if sc.items.iter().any(|i| i.source == source) {
            return Err("La fuente ya está en la escena".into());
        }
        sc.items.push(ItemDoc {
            source: source.to_string(),
            rect,
            visible: true,
        });
        Ok(None)
    }

    /// Quita una fuente de una escena. Devuelve la fuente si ya no queda en ninguna escena.
    pub fn remove_item(&mut self, scene: &str, source: &str) -> Result<Vec<SourceDoc>, String> {
        self.scene_mut(scene)?.items.retain(|i| i.source != source);
        Ok(self.drop_orphans())
    }

    pub fn set_item_visible(&mut self, scene: &str, source: &str, visible: bool) -> Outcome {
        let sc = self.scene_mut(scene)?;
        let item = sc
            .items
            .iter_mut()
            .find(|i| i.source == source)
            .ok_or("La fuente no está en la escena")?;
        item.visible = visible;
        Ok(None)
    }

    pub fn move_item(&mut self, scene: &str, source: &str, up: bool) -> Outcome {
        let items = &mut self.scene_mut(scene)?.items;
        if let Some(i) = items.iter().position(|i| i.source == source) {
            let j = if up { i + 1 } else { i.wrapping_sub(1) };
            if j < items.len() {
                items.swap(i, j);
            }
        }
        Ok(None)
    }

    pub fn update_source(
        &mut self,
        id: &str,
        name: &str,
        activity: Activity,
        kind: &SourceKind,
    ) -> Outcome {
        let name = name.trim();
        if name.is_empty() {
            return Err("El nombre no puede estar vacío".into());
        }
        if self
            .collection
            .sources
            .iter()
            .any(|s| s.id != id && s.name == name)
        {
            return Err(format!("Ya hay una fuente llamada «{name}»"));
        }
        let src = self.source_mut(id)?;
        src.kind = match (&src.kind, kind) {
            (SourceKindDoc::Screen { .. }, SourceKind::Screen) => src.kind.clone(),
            (SourceKindDoc::Microphone, SourceKind::Microphone) => SourceKindDoc::Microphone,
            (SourceKindDoc::AppAudio { .. }, SourceKind::AppAudio(app)) => {
                SourceKindDoc::AppAudio {
                    binary: app.binary.clone(),
                    name: app.name.clone(),
                }
            }
            (SourceKindDoc::Browser { .. }, SourceKind::Browser { url, width, height }) => {
                let url = url.trim();
                if url.is_empty() {
                    return Err("La URL no puede estar vacía".into());
                }
                if !(16..=3840).contains(width) || !(16..=2160).contains(height) {
                    return Err("Tamaño fuera de rango (16×16 a 3840×2160)".into());
                }
                SourceKindDoc::Browser {
                    url: url.to_string(),
                    width: *width,
                    height: *height,
                }
            }
            _ => return Err("No se puede cambiar el tipo de una fuente".into()),
        };
        src.name = name.to_string();
        src.activity = activity;
        Ok(None)
    }

    pub fn set_volume(&mut self, source: &str, db: f64) -> Outcome {
        if !db.is_finite() {
            return Err("Volumen inválido".into());
        }
        self.source_mut(source)?.volume_db = db.clamp(-100.0, 20.0);
        Ok(None)
    }

    pub fn set_muted(&mut self, source: &str, muted: bool) -> Outcome {
        self.source_mut(source)?.muted = muted;
        Ok(None)
    }

    /// Las fuentes que ya no están en ninguna escena desaparecen. Devuelve las quitadas.
    fn drop_orphans(&mut self) -> Vec<SourceDoc> {
        let c = &mut self.collection;
        let used = |id: &Id| {
            c.scenes
                .iter()
                .any(|sc| sc.items.iter().any(|i| &i.source == id))
        };
        let (keep, gone): (Vec<_>, Vec<_>) = c.sources.drain(..).partition(|s| used(&s.id));
        c.sources = keep;
        gone
    }

    // ───────────────────────── Lienzo y perfiles ─────────────────────────

    pub fn set_canvas(&mut self, canvas: Canvas) -> Outcome {
        if !(320..=7680).contains(&canvas.width)
            || !(240..=4320).contains(&canvas.height)
            || !(1..=120).contains(&canvas.fps)
        {
            return Err("Lienzo fuera de rango".into());
        }
        self.settings.canvas = canvas;
        Ok(None)
    }

    pub fn update_profile(&mut self, mut p: Profile) -> Outcome {
        if is_auto_name(&p.name) {
            p.name = auto_name(p.height);
        }
        if p.name.trim().is_empty() {
            return Err("El nombre no puede estar vacío".into());
        }
        if p.width == 0 || p.height == 0 || p.bitrate_kbps == 0 || p.keyframe_s == 0 {
            return Err("Valores del perfil fuera de rango".into());
        }
        let slot = self
            .profiles
            .profiles
            .iter_mut()
            .find(|o| o.id == p.id)
            .ok_or("Perfil desconocido")?;
        *slot = p;
        Ok(None)
    }

    // ───────────────────────── Destinos ─────────────────────────

    pub fn add_destination(&mut self) -> Outcome {
        let p = &mut self.profiles;
        let name = unique_name("Destino", p.destinations.iter().map(|d| d.name.as_str()));
        let id = new_id("destino", p.destinations.iter().map(|d| d.id.as_str()));
        let profile = p.profiles[0].id.clone();
        p.destinations.push(DestinationDoc {
            id,
            name,
            url: "rtmp://".into(),
            profile,
            key_ref: None,
        });
        Ok(None)
    }

    pub fn update_destination(
        &mut self,
        id: &str,
        name: &str,
        url: &str,
        profile: &str,
    ) -> Outcome {
        let name = name.trim();
        if name.is_empty() {
            return Err("El nombre no puede estar vacío".into());
        }
        if !self.profiles.profiles.iter().any(|p| p.id == profile) {
            return Err("Perfil desconocido".into());
        }
        let d = self.destination_mut(id)?;
        d.name = name.to_string();
        d.url = url.trim().to_string();
        d.profile = profile.to_string();
        Ok(None)
    }

    // ───────────────────────── Derivación ─────────────────────────

    /// Spec del motor que corresponde a este documento. `screens` da el node id de PipeWire de
    /// cada pantalla con la sesión del portal abierta (0 si no la hay: el motor espera).
    pub fn engine_spec(&self, screens: &HashMap<Id, u32>) -> EngineSpec {
        let canvas = self.settings.canvas;
        let sources = self
            .collection
            .sources
            .iter()
            .map(|s| SourceSpec {
                id: proto::Id(s.id.clone()),
                rev: 0,
                kind: match &s.kind {
                    SourceKindDoc::Screen { .. } => proto::SourceKind::Screen {
                        node_id: screens.get(&s.id).copied().unwrap_or(0),
                    },
                    SourceKindDoc::Microphone => proto::SourceKind::AudioCapture { target: None },
                    SourceKindDoc::AppAudio { binary, name } => proto::SourceKind::AppAudio {
                        app: AudioApp {
                            binary: binary.clone(),
                            name: name.clone(),
                        },
                    },
                    SourceKindDoc::Browser { url, width, height } => proto::SourceKind::Browser {
                        url: url.clone(),
                        width: *width,
                        height: *height,
                    },
                },
                activity: match s.activity {
                    Activity::Always => proto::Activity::Always,
                    Activity::WhenVisible => proto::Activity::WhenVisible,
                    Activity::Standby => proto::Activity::Standby,
                },
            })
            .collect();
        let scenes = self
            .collection
            .scenes
            .iter()
            .map(|sc| SceneSpec {
                id: proto::Id(sc.id.clone()),
                rev: 0,
                items: sc
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(z, i)| {
                        let src = self.source(&i.source)?;
                        let video = src.kind.to_client().has_video();
                        Some(proto::SceneItem {
                            source: proto::Id(i.source.clone()),
                            rect: i.rect.filter(|_| video).map(|r| to_pixels(r, canvas)),
                            z: z as u32 + 1,
                            visible: i.visible,
                            volume: linear_volume(src),
                        })
                    })
                    .collect(),
            })
            .collect();
        let profiles = self
            .profiles
            .profiles
            .iter()
            .map(|p| EncodingProfile {
                id: proto::Id(p.id.clone()),
                rev: 0,
                video: VideoEncoding {
                    codec: VideoCodec::H264,
                    width: p.width,
                    height: p.height,
                    bitrate_kbps: p.bitrate_kbps,
                    keyframe_interval_s: p.keyframe_s,
                },
                audio: AudioEncoding {
                    codec: AudioCodec::Aac,
                    bitrate_kbps: p.audio_kbps,
                },
            })
            .collect();
        let destinations = self
            .profiles
            .destinations
            .iter()
            .map(|d| DestinationSpec {
                id: proto::Id(d.id.clone()),
                rev: 0,
                url: d.url.clone(),
                uses_key: d.key_ref.is_some(),
                profile: proto::Id(d.profile.clone()),
                reconnect_max_s: None,
                // Lo decide `SpecModel` (regla 10).
                enabled: false,
            })
            .collect();
        EngineSpec {
            canvas: CanvasSpec {
                rev: 0,
                width: canvas.width,
                height: canvas.height,
                fps: canvas.fps,
            },
            program: ProgramSpec {
                rev: 0,
                scene: Some(proto::Id(self.collection.program.clone())),
            },
            sources,
            scenes,
            profiles,
            destinations,
            // Estado de ejecución: lo pone `SpecModel`.
            preview: Default::default(),
        }
    }
}

/// Volumen lineal del motor: 0 si está silenciada.
fn linear_volume(s: &SourceDoc) -> f64 {
    if s.muted {
        0.0
    } else {
        10f64.powf(s.volume_db / 20.0)
    }
}

fn to_pixels(r: Rect, c: Canvas) -> proto::Rect {
    let (cw, ch) = (f64::from(c.width), f64::from(c.height));
    proto::Rect {
        x: (r.x * cw).round() as i32,
        y: (r.y * ch).round() as i32,
        width: (r.w * cw).round().max(1.0) as u32,
        height: (r.h * ch).round().max(1.0) as u32,
    }
}

fn default_rect(kind: &SourceKindDoc) -> Option<Rect> {
    let (x, y, w, h) = match kind {
        SourceKindDoc::Screen { .. } => (0.0, 0.0, 1.0, 1.0),
        SourceKindDoc::Browser { .. } => (0.25, 0.25, 0.5, 0.5),
        SourceKindDoc::Microphone | SourceKindDoc::AppAudio { .. } => return None,
    };
    Some(Rect { x, y, w, h })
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

/// «Base», o «Base 2», «Base 3»… si ya existe.
fn unique_name<'a>(base: &str, existing: impl Iterator<Item = &'a str> + Clone) -> String {
    if !existing.clone().any(|n| n == base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|c| !existing.clone().any(|n| n == c))
        .expect("siempre hay un nombre libre")
}

/// `prefijo-N` con el menor N libre.
fn new_id<'a>(prefix: &str, existing: impl Iterator<Item = &'a str> + Clone) -> Id {
    (1..)
        .map(|n| format!("{prefix}-{n}"))
        .find(|c| !existing.clone().any(|e| e == c))
        .expect("siempre hay un id libre")
}
