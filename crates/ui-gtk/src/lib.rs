//! Interfaz GTK4 con Relm4 y un tema propio, oscuro y compacto. Sin lógica de medios: habla con el
//! núcleo ([`tomate_core::CoreHandle`]), que corre en el mismo proceso, por órdenes e instantáneas
//! con revisión.

mod core_link;
mod labels;
mod meter;
mod panels;
mod preview;
mod settings;
mod toasts;
mod widgets;
mod window;

use gtk::prelude::*;

pub const APP_ID: &str = "io.github.hone_source.Tomate";

pub fn run() {
    let app = relm4::RelmApp::new(APP_ID);
    // Siempre oscuro: es una herramienta de producción, y la vista previa se juzga mejor así.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_interface_color_scheme(gtk::InterfaceColorScheme::Dark);
    }
    relm4::set_global_css_with_priority(
        include_str!("style.css"),
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    relm4::main_application().set_accels_for_action("win.settings", &["<Control>comma"]);
    app.run::<window::App>(());
}
