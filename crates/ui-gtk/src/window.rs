//! Ventana principal: cabecera, vista previa, paneles y barra de estado.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use tomate_core::client::{Command, ProcessState, Snapshot};

use crate::ctx::Ctx;
use crate::panels::{destinations, mixer, scenes, sources};
use crate::widgets::hms;
use crate::{labels, preview, settings};

pub fn build(app: &adw::Application) {
    // Una segunda activación (por ejemplo, volver a lanzar la app) no crea otro núcleo.
    if let Some(w) = app.active_window() {
        w.present();
        return;
    }
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Tomate")
        .default_width(1360)
        .default_height(860)
        .build();
    let toasts = adw::ToastOverlay::new();
    let ctx = match Ctx::new(toasts.clone()) {
        Ok(ctx) => ctx,
        Err(e) => {
            startup_error(&window, &e);
            return;
        }
    };
    app.connect_shutdown({
        let ctx = ctx.clone();
        move |_| ctx.shutdown()
    });

    let docks = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_start(12)
        .margin_end(12)
        .margin_top(6)
        .margin_bottom(12)
        .build();
    docks.append(&scenes::build(&ctx));
    docks.append(&sources::build(&ctx));
    docks.append(&mixer::build(&ctx));
    docks.append(&destinations::build(&ctx));
    // Los paneles conservan su altura; la vista previa se queda con el resto.
    docks.set_size_request(-1, 320);

    let paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Vertical)
        .start_child(&preview::build(&ctx))
        .end_child(&docks)
        .shrink_start_child(false)
        .shrink_end_child(false)
        .resize_end_child(false)
        .build();

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header_bar(&ctx));
    view.set_content(Some(&paned));
    view.add_bottom_bar(&status_bar(&ctx));
    toasts.set_child(Some(&view));
    window.set_content(Some(&toasts));

    add_actions(&window, &ctx);
    // xdg-foreign solo exporta una superficie ya mapeada.
    window.connect_map({
        let ctx = ctx.clone();
        move |w| export_handle(&ctx, w)
    });
    window.present();
}

/// La configuración existe pero no se puede leer: no se arranca para no sobrescribirla.
fn startup_error(window: &adw::ApplicationWindow, error: &str) {
    let page = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title("No se pudo abrir la configuración")
        .description(format!(
            "{error}\n\nCorrige o mueve el archivo y vuelve a abrir Tomate."
        ))
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    window.set_content(Some(&view));
    window.present();
}

/// Exporta la ventana (xdg-foreign) para que los diálogos del portal cuelguen de ella. El handle
/// sigue exportado mientras viva la ventana. Fuera de Wayland, los diálogos salen sin padre.
fn export_handle(ctx: &Rc<Ctx>, window: &adw::ApplicationWindow) {
    let Some(toplevel) = window
        .surface()
        .and_then(|s| s.downcast::<gdk_wayland::WaylandToplevel>().ok())
    else {
        return;
    };
    let ctx = ctx.clone();
    toplevel.export_handle(move |_, handle| match handle {
        Ok(h) => {
            ctx.send(Command::SetParentWindow(Some(format!("wayland:{h}"))));
        }
        Err(e) => eprintln!("[tomate] exportar la ventana para el portal: {e}"),
    });
}

fn header_bar(ctx: &Rc<Ctx>) -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    let title = adw::WindowTitle::new("Tomate", "");
    header.set_title_widget(Some(&title));

    let menu = gio::Menu::new();
    menu.append(Some("Ajustes"), Some("win.settings"));
    menu.append(Some("Acerca de Tomate"), Some("win.about"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .tooltip_text("Menú principal")
        .primary(true)
        .build();
    header.pack_end(&menu_button);

    let go_live = gtk::Button::new();
    header.pack_end(&go_live);
    let indicator = gtk::Label::new(None);
    indicator.add_css_class("live-indicator");
    indicator.add_css_class("numeric");
    header.pack_end(&indicator);

    go_live.connect_clicked({
        let ctx = ctx.clone();
        move |button| {
            if ctx.snapshot().is_live() {
                confirm_stop(&ctx, button);
            } else {
                ctx.send(Command::StartAll);
            }
        }
    });

    // El tiempo en vivo lo cuenta la UI a partir de `live_since`.
    let update_indicator = {
        let indicator = indicator.clone();
        move |s: &Snapshot| {
            indicator.set_visible(s.live_since.is_some());
            if let Some(since) = s.live_since {
                indicator.set_label(&format!(
                    "● EN VIVO  {}",
                    hms(since.elapsed().as_secs_f64())
                ));
            }
        }
    };
    glib::timeout_add_local(Duration::from_millis(500), {
        let (ctx, f) = (Rc::downgrade(ctx), update_indicator.clone());
        move || match ctx.upgrade() {
            Some(ctx) => {
                f(&ctx.snapshot());
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        }
    });

    ctx.listen(move |s| {
        title.set_subtitle(&format!(
            "{}×{} a {} fps",
            s.canvas.width, s.canvas.height, s.canvas.fps
        ));
        if s.is_live() {
            go_live.set_label("Detener transmisión");
            go_live.remove_css_class("suggested-action");
            go_live.add_css_class("destructive-action");
        } else {
            go_live.set_label("Iniciar transmisión");
            go_live.remove_css_class("destructive-action");
            go_live.add_css_class("suggested-action");
        }
        update_indicator(s);
        true
    });
    header
}

fn confirm_stop(ctx: &Rc<Ctx>, parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::AlertDialog::new(
        Some("¿Detener la transmisión?"),
        Some("Se cortará la emisión en todos los destinos."),
    );
    dialog.add_response("cancel", "Cancelar");
    dialog.add_response("stop", "Detener");
    dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let ctx = ctx.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "stop" {
            ctx.send(Command::StopAll);
        }
    });
    dialog.present(Some(parent));
}

fn status_bar(ctx: &Rc<Ctx>) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    bar.add_css_class("statusbar");
    let label = || {
        let l = gtk::Label::new(None);
        l.add_css_class("dim-label");
        l.add_css_class("numeric");
        bar.append(&l);
        l
    };
    let engine = label();
    let browser = label();
    let path = label();
    let alpha = label();
    alpha.remove_css_class("dim-label");
    alpha.add_css_class("warning");
    alpha.set_label("Las fuentes web se verán opacas (falta el vacompositor parcheado)");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    bar.append(&spacer);
    let note = label();

    ctx.listen(move |s| {
        set_process(&engine, "Motor", &s.engine);
        set_process(&browser, "Navegador", &s.browser_host);
        path.set_label(&format!("Vídeo: {}", labels::video_path(s)));
        let web = s
            .sources
            .iter()
            .any(|src| matches!(src.kind, tomate_core::client::SourceKind::Browser { .. }));
        alpha.set_visible(web && s.capabilities.as_ref().is_some_and(|c| !c.web_alpha));
        note.set_label(&format!("rev {}", s.rev));
        true
    });
    bar
}

fn set_process(label: &gtk::Label, name: &str, state: &ProcessState) {
    let (text, tooltip) = match state {
        ProcessState::Stopped => (format!("{name}: sin uso"), None),
        ProcessState::Starting => (format!("{name}: arrancando…"), None),
        ProcessState::Running => (format!("{name}: en marcha"), None),
        ProcessState::Restarting { reason } => {
            (format!("{name}: reiniciando…"), Some(reason.as_str()))
        }
    };
    label.set_label(&text);
    label.set_tooltip_text(tooltip);
}

fn add_actions(window: &adw::ApplicationWindow, ctx: &Rc<Ctx>) {
    let add = |name: &str, f: Box<dyn Fn()>| {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| f());
        window.add_action(&action);
    };
    let (c, w) = (ctx.clone(), window.clone());
    add(
        "settings",
        Box::new(move || settings::present(&c, &w, None)),
    );
    let w = window.clone();
    add(
        "about",
        Box::new(move || {
            let about = adw::AboutDialog::builder()
                .application_name("Tomate")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("Transmisión en vivo para Linux/Wayland.")
                .license_type(gtk::License::Gpl30)
                .build();
            about.present(Some(&w));
        }),
    );
}
