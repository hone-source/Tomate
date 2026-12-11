//! Estado de la vista previa: los elementos de la escena en programa, la selección y el gesto en
//! curso, con lo que hay bajo el puntero.

use std::time::Instant;

use tomate_core::client::{Id, Rect, Snapshot, SourceKind};

use super::geometry::{Corner, Edges, handles};

/// Distancia a una esquina, en píxeles del widget, a la que se agarra su tirador.
const GRAB: f64 = 10.0;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Style {
    Screen,
    Browser,
    Video,
    Image,
}

#[derive(Clone)]
pub(super) struct Item {
    pub(super) source: Id,
    pub(super) style: Style,
    pub(super) name: String,
    pub(super) rect: Rect,
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    /// Redimensiona desde esa esquina, con la opuesta fija.
    Resize(Corner),
    /// Mueve la fuente sin cambiar su tamaño.
    Move,
}

/// Gesto en curso sobre una fuente.
pub(super) struct Drag {
    pub(super) source: Id,
    pub(super) mode: Mode,
    /// Rect al empezar el gesto.
    pub(super) start: Rect,
    /// Bordes del lienzo y de las demás fuentes al empezar el gesto, para el ajuste.
    pub(super) edges: Edges,
    /// Bordes a los que está pegada ahora, para dibujar sus guías.
    pub(super) guides: Edges,
    /// Rect que se dibuja ahora.
    pub(super) current: Rect,
    /// Último rect enviado al núcleo y cuándo.
    pub(super) sent: Rect,
    pub(super) sent_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) program_name: String,
    /// Escena en programa: la que se edita.
    pub(super) scene: Id,
    pub(super) items: Vec<Item>,
    pub(super) canvas: (u32, u32),
    pub(super) live: bool,
    pub(super) engine_up: bool,
    pub(super) selected: Option<Id>,
    pub(super) drag: Option<Drag>,
}

impl State {
    /// Rect con que se dibuja un elemento: el del gesto si es el que se edita.
    pub(super) fn rect(&self, it: &Item) -> Rect {
        match &self.drag {
            Some(d) if d.source == it.source => d.current,
            _ => it.rect,
        }
    }

    /// Rect de la fuente seleccionada, si se ve en programa.
    pub(super) fn selected_rect(&self) -> Option<Rect> {
        let id = self.selected.as_ref()?;
        let it = self.items.iter().find(|i| &i.source == id)?;
        Some(self.rect(it))
    }

    /// Tirador de la fuente seleccionada bajo el punto (en píxeles de un widget de `w`×`h`).
    pub(super) fn handle_at(&self, w: f64, h: f64, x: f64, y: f64) -> Option<Corner> {
        let r = self.selected_rect()?;
        handles(r, w, h)
            .into_iter()
            .map(|(c, (hx, hy))| (c, (hx - x).hypot(hy - y)))
            .filter(|(_, d)| *d <= GRAB)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c)
    }

    /// Bordes del lienzo y de las demás fuentes visibles de la escena, para el ajuste.
    pub(super) fn snap_edges(&self, except: &str) -> Edges {
        let mut e = Edges {
            xs: vec![0.0, 1.0],
            ys: vec![0.0, 1.0],
        };
        for it in self.items.iter().filter(|i| i.source != except) {
            let r = self.rect(it);
            e.xs.extend([r.x, r.x + r.w]);
            e.ys.extend([r.y, r.y + r.h]);
        }
        e
    }

    /// Fuente de más arriba bajo el punto.
    pub(super) fn item_at(&self, w: f64, h: f64, x: f64, y: f64) -> Option<Id> {
        let (px, py) = (x / w, y / h);
        self.items
            .iter()
            .rev()
            .find(|it| {
                let r = self.rect(it);
                (r.x..=r.x + r.w).contains(&px) && (r.y..=r.y + r.h).contains(&py)
            })
            .map(|it| it.source.clone())
    }
}

pub(super) fn items_for(s: &Snapshot) -> Vec<Item> {
    let Some(scene) = s.program_scene() else {
        return Vec::new();
    };
    scene
        .items
        .iter()
        .filter(|i| i.visible)
        .filter_map(|i| {
            let src = s.source(&i.source)?;
            let style = match src.kind {
                SourceKind::Screen | SourceKind::Window => Style::Screen,
                SourceKind::Browser { .. } => Style::Browser,
                SourceKind::MediaFile { .. } => Style::Video,
                SourceKind::Image { .. } => Style::Image,
                SourceKind::Microphone | SourceKind::AppAudio(_) => return None,
            };
            Some(Item {
                source: i.source.clone(),
                style,
                name: src.name.clone(),
                rect: i.rect?,
            })
        })
        .collect()
}
