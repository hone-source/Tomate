//! Dibujo de la vista previa con cairo: el esquema de la escena (debajo de la imagen del motor) y
//! lo que va encima (etiquetas, selección, tiradores y guías del ajuste).

use gtk::cairo;

use super::geometry::{HANDLE, handles};
use super::state::{State, Style};

/// `--accent` del tema (`style.css`).
const ACCENT: (f64, f64, f64) = (0.231, 0.510, 0.769);

/// Esquema de la escena, debajo de la imagen del motor.
pub(super) fn draw_schema(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: &State,
) -> Result<(), cairo::Error> {
    cr.set_source_rgb(0.06, 0.06, 0.07);
    cr.paint()?;
    draw_items(cr, w, h, st)?;
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(11.0);
    let note = format!(
        "Esquema de la escena (sin imagen del motor) · lienzo {}×{}",
        st.canvas.0, st.canvas.1
    );
    let ext = cr.text_extents(&note)?;
    tag(cr, w - ext.width() - 22.0, h - 30.0, &note, (0.0, 0.0, 0.0))?;
    Ok(())
}

/// Etiquetas encima de la imagen o del esquema.
pub(super) fn draw_hud(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: &State,
) -> Result<(), cairo::Error> {
    draw_guides(cr, w, h, st)?;
    draw_selection(cr, w, h, st)?;
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(13.0);
    let mut x = 10.0;
    if st.live {
        x = tag(cr, x, 10.0, "● EN VIVO", (0.75, 0.11, 0.16))? + 6.0;
    }
    tag(
        cr,
        x,
        10.0,
        &format!("PROGRAMA · {}", st.program_name),
        (0.0, 0.0, 0.0),
    )?;

    if !st.engine_up {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.6);
        cr.paint()?;
        cr.set_font_size(18.0);
        let text = "Motor sin arrancar o reiniciándose…";
        let ext = cr.text_extents(text)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.move_to((w - ext.width()) / 2.0, h / 2.0);
        cr.show_text(text)?;
    }
    Ok(())
}

/// Guías de los bordes a los que está pegada la fuente durante el gesto, a lo largo de toda la
/// vista previa.
fn draw_guides(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    let Some(d) = &st.drag else {
        return Ok(());
    };
    if d.guides.xs.is_empty() && d.guides.ys.is_empty() {
        return Ok(());
    }
    let (ar, ag, ab) = ACCENT;
    cr.set_source_rgba(ar, ag, ab, 0.6);
    cr.set_line_width(1.0);
    // En el centro de un píxel, y dentro de la vista previa aunque sea un borde del lienzo.
    let line = |v: f64, len: f64| (v * len).round().clamp(0.0, len - 1.0) + 0.5;
    for x in &d.guides.xs {
        let x = line(*x, w);
        cr.move_to(x, 0.0);
        cr.line_to(x, h);
    }
    for y in &d.guides.ys {
        let y = line(*y, h);
        cr.move_to(0.0, y);
        cr.line_to(w, y);
    }
    cr.stroke()
}

/// Borde y tiradores de la fuente seleccionada, encima de la imagen del motor.
fn draw_selection(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    let Some(r) = st.selected_rect() else {
        return Ok(());
    };
    let (ar, ag, ab) = ACCENT;
    cr.set_source_rgb(ar, ag, ab);
    cr.set_line_width(2.0);
    // El borde se recorta a la vista previa, para que se vea aunque la fuente se salga.
    let (x0, y0) = ((r.x * w).max(1.0), (r.y * h).max(1.0));
    let (x1, y1) = (
        ((r.x + r.w) * w).min(w - 1.0),
        ((r.y + r.h) * h).min(h - 1.0),
    );
    if x1 > x0 && y1 > y0 {
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        cr.stroke()?;
    }
    cr.set_line_width(1.0);
    for (_, (hx, hy)) in handles(r, w, h) {
        cr.rectangle(hx - HANDLE / 2.0, hy - HANDLE / 2.0, HANDLE, HANDLE);
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill_preserve()?;
        cr.set_source_rgb(ar, ag, ab);
        cr.stroke()?;
    }
    Ok(())
}

fn draw_items(cr: &cairo::Context, w: f64, h: f64, st: &State) -> Result<(), cairo::Error> {
    for it in &st.items {
        let rect = st.rect(it);
        let (x, y, iw, ih) = (rect.x * w, rect.y * h, rect.w * w, rect.h * h);
        cr.save()?;
        cr.rectangle(x, y, iw, ih);
        cr.clip();
        match it.style {
            Style::Screen => {
                cr.set_source_rgb(0.16, 0.22, 0.32);
                cr.paint()?;
                // Barra superior y dos ventanas, para que parezca un escritorio.
                cr.set_source_rgb(0.10, 0.14, 0.21);
                cr.rectangle(x, y, iw, ih * 0.04);
                cr.fill()?;
                cr.set_source_rgb(0.24, 0.31, 0.44);
                cr.rectangle(x + iw * 0.06, y + ih * 0.12, iw * 0.55, ih * 0.62);
                cr.fill()?;
                cr.set_source_rgb(0.30, 0.38, 0.52);
                cr.rectangle(x + iw * 0.45, y + ih * 0.30, iw * 0.42, ih * 0.50);
                cr.fill()?;
            }
            Style::Browser => {
                cr.set_source_rgba(0.75, 0.38, 0.80, 0.15);
                cr.paint()?;
                cr.set_source_rgb(0.75, 0.38, 0.80);
                cr.set_line_width(2.0);
                cr.set_dash(&[6.0, 4.0], 0.0);
                cr.rectangle(x + 1.0, y + 1.0, iw - 2.0, ih - 2.0);
                cr.stroke()?;
                cr.set_dash(&[], 0.0);
            }
            Style::Video => {
                cr.set_source_rgb(0.12, 0.12, 0.14);
                cr.paint()?;
                // Triángulo de reproducción en el centro.
                let side = iw.min(ih) * 0.18;
                let (cx, cy) = (x + iw / 2.0, y + ih / 2.0);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.move_to(cx - side * 0.4, cy - side / 2.0);
                cr.line_to(cx + side * 0.6, cy);
                cr.line_to(cx - side * 0.4, cy + side / 2.0);
                cr.close_path();
                cr.fill()?;
            }
            Style::Image => {
                cr.set_source_rgb(0.18, 0.24, 0.20);
                cr.paint()?;
                // Un sol y una montaña, como el icono de una imagen.
                let side = iw.min(ih);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.arc(
                    x + iw * 0.3,
                    y + ih * 0.3,
                    side * 0.08,
                    0.0,
                    std::f64::consts::TAU,
                );
                cr.fill()?;
                cr.move_to(x + iw * 0.15, y + ih * 0.8);
                cr.line_to(x + iw * 0.5, y + ih * 0.4);
                cr.line_to(x + iw * 0.85, y + ih * 0.8);
                cr.close_path();
                cr.fill()?;
            }
        }
        cr.restore()?;
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
        cr.set_line_width(1.0);
        cr.rectangle(x + 0.5, y + 0.5, iw - 1.0, ih - 1.0);
        cr.stroke()?;
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size(11.0);
        tag(cr, x + 6.0, y + ih - 26.0, &it.name, (0.0, 0.0, 0.0))?;
    }
    Ok(())
}

/// Texto blanco sobre una caja del color dado. Devuelve el borde derecho de la caja.
fn tag(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    text: &str,
    (r, g, b): (f64, f64, f64),
) -> Result<f64, cairo::Error> {
    let ext = cr.text_extents(text)?;
    let (pad, bh) = (6.0, cr.font_extents()?.height() + 4.0);
    cr.set_source_rgba(r, g, b, 0.7);
    cr.rectangle(x, y, ext.x_advance() + 2.0 * pad, bh);
    cr.fill()?;
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.move_to(x + pad, y + bh - cr.font_extents()?.descent() - 2.0);
    cr.show_text(text)?;
    Ok(x + ext.x_advance() + 2.0 * pad)
}
