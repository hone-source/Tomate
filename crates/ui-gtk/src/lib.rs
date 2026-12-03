//! Interfaz GTK4 + libadwaita. Sin lógica de medios: habla con el núcleo (`tomate_core::app`),
//! que corre en el mismo proceso, por órdenes e instantáneas con revisión (regla 4).

mod ctx;
mod destinations;
mod mixer;
mod preview;
mod properties;
mod scenes;
mod settings;
mod sources;
mod widgets;
mod window;

use adw::prelude::*;

pub const APP_ID: &str = "io.github.hone_source.Tomate";

pub fn run() -> gtk::glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_css());
    app.connect_activate(window::build);
    app.set_accels_for_action("win.settings", &["<Control>comma"]);
    app.run()
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
