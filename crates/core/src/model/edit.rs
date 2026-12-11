//! Operaciones de edición del documento. Cada una valida lo que recibe y devuelve un error para
//! la UI si no se puede aplicar.

use super::{
    DestinationDoc, Document, ItemDoc, Outcome, SceneDoc, SourceDoc, SourceKindDoc, TWITCH_INGEST,
    auto_name, is_auto_name,
};
use crate::client::{Activity, Canvas, Id, Profile, Rect, SourceKind};

impl Document {
    pub fn set_program(&mut self, id: &str) -> Outcome {
        self.scene_mut(id)?;
        self.collection.program = id.to_string();
        Ok(None)
    }

    pub fn add_scene(&mut self, name: &str) -> Outcome {
        let name = self.scene_name(None, name)?;
        let c = &mut self.collection;
        let id = new_id("escena", c.scenes.iter().map(|s| s.id.as_str()));
        c.scenes.push(SceneDoc {
            id,
            name,
            items: Vec::new(),
        });
        Ok(None)
    }

    pub fn rename_scene(&mut self, id: &str, name: &str) -> Outcome {
        let name = self.scene_name(Some(id), name)?;
        self.scene_mut(id)?.name = name;
        Ok(None)
    }

    /// Sube (hacia el principio de la lista) o baja una escena. En los extremos no hace nada.
    pub fn move_scene(&mut self, id: &str, up: bool) -> Outcome {
        self.scene_mut(id)?;
        let scenes = &mut self.collection.scenes;
        if let Some(i) = scenes.iter().position(|s| s.id == id) {
            let j = if up { i.wrapping_sub(1) } else { i + 1 };
            if j < scenes.len() {
                scenes.swap(i, j);
            }
        }
        Ok(None)
    }

    /// Valida el nombre de una escena: no vacío ni repetido en otra escena (`own` es la que se
    /// renombra, que puede quedarse con el suyo). Devuelve el nombre recortado.
    fn scene_name(&self, own: Option<&str>, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("El nombre no puede estar vacío".into());
        }
        if self
            .collection
            .scenes
            .iter()
            .any(|s| Some(s.id.as_str()) != own && s.name == name)
        {
            return Err(format!("Ya hay una escena llamada «{name}»"));
        }
        Ok(name.to_string())
    }

    /// Valida el nombre de una fuente: no vacío ni repetido en otra fuente (`own` es la que se
    /// renombra). Devuelve el nombre recortado.
    pub(crate) fn source_name(&self, own: Option<&str>, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("El nombre no puede estar vacío".into());
        }
        if self
            .collection
            .sources
            .iter()
            .any(|s| Some(s.id.as_str()) != own && s.name == name)
        {
            return Err(format!("Ya hay una fuente llamada «{name}»"));
        }
        Ok(name.to_string())
    }

    /// `name`, o `name 2`, `name 3`… si otra fuente ya se llama así.
    pub(crate) fn free_source_name(&self, name: &str) -> String {
        unique_name(
            name.trim(),
            self.collection.sources.iter().map(|s| s.name.as_str()),
        )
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
    /// Crea una fuente global con el nombre dado y la añade a la escena.
    pub fn add_source(
        &mut self,
        scene: &str,
        kind: SourceKindDoc,
        name: &str,
    ) -> Result<Id, String> {
        self.scene_mut(scene)?;
        let name = self.source_name(None, name)?;
        let c = &mut self.collection;
        let id = new_id("fuente", c.sources.iter().map(|s| s.id.as_str()));
        let rect = default_rect(&kind);
        // Un archivo solo se reproduce mientras se ve y vuelve a empezar al volver a verse; el
        // resto de fuentes está siempre activa (tabla de la sección 5).
        let activity = match kind {
            SourceKindDoc::MediaFile { .. } => Activity::WhenVisible,
            _ => Activity::Always,
        };
        c.sources.push(SourceDoc {
            id: id.clone(),
            name,
            kind,
            activity,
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
        let kind = self.source_mut(source)?.kind.clone();
        // Una ventana, un vídeo o una imagen ya encajados a su tamaño conservan el rect que tienen
        // en otra escena.
        let current = matches!(
            kind,
            SourceKindDoc::Window { .. }
                | SourceKindDoc::MediaFile { .. }
                | SourceKindDoc::Image { .. }
        )
        .then(|| {
            self.collection
                .scenes
                .iter()
                .flat_map(|s| &s.items)
                .find(|i| i.source == source)
                .and_then(|i| i.rect)
        })
        .flatten();
        let rect = current.or_else(|| default_rect(&kind));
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

    /// Cambia el rect de un elemento de vídeo solo en esa escena. Puede salirse del lienzo, pero
    /// sin valores absurdos.
    pub fn set_item_rect(&mut self, scene: &str, source: &str, rect: Rect) -> Outcome {
        let Rect { x, y, w, h } = rect;
        if ![x, y, w, h].iter().all(|v| v.is_finite())
            || !(w > 0.0 && w <= 10.0 && h > 0.0 && h <= 10.0)
            || !(-10.0..=10.0).contains(&x)
            || !(-10.0..=10.0).contains(&y)
        {
            return Err("Posición o tamaño fuera de rango".into());
        }
        let item = self
            .scene_mut(scene)?
            .items
            .iter_mut()
            .find(|i| i.source == source)
            .ok_or("La fuente no está en la escena")?;
        let slot = item.rect.as_mut().ok_or("La fuente no tiene imagen")?;
        *slot = rect;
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
        let name = self.source_name(Some(id), name)?;
        let src = self.source_mut(id)?;
        src.kind = match (&src.kind, kind) {
            (SourceKindDoc::Screen { .. }, SourceKind::Screen)
            | (SourceKindDoc::Window { .. }, SourceKind::Window) => src.kind.clone(),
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
            (SourceKindDoc::MediaFile { .. }, SourceKind::MediaFile { path, looping }) => {
                SourceKindDoc::MediaFile {
                    path: media_path(path)?,
                    looping: *looping,
                }
            }
            (SourceKindDoc::Image { .. }, SourceKind::Image { path }) => SourceKindDoc::Image {
                path: media_path(path)?,
            },
            _ => return Err("No se puede cambiar el tipo de una fuente".into()),
        };
        src.name = name;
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

    /// Encaja una fuente en todas sus escenas a su tamaño real en píxeles, reducida si no cabe en
    /// el lienzo, con su proporción y centrada.
    pub fn fit_to_size(&mut self, source: &str, width: u32, height: u32) -> Outcome {
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let c = self.settings.canvas;
        let (cw, ch) = (f64::from(c.width), f64::from(c.height));
        let (w, h) = (f64::from(width), f64::from(height));
        let scale = (cw / w).min(ch / h).min(1.0);
        let (rw, rh) = (w * scale / cw, h * scale / ch);
        let rect = Rect {
            x: (1.0 - rw) / 2.0,
            y: (1.0 - rh) / 2.0,
            w: rw,
            h: rh,
        };
        for item in self
            .collection
            .scenes
            .iter_mut()
            .flat_map(|s| &mut s.items)
            .filter(|i| i.source == source)
        {
            item.rect = Some(rect);
        }
        Ok(None)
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

    /// Canal del panel del chat: se admite con `@` delante y en mayúsculas; vacío lo quita.
    pub fn set_chat_channel(&mut self, channel: Option<String>) -> Outcome {
        let channel = channel
            .map(|c| c.trim().trim_start_matches('@').to_ascii_lowercase())
            .filter(|c| !c.is_empty());
        if let Some(c) = &channel
            && (c.len() > 25
                || !c
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        {
            return Err(
                "Nombre de canal no válido: solo letras, números y «_», hasta 25 caracteres".into(),
            );
        }
        self.settings.chat_channel = channel;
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
        self.push_destination("Destino", "rtmp://");
        Ok(None)
    }

    /// Destino de Twitch al que va la key de la cuenta conectada: el primero que ya apunta a
    /// Twitch o, si no hay ninguno, uno nuevo con el servidor por defecto.
    pub fn twitch_destination_id(&mut self) -> Id {
        match self.twitch_destination() {
            Some(d) => d.id.clone(),
            None => self.push_destination("Twitch", TWITCH_INGEST),
        }
    }

    /// Destino nuevo sin key, con el primer perfil.
    fn push_destination(&mut self, name: &str, url: &str) -> Id {
        let p = &mut self.profiles;
        let name = unique_name(name, p.destinations.iter().map(|d| d.name.as_str()));
        let id = new_id("destino", p.destinations.iter().map(|d| d.id.as_str()));
        let profile = p.profiles[0].id.clone();
        p.destinations.push(DestinationDoc {
            id: id.clone(),
            name,
            url: url.into(),
            profile,
            key_ref: None,
        });
        id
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
}

/// Nombre de partida de una fuente nueva.
/// Nombre que se propone para una fuente nueva: el de su tipo, sin repetir uno de `existing`.
pub(crate) fn suggest_source_name<'a>(
    kind: &SourceKind,
    existing: impl Iterator<Item = &'a str> + Clone,
) -> String {
    let base = match kind {
        SourceKind::Screen => "Pantalla".into(),
        SourceKind::Window => "Ventana".into(),
        SourceKind::Microphone => "Micrófono".into(),
        SourceKind::AppAudio(app) => format!("Audio de {}", app.name),
        SourceKind::Browser { .. } => "Navegador".into(),
        // El nombre del archivo, sin la extensión.
        SourceKind::MediaFile { path, .. } => file_stem(path).unwrap_or_else(|| "Vídeo".into()),
        SourceKind::Image { path } => file_stem(path).unwrap_or_else(|| "Imagen".into()),
    };
    unique_name(&base, existing)
}

fn file_stem(path: &str) -> Option<String> {
    std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Ruta de un archivo de vídeo o de imagen: absoluta, porque el motor no comparte el directorio de trabajo.
pub(crate) fn media_path(path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Falta el archivo".into());
    }
    if !std::path::Path::new(path).is_absolute() {
        return Err("La ruta del archivo debe ser absoluta".into());
    }
    Ok(path.to_string())
}

fn default_rect(kind: &SourceKindDoc) -> Option<Rect> {
    let (x, y, w, h) = match kind {
        // Una ventana, un vídeo o una imagen entran a lienzo completo; el núcleo los encaja cuando
        // el motor da su tamaño.
        SourceKindDoc::Screen { .. }
        | SourceKindDoc::Window { .. }
        | SourceKindDoc::MediaFile { .. }
        | SourceKindDoc::Image { .. } => (0.0, 0.0, 1.0, 1.0),
        SourceKindDoc::Browser { .. } => (0.25, 0.25, 0.5, 0.5),
        SourceKindDoc::Microphone | SourceKindDoc::AppAudio { .. } => return None,
    };
    Some(Rect { x, y, w, h })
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
