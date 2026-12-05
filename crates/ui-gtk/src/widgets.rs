//! Piezas comunes de los diálogos y formatos de números.

use gtk::prelude::*;

/// Cuadrícula de formulario: etiquetas a la derecha en la primera columna, controles en la segunda.
pub fn form() -> gtk::Grid {
    let grid = gtk::Grid::builder()
        .row_spacing(4)
        .column_spacing(8)
        .build();
    grid.add_css_class("form");
    grid
}

/// Añade a `grid` la fila `row` con su etiqueta y su control.
pub fn field(grid: &gtk::Grid, row: i32, label: &str, widget: &impl IsA<gtk::Widget>) {
    let l = gtk::Label::builder().label(label).xalign(1.0).build();
    l.add_css_class("field-label");
    grid.attach(&l, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
}

/// Texto de ayuda atenuado que abarca el ancho total.
pub fn note(text: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .max_width_chars(70)
        .build();
    l.add_css_class("caption");
    l.add_css_class("dim-label");
    l
}

/// 3725 s → «01:02:05».
pub fn hms(secs: f64) -> String {
    let s = secs as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Decibelios con coma decimal; por debajo de −60 dB, «−∞ dB».
pub fn db(v: f64) -> String {
    if v <= -60.0 {
        "−∞ dB".into()
    } else {
        format!("{v:.1} dB").replace('.', ",").replace('-', "−")
    }
}
