//! Tomate: la app (núcleo y UI en el mismo proceso).

fn main() -> gtk::glib::ExitCode {
    tomate_ui_gtk::run()
}
