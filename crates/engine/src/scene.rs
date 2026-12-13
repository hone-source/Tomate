//! Disposición de las fuentes según la escena de programa. Cambiar de escena o mover un elemento
//! solo toca propiedades de los pads del compositor y del mezclador; no reconstruye pipelines
//! (sección 6, «cambios mínimos»).

use std::collections::HashMap;

use tomate_protocol::engine::{Activity, EngineSpec, Id, Rect, SourceSpec};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VideoLayout {
    pub rect: Rect,
    pub z: u32,
    pub shown: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AudioLayout {
    pub volume: f64,
    pub shown: bool,
    /// Entra también en la mezcla de la VOD.
    pub vod: bool,
}

/// Disposición de una fuente: la parte de vídeo y la de audio, según lo que tenga la fuente (una
/// fuente web tiene las dos).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    pub video: Option<VideoLayout>,
    pub audio: Option<AudioLayout>,
}

impl Layout {
    pub fn shown(&self) -> bool {
        self.video.is_some_and(|v| v.shown) || self.audio.is_some_and(|a| a.shown)
    }
}

/// Disposición de cada fuente del spec. Una fuente que no está en la escena de programa queda
/// oculta (alfa 0) o silenciada. Si aparece varias veces en la misma escena, cuenta la primera.
pub(crate) fn layouts(spec: &EngineSpec) -> HashMap<Id, Layout> {
    let scene = spec
        .program
        .scene
        .as_ref()
        .and_then(|id| spec.scenes.iter().find(|s| &s.id == id));
    let full = Rect {
        x: 0,
        y: 0,
        width: spec.canvas.width,
        height: spec.canvas.height,
    };
    spec.sources
        .iter()
        .map(|src| {
            let item = scene.and_then(|s| s.items.iter().find(|i| i.source == src.id));
            let shown = item.is_some_and(|i| i.visible);
            let layout = Layout {
                video: src.kind.has_video().then(|| VideoLayout {
                    rect: item.and_then(|i| i.rect).unwrap_or(full),
                    z: item.map_or(0, |i| i.z),
                    shown,
                }),
                audio: src.kind.has_audio().then(|| AudioLayout {
                    volume: item.map_or(1.0, |i| i.volume),
                    shown,
                    vod: item.is_none_or(|i| i.vod),
                }),
            };
            (src.id.clone(), layout)
        })
        .collect()
}

/// Si la fuente debe estar abierta según su modo de actividad (sección 5).
pub(crate) fn wanted(src: &SourceSpec, layout: Option<&Layout>) -> bool {
    match src.activity {
        Activity::Always | Activity::Standby => true,
        Activity::WhenVisible => layout.is_some_and(|l| l.shown()),
    }
}
