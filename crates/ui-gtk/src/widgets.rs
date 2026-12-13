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

/// Diálogo de archivos del sistema (en Flatpak, el portal) para elegir un vídeo. `chosen` recibe
/// la ruta; si se cancela, no se llama.
pub fn choose_video(parent: &gtk::Window, chosen: impl FnOnce(String) + 'static) {
    choose_file(
        parent,
        "Elegir un archivo de vídeo",
        "Vídeos",
        "video/*",
        chosen,
    );
}

/// Como [`choose_video`], para una imagen fija o un GIF.
pub fn choose_image(parent: &gtk::Window, chosen: impl FnOnce(String) + 'static) {
    choose_file(parent, "Elegir una imagen", "Imágenes", "image/*", chosen);
}

fn choose_file(
    parent: &gtk::Window,
    title: &str,
    kind: &str,
    mime: &str,
    chosen: impl FnOnce(String) + 'static,
) {
    let matching = gtk::FileFilter::new();
    matching.set_name(Some(kind));
    matching.add_mime_type(mime);
    let all = gtk::FileFilter::new();
    all.set_name(Some("Todos los archivos"));
    all.add_pattern("*");
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&matching);
    filters.append(&all);
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .filters(&filters)
        .default_filter(&matching)
        .build();
    dialog.open(Some(parent), gtk::gio::Cancellable::NONE, move |res| {
        if let Some(path) = res.ok().and_then(|f| f.path()) {
            chosen(path.to_string_lossy().into_owned());
        }
    });
}

/// Abre una página web en el navegador del sistema (en Flatpak, por el portal OpenURI), con la
/// ventana de `widget` como padre. Solo admite http y https.
pub fn open_uri(widget: &impl IsA<gtk::Widget>, uri: &str) {
    if !(uri.starts_with("https://") || uri.starts_with("http://")) {
        return;
    }
    let parent = widget.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(uri).launch(parent.as_ref(), gtk::gio::Cancellable::NONE, |r| {
        if let Err(e) = r {
            eprintln!("[tomate] abrir una página en el navegador: {e}");
        }
    });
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
