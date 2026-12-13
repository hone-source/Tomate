//! Modelo del spec del motor con revisión por objeto (sección 6) y validación de los campos
//! inmutables en vivo (regla 8). Mientras se transmite no cambian ni el lienzo ni nada de lo que
//! usa un destino activo (servidor, perfil, pista VOD y codificación): cambiarlo obligaría a
//! reiniciar la salida y cortaría la emisión. El bitrate solo cambiará en vivo con el bitrate
//! dinámico del motor (sección 8).

use std::fmt;

use tomate_protocol::engine::{
    CanvasSpec, DestinationSpec, EncodingProfile, EngineSpec, Id, PreviewSpec, ProgramSpec, Rev,
    SceneSpec, SourceSpec,
};

mod derive;

/// Ancho máximo de la vista previa (sección 10: en torno a 960x540).
const PREVIEW_WIDTH: u32 = 960;
/// Frecuencia máxima de la vista previa.
const PREVIEW_FPS: u32 = 30;

#[derive(Debug, PartialEq)]
pub enum SpecError {
    /// Cambio de un campo inmutable mientras hay un destino transmitiendo.
    ImmutableWhileLive(Immutable),
    UnknownDestination(Id),
}

/// Qué campo inmutable se intentó cambiar.
#[derive(Debug, PartialEq)]
pub enum Immutable {
    CanvasSize,
    CanvasFps,
    /// Codificación de un perfil que usa un destino activo.
    Profile(Id),
    /// Servidor, perfil, uso de key o pista VOD de un destino activo.
    Destination(Id),
}

impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpecError::ImmutableWhileLive(what) => {
                let what = match what {
                    Immutable::CanvasSize => "la resolución del lienzo".to_string(),
                    Immutable::CanvasFps => "los fps del lienzo".to_string(),
                    Immutable::Profile(id) => format!("el perfil «{id}»"),
                    Immutable::Destination(id) => format!("el destino «{id}»"),
                };
                write!(f, "no se puede cambiar {what} con un destino transmitiendo")
            }
            SpecError::UnknownDestination(id) => write!(f, "destino desconocido «{id}»"),
        }
    }
}

impl std::error::Error for SpecError {}

trait Revisioned {
    fn rev(&self) -> Rev;
    fn set_rev(&mut self, rev: Rev);
}

macro_rules! revisioned {
    ($($t:ty),*) => {$(
        impl Revisioned for $t {
            fn rev(&self) -> Rev { self.rev }
            fn set_rev(&mut self, rev: Rev) { self.rev = rev; }
        }
    )*};
}
revisioned!(
    CanvasSpec,
    ProgramSpec,
    SourceSpec,
    SceneSpec,
    EncodingProfile,
    DestinationSpec,
    PreviewSpec
);

pub struct SpecModel {
    spec: EngineSpec,
    last_rev: Rev,
}

impl Default for SpecModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SpecModel {
    pub fn new() -> SpecModel {
        let mut spec = EngineSpec::default();
        spec.canvas.rev = 1;
        spec.program.rev = 1;
        SpecModel { spec, last_rev: 1 }
    }

    pub fn spec(&self) -> &EngineSpec {
        &self.spec
    }

    /// Hay algún destino habilitado (transmitiendo o intentándolo).
    pub fn is_live(&self) -> bool {
        self.spec.destinations.iter().any(|d| d.enabled)
    }

    /// Sustituye el contenido por `desired` (sus revisiones se ignoran) y sube la revisión de
    /// los objetos que cambian. El estado `enabled` de los destinos no se toma de `desired`:
    /// solo cambia con [`SpecModel::set_enabled`], y un destino nuevo empieza deshabilitado
    /// (regla 10). Devuelve si hubo algún cambio.
    pub fn replace(&mut self, mut desired: EngineSpec) -> Result<bool, SpecError> {
        // La vista previa es estado de ejecución: se conserva y sigue al lienzo.
        desired.preview = preview_for(&desired.canvas, self.spec.preview.enabled);
        for d in &mut desired.destinations {
            d.enabled = self
                .spec
                .destinations
                .iter()
                .any(|o| o.id == d.id && o.enabled);
        }
        self.validate(&desired)?;
        let old = &self.spec;
        let mut last = self.last_rev;
        assign(Some(&old.canvas), &mut desired.canvas, &mut last);
        assign(Some(&old.program), &mut desired.program, &mut last);
        assign(Some(&old.preview), &mut desired.preview, &mut last);
        assign_all(&old.sources, &mut desired.sources, |s| &s.id, &mut last);
        assign_all(&old.scenes, &mut desired.scenes, |s| &s.id, &mut last);
        assign_all(&old.profiles, &mut desired.profiles, |s| &s.id, &mut last);
        assign_all(
            &old.destinations,
            &mut desired.destinations,
            |s| &s.id,
            &mut last,
        );
        let changed = desired != self.spec;
        self.spec = desired;
        self.last_rev = last;
        Ok(changed)
    }

    /// Habilita o deshabilita un destino. Devuelve si cambió.
    pub fn set_enabled(&mut self, id: &Id, enabled: bool) -> Result<bool, SpecError> {
        let d = self
            .spec
            .destinations
            .iter_mut()
            .find(|d| &d.id == id)
            .ok_or_else(|| SpecError::UnknownDestination(id.clone()))?;
        if d.enabled == enabled {
            return Ok(false);
        }
        self.last_rev += 1;
        d.enabled = enabled;
        d.rev = self.last_rev;
        Ok(true)
    }

    /// Habilita o deshabilita la vista previa. Devuelve si cambió.
    pub fn set_preview(&mut self, enabled: bool) -> bool {
        let mut new = preview_for(&self.spec.canvas, enabled);
        new.rev = self.spec.preview.rev;
        if new == self.spec.preview {
            return false;
        }
        self.last_rev += 1;
        new.rev = self.last_rev;
        self.spec.preview = new;
        true
    }

    /// Regla 8: con un destino transmitiendo no cambian resolución ni fps del lienzo, y de cada
    /// destino activo no cambian su servidor, su perfil, su pista VOD ni la codificación de ese
    /// perfil.
    fn validate(&self, new: &EngineSpec) -> Result<(), SpecError> {
        if !self.is_live() {
            return Ok(());
        }
        let (a, b) = (&self.spec.canvas, &new.canvas);
        if (a.width, a.height) != (b.width, b.height) {
            return Err(SpecError::ImmutableWhileLive(Immutable::CanvasSize));
        }
        if a.fps != b.fps {
            return Err(SpecError::ImmutableWhileLive(Immutable::CanvasFps));
        }
        let encoding = |spec: &EngineSpec, profile: &Id| {
            spec.profiles
                .iter()
                .find(|p| &p.id == profile)
                .map(|p| (p.video.clone(), p.audio.clone()))
        };
        for d in self.spec.destinations.iter().filter(|d| d.enabled) {
            let Some(n) = new.destinations.iter().find(|n| n.id == d.id) else {
                continue;
            };
            if (&n.url, &n.profile, n.uses_key, n.vod_track)
                != (&d.url, &d.profile, d.uses_key, d.vod_track)
            {
                return Err(SpecError::ImmutableWhileLive(Immutable::Destination(
                    d.id.clone(),
                )));
            }
            if encoding(&self.spec, &d.profile) != encoding(new, &n.profile) {
                return Err(SpecError::ImmutableWhileLive(Immutable::Profile(
                    d.profile.clone(),
                )));
            }
        }
        Ok(())
    }
}

/// Vista previa con la proporción del lienzo: 960 de ancho (o el del lienzo si es menor), alto par
/// y como mucho 30 fps.
fn preview_for(canvas: &CanvasSpec, enabled: bool) -> PreviewSpec {
    let width = canvas.width.min(PREVIEW_WIDTH) & !1;
    let height = if canvas.width == 0 {
        0
    } else {
        ((u64::from(width) * u64::from(canvas.height) / u64::from(canvas.width)) as u32 + 1) & !1
    };
    PreviewSpec {
        rev: 0,
        enabled,
        width,
        height,
        fps: canvas.fps.min(PREVIEW_FPS),
    }
}

/// Conserva la revisión de `old` si el objeto no cambió; si cambió, le da una nueva.
fn assign<T: Revisioned + PartialEq>(old: Option<&T>, new: &mut T, last: &mut Rev) {
    if let Some(o) = old {
        new.set_rev(o.rev());
        if o == new {
            return;
        }
    }
    *last += 1;
    new.set_rev(*last);
}

fn assign_all<T: Revisioned + PartialEq>(
    old: &[T],
    new: &mut [T],
    id: impl Fn(&T) -> &Id,
    last: &mut Rev,
) {
    for n in new.iter_mut() {
        let o = old.iter().find(|o| id(o) == id(n));
        assign(o, n, last);
    }
}
