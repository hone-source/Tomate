//! Persistencia en TOML (sección 9): `settings.toml`, `collection.toml` y `profiles.toml` en
//! `$XDG_CONFIG_HOME/tomate/` (dentro de Flatpak, `~/.var/app/<app-id>/config/tomate/`). Cada
//! archivo lleva `schema_version`; la escritura es atómica (temporal, fsync y rename). Sin file
//! watcher en la v1.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::document::{Collection, Document, Profiles, SCHEMA_VERSION, Settings};

const SETTINGS: &str = "settings.toml";
const COLLECTION: &str = "collection.toml";
const PROFILES: &str = "profiles.toml";

/// Directorio de configuración: `TOMATE_CONFIG_DIR`, o `$XDG_CONFIG_HOME/tomate`, o
/// `~/.config/tomate`.
pub fn default_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TOMATE_CONFIG_DIR") {
        return d.into();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("tomate")
}

/// Contenido de cada archivo en disco, tal como se leyó (antes de migrar y reparar) o se escribió
/// por última vez. `None`: el archivo no existe.
#[derive(Clone, Debug, Default)]
pub struct OnDisk {
    settings: Option<Settings>,
    collection: Option<Collection>,
    profiles: Option<Profiles>,
}

impl OnDisk {
    /// Los tres archivos tienen ya el contenido de `doc`.
    pub fn matches(&self, doc: &Document) -> bool {
        self.settings.as_ref() == Some(&doc.settings)
            && self.collection.as_ref() == Some(&doc.collection)
            && self.profiles.as_ref() == Some(&doc.profiles)
    }
}

/// Lee el documento y lo que hay en disco. Un archivo que falta toma los valores de fábrica; uno
/// ilegible es un error (no se sobrescribe la configuración del usuario por un fallo de lectura).
/// Lo que la migración o la reparación cambien queda distinto de [`OnDisk`], así que el siguiente
/// [`save`] lo escribe.
pub fn load(dir: &Path) -> Result<(Document, OnDisk), String> {
    let on_disk = OnDisk {
        settings: read(&dir.join(SETTINGS))?,
        collection: read(&dir.join(COLLECTION))?,
        profiles: read(&dir.join(PROFILES))?,
    };
    let defaults = Document::default();
    let mut doc = Document {
        settings: on_disk.settings.clone().unwrap_or(defaults.settings),
        collection: on_disk.collection.clone().unwrap_or(defaults.collection),
        profiles: on_disk.profiles.clone().unwrap_or(defaults.profiles),
    };
    migrate(&mut doc)?;
    doc.repair();
    Ok((doc, on_disk))
}

/// Escribe los archivos cuyo contenido en disco difiere de `doc` y anota en `on_disk` cada uno que
/// escribe, también si otro falla después.
pub fn save(dir: &Path, doc: &Document, on_disk: &mut OnDisk) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if on_disk.settings.as_ref() != Some(&doc.settings) {
        write(&dir.join(SETTINGS), &doc.settings)?;
        on_disk.settings = Some(doc.settings.clone());
    }
    if on_disk.collection.as_ref() != Some(&doc.collection) {
        write(&dir.join(COLLECTION), &doc.collection)?;
        on_disk.collection = Some(doc.collection.clone());
    }
    if on_disk.profiles.as_ref() != Some(&doc.profiles) {
        write(&dir.join(PROFILES), &doc.profiles)?;
        on_disk.profiles = Some(doc.profiles.clone());
    }
    Ok(())
}

/// Punto de migración entre versiones del formato. Por ahora solo existe la 1.
fn migrate(doc: &mut Document) -> Result<(), String> {
    let check = |name: &str, v: u32| {
        if v > SCHEMA_VERSION {
            Err(format!(
                "{name}: versión de formato {v} más nueva que la de esta versión de Tomate \
                 ({SCHEMA_VERSION})"
            ))
        } else {
            Ok(())
        }
    };
    check(SETTINGS, doc.settings.schema_version)?;
    check(COLLECTION, doc.collection.schema_version)?;
    check(PROFILES, doc.profiles.schema_version)?;
    doc.settings.schema_version = SCHEMA_VERSION;
    doc.collection.schema_version = SCHEMA_VERSION;
    doc.profiles.schema_version = SCHEMA_VERSION;
    Ok(())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = toml::to_string_pretty(value).map_err(|e| err(&e))?;
    let tmp = path.with_extension("toml.tmp");
    let mut f = fs::File::create(&tmp).map_err(|e| err(&e))?;
    f.write_all(text.as_bytes()).map_err(|e| err(&e))?;
    f.sync_all().map_err(|e| err(&e))?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| err(&e))?;
    // El rename es duradero cuando se sincroniza el directorio.
    if let Some(parent) = path.parent()
        && let Ok(d) = fs::File::open(parent)
    {
        let _ = d.sync_all();
    }
    Ok(())
}
