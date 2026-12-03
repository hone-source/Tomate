//! Piezas comunes de los paneles.

use gtk::prelude::*;

/// Panel con título, contenido desplazable y una barra inferior opcional.
pub fn dock(title: &str, body: &impl IsA<gtk::Widget>, footer: Option<&gtk::Box>) -> gtk::Box {
    let dock = gtk::Box::new(gtk::Orientation::Vertical, 0);
    dock.add_css_class("card");
    dock.add_css_class("dock");
    dock.set_overflow(gtk::Overflow::Hidden);
    let label = gtk::Label::builder().label(title).xalign(0.0).build();
    label.add_css_class("heading");
    label.add_css_class("dock-title");
    dock.append(&label);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(body)
        .build();
    dock.append(&scroll);
    if let Some(footer) = footer {
        dock.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        footer.add_css_class("dock-footer");
        dock.append(footer);
    }
    dock
}

pub fn footer() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, 2)
}

pub fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    b.add_css_class("flat");
    b
}

/// Etiqueta en forma de píldora; `class` elige el color (ver `style.css`).
pub fn pill(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class("pill");
    l.set_valign(gtk::Align::Center);
    l
}

/// Deja en `widget` solo la clase `class` de entre `all`.
pub fn set_class(widget: &impl IsA<gtk::Widget>, all: &[&str], class: &str) {
    for c in all {
        if *c != class {
            widget.remove_css_class(c);
        }
    }
    widget.add_css_class(class);
}

pub fn dim_caption(text: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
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
