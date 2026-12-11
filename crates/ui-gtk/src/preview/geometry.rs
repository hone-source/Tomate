//! Geometría de la edición en la vista previa, sin GTK: esquinas y tiradores, escalado con la
//! proporción fija, desplazamiento con lo que queda dentro del lienzo y ajuste a los bordes. Los
//! rects son relativos al lienzo, como los del núcleo.

use tomate_core::client::Rect;

/// Lado de un tirador, en píxeles del widget.
pub(super) const HANDLE: f64 = 8.0;
/// Al reducir una fuente, su lado menor no baja de esto, en píxeles del lienzo.
const MIN_SIDE: f64 = 16.0;
/// El núcleo no acepta un rect de más de 10 veces el lienzo.
const MAX_SIDE: f64 = 10.0;
/// Al mover una fuente, al menos esto de ella (o su lado entero, si es menor) queda dentro del
/// lienzo, en píxeles del lienzo: así se puede volver a agarrar.
const KEEP: f64 = 32.0;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    fn left(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::BottomLeft)
    }

    fn top(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::TopRight)
    }

    fn opposite(self) -> Corner {
        match self {
            Corner::TopLeft => Corner::BottomRight,
            Corner::TopRight => Corner::BottomLeft,
            Corner::BottomLeft => Corner::TopRight,
            Corner::BottomRight => Corner::TopLeft,
        }
    }

    /// Punto de esta esquina de `r`, en las unidades de `r`.
    fn of(self, r: Rect) -> (f64, f64) {
        (
            if self.left() { r.x } else { r.x + r.w },
            if self.top() { r.y } else { r.y + r.h },
        )
    }

    pub(super) fn cursor(self) -> &'static str {
        if self.left() == self.top() {
            "nwse-resize"
        } else {
            "nesw-resize"
        }
    }
}

/// Bordes relativos al lienzo: verticales (`xs`) y horizontales (`ys`).
#[derive(Default)]
pub(super) struct Edges {
    pub(super) xs: Vec<f64>,
    pub(super) ys: Vec<f64>,
}

/// Ajuste de un gesto: los bordes a los que se pega y a qué distancia, relativa al lienzo en cada
/// eje.
#[derive(Clone, Copy)]
pub(super) struct Snap<'a> {
    pub(super) edges: &'a Edges,
    pub(super) tol: (f64, f64),
}

/// `start` escalado con su proporción desde `corner`, con la esquina opuesta fija. Puede salirse
/// del lienzo. La esquina se desplaza 1:1 con el puntero (`dx`, `dy`, relativos al lienzo, desde
/// el inicio del gesto), proyectado sobre la diagonal que va de la esquina fija a la arrastrada:
/// así no salta al empezar aunque el tirador estuviera pegado al borde, lejos de la esquina real.
/// Se calcula en píxeles del lienzo, para que la proyección no dependa de su proporción.
///
/// Con `snap`, si uno de los dos bordes que mueve la esquina pasa cerca de un borde, la escala se
/// ajusta para dejarlo encima; con la proporción fija no siempre caben los dos, así que gana el más
/// cercano en pantalla. Devuelve también las guías de los bordes a los que quedó pegado.
pub(super) fn scaled(
    start: Rect,
    corner: Corner,
    canvas: (u32, u32),
    dx: f64,
    dy: f64,
    snap: Option<Snap>,
) -> (Rect, Edges) {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let (w0, h0) = (start.w * cw, start.h * ch);
    let (ax, ay) = corner.opposite().of(start);
    let (ax, ay) = (ax * cw, ay * ch);
    let (cx, cy) = corner.of(start);
    let (px, py) = ((cx + dx) * cw, (cy + dy) * ch);
    let vx = if corner.left() { -w0 } else { w0 };
    let vy = if corner.top() { -h0 } else { h0 };
    let norm = vx * vx + vy * vy;
    if norm.is_nan() || norm <= 0.0 {
        return (start, Edges::default());
    }
    let mut s = ((px - ax) * vx + (py - ay) * vy) / norm;
    if let Some(sn) = snap {
        // Bordes que mueve la esquina en función de la escala, relativos al lienzo: ancla + v·s.
        let (anx, any) = corner.opposite().of(start);
        let (vnx, vny) = (vx / cw, vy / ch);
        let candidates = |anchor: f64, v: f64, targets: &[f64], tol: f64| {
            let edge = anchor + v * s;
            targets
                .iter()
                .filter(|t| (*t - edge).abs() <= tol)
                // Distancia en unidades de `SNAP`, comparable entre los dos ejes.
                .map(move |t| ((t - anchor) / v, (t - edge).abs() / tol))
                .filter(|(s, _)| *s > 0.0)
                .collect::<Vec<_>>()
        };
        let mut all = candidates(anx, vnx, &sn.edges.xs, sn.tol.0);
        all.extend(candidates(any, vny, &sn.edges.ys, sn.tol.1));
        if let Some((best, _)) = all.into_iter().min_by(|a, b| a.1.total_cmp(&b.1)) {
            s = best;
        }
    }
    // No baja del tamaño mínimo (una fuente que ya era más pequeña no se agranda sola) ni se da
    // la vuelta al cruzar la esquina fija, y no pasa del máximo que acepta el núcleo.
    let min = (MIN_SIDE / w0.min(h0)).min(1.0);
    let max = (MAX_SIDE / start.w.max(start.h)).max(1.0);
    let s = s.clamp(min, max);
    let (w, h) = (w0 * s, h0 * s);
    let x = if corner.left() { ax - w } else { ax };
    let y = if corner.top() { ay - h } else { ay };
    let rect = Rect {
        x: x / cw,
        y: y / ch,
        w: w / cw,
        h: h / ch,
    };
    let guides = match snap {
        Some(sn) => {
            let (ex, ey) = corner.of(rect);
            sn.edges.touching(&[ex], &[ey])
        }
        None => Edges::default(),
    };
    (rect, guides)
}

/// `start` desplazado (`dx`, `dy`, relativos al lienzo) sin cambiar su tamaño. Con `snap`, en
/// cada eje, si uno de sus dos bordes pasa cerca de un borde, se desplaza lo justo para dejarlo
/// encima. Después, al menos `KEEP` píxeles del lienzo de la fuente quedan dentro del lienzo en
/// cada eje; si ya empezó más fuera, puede volver, pero no alejarse más. Devuelve también las guías
/// de los bordes a los que quedó pegada.
pub(super) fn moved(
    start: Rect,
    canvas: (u32, u32),
    dx: f64,
    dy: f64,
    snap: Option<Snap>,
) -> (Rect, Edges) {
    let (mut x, mut y) = (start.x + dx, start.y + dy);
    if let Some(sn) = snap {
        x += nearest(&[x, x + start.w], &sn.edges.xs, sn.tol.0).unwrap_or(0.0);
        y += nearest(&[y, y + start.h], &sn.edges.ys, sn.tol.1).unwrap_or(0.0);
    }
    let kx = (KEEP / f64::from(canvas.0)).min(start.w);
    let ky = (KEEP / f64::from(canvas.1)).min(start.h);
    let x = x.clamp((kx - start.w).min(start.x), (1.0 - kx).max(start.x));
    let y = y.clamp((ky - start.h).min(start.y), (1.0 - ky).max(start.y));
    let rect = Rect { x, y, ..start };
    let guides = match snap {
        Some(sn) => sn.edges.touching(&[x, x + start.w], &[y, y + start.h]),
        None => Edges::default(),
    };
    (rect, guides)
}

/// De los desplazamientos que llevarían alguno de `points` a alguno de `targets`, el más pequeño
/// que no pase de `tol`.
fn nearest(points: &[f64], targets: &[f64], tol: f64) -> Option<f64> {
    points
        .iter()
        .flat_map(|p| targets.iter().map(move |t| t - p))
        .filter(|d| d.abs() <= tol)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

impl Edges {
    /// Los bordes sobre los que está alguno de los puntos dados (verticales con `xs`, horizontales
    /// con `ys`), sin contar el error de redondeo del ajuste.
    fn touching(&self, xs: &[f64], ys: &[f64]) -> Edges {
        let on = |targets: &[f64], points: &[f64]| {
            let mut v: Vec<f64> = targets
                .iter()
                .copied()
                .filter(|t| points.iter().any(|p| (t - p).abs() < 1e-9))
                .collect();
            v.sort_by(f64::total_cmp);
            v.dedup();
            v
        };
        Edges {
            xs: on(&self.xs, xs),
            ys: on(&self.ys, ys),
        }
    }
}

/// Donde se dibuja y se agarra el tirador de cada esquina de `r` (relativo al lienzo) en un widget
/// de `w`×`h`: sobre la esquina o, si queda fuera de la vista previa, pegado a su borde, entero a la
/// vista.
pub(super) fn handles(r: Rect, w: f64, h: f64) -> [(Corner, (f64, f64)); 4] {
    let pin = |v: f64, len: f64| v.clamp(HANDLE / 2.0, (len - HANDLE / 2.0).max(HANDLE / 2.0));
    Corner::ALL.map(|c| {
        let (x, y) = c.of(r);
        (c, (pin(x * w, w), pin(y * h, h)))
    })
}
