//! Ventana principal: cabecera, vista previa, paneles, chat de Twitch a la derecha, barra de estado
//! y avisos. Es el componente raíz: arranca el núcleo, recibe sus eventos y abre los ajustes y el
//! diálogo «Acerca de».

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use relm4::prelude::*;
use tomate_core::client::{Command, CoreEvent, Id, ProcessState, Snapshot, SourceKind};
use tomate_core::{PreviewImage, PreviewSink};

use crate::core_link::CoreLink;
use crate::labels;
use crate::panels::chat::{Chat, ChatMsg, ChatOut};
use crate::panels::mixer::{Mixer, MixerMsg};
use crate::panels::scenes::Scenes;
use crate::panels::sources::{Sources, SourcesMsg, SourcesOut};
use crate::preview::{Preview, PreviewInit, PreviewMsg, PreviewOut};
use crate::settings::{Settings, SettingsInit, SettingsMsg, SettingsOut, SettingsPage};
use crate::toasts::Toasts;
use crate::widgets::hms;

#[derive(Debug)]
pub enum AppMsg {
    Core(CoreEvent),
    Snapshot(Arc<Snapshot>),
    /// Cada medio segundo, para el contador del tiempo en vivo.
    Tick,
    GoLive,
    StopConfirmed,
    OpenSettings(Option<SettingsPage>),
    SettingsClosed,
    About,
    /// Fuente seleccionada en la vista previa, para la lista de fuentes.
    PreviewSelected(Option<Id>),
    /// Fuente seleccionada en la lista, para la vista previa.
    ListSelected(Option<Id>),
    /// Hay (o ya no hay) chat que mostrar: solo con la sesión de Twitch iniciada.
    ChatAvailable(bool),
    /// El chat tiene (o ya no tiene) sesión de Twitch; Ajustes la muestra.
    ChatSignedIn(bool),
    /// Ajustes pide cerrar la sesión de Twitch, que cierra el chat.
    SignOut,
}

/// Paneles y vista previa; solo existen si el núcleo arrancó.
struct Parts {
    preview: Controller<Preview>,
    _scenes: Controller<Scenes>,
    sources: Controller<Sources>,
    mixer: Controller<Mixer>,
    chat: Controller<Chat>,
}

pub struct App {
    link: Option<Rc<CoreLink>>,
    snapshot: Option<Arc<Snapshot>>,
    _toasts: Controller<Toasts>,
    parts: Option<Parts>,
    settings: Option<Controller<Settings>>,
    /// Botón de la cabecera que muestra u oculta el chat.
    chat_toggle: Option<gtk::ToggleButton>,
    /// El chat tiene sesión de Twitch (lo avisa el panel), para Ajustes.
    chat_signed_in: bool,
}

#[derive(Debug)]
pub struct AppWidgets {
    subtitle: gtk::Label,
    go_live: gtk::Button,
    indicator: gtk::Label,
    engine: gtk::Label,
    browser: gtk::Label,
    path: gtk::Label,
    alpha: gtk::Label,
    rev: gtk::Label,
}

impl Component for App {
    type CommandOutput = ();
    type Input = AppMsg;
    type Output = ();
    type Init = ();
    type Root = gtk::ApplicationWindow;
    type Widgets = AppWidgets;

    fn init_root() -> Self::Root {
        gtk::ApplicationWindow::builder()
            .title("Jito")
            .default_width(1360)
            .default_height(860)
            .build()
    }

    fn init(_: (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let toasts = Toasts::builder().launch(()).detach();
        let (header, mut widgets) = header_bar();
        root.set_titlebar(Some(&header));

        // Eventos del núcleo (desde su hilo) al bucle de GTK.
        let (events, events_rx) = relm4::channel::<CoreEvent>();
        relm4::spawn_local(events_rx.forward(sender.input_sender().clone(), AppMsg::Core));
        // Los frames de la vista previa llegan desde el hilo lector a una plaza única: si GTK va
        // lento se sustituyen en vez de acumularse, y solo se avisa cuando la plaza estaba vacía.
        let slot: Arc<Mutex<Option<PreviewImage>>> = Arc::default();
        let (wake, wake_rx) = relm4::channel::<()>();
        let sink: PreviewSink = Arc::new({
            let slot = slot.clone();
            move |img| {
                let was_empty = slot.lock().unwrap().replace(img).is_none();
                if was_empty {
                    let _ = wake.send(());
                }
            }
        });

        let link = match CoreLink::start(events, sink, toasts.sender().clone()) {
            Ok(link) => link,
            Err(e) => {
                startup_error(&root, &e);
                let model = App {
                    link: None,
                    snapshot: None,
                    _toasts: toasts,
                    parts: None,
                    settings: None,
                    chat_toggle: None,
                    chat_signed_in: false,
                };
                return ComponentParts { model, widgets };
            }
        };
        relm4::main_application().connect_shutdown({
            let link = link.clone();
            move |_| link.shutdown()
        });

        let parts = Parts {
            preview: Preview::builder()
                .launch(PreviewInit {
                    link: link.clone(),
                    slot,
                    wake: wake_rx,
                })
                .forward(sender.input_sender(), |out| match out {
                    PreviewOut::Selected(id) => AppMsg::PreviewSelected(id),
                }),
            _scenes: Scenes::builder().launch(link.clone()).detach(),
            sources: Sources::builder().launch(link.clone()).forward(
                sender.input_sender(),
                |out| match out {
                    SourcesOut::Selected(id) => AppMsg::ListSelected(id),
                },
            ),
            mixer: Mixer::builder().launch(link.clone()).detach(),
            chat: Chat::builder()
                .launch(link.clone())
                .forward(sender.input_sender(), |out| match out {
                    ChatOut::Available(on) => AppMsg::ChatAvailable(on),
                    ChatOut::SignedIn(on) => AppMsg::ChatSignedIn(on),
                }),
        };

        // Columna izquierda a toda la altura: escenas arriba y fuentes debajo, a partes iguales.
        let left = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .homogeneous(true)
            .margin_start(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        left.append(parts._scenes.widget());
        left.append(parts.sources.widget());

        let docks = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .margin_start(4)
            .margin_end(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        docks.append(parts.mixer.widget());
        // El mezclador conserva su altura; la vista previa se queda con el resto.
        docks.set_size_request(-1, 280);

        let right = gtk::Paned::builder()
            .orientation(gtk::Orientation::Vertical)
            .start_child(parts.preview.widget())
            .end_child(&docks)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .resize_end_child(false)
            .build();

        // Columna del chat a la derecha, a toda la altura. Conserva su ancho, como la izquierda.
        let chat = gtk::Box::builder()
            .margin_end(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        chat.append(parts.chat.widget());
        let center = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&right)
            .end_child(&chat)
            .resize_end_child(false)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .build();
        // El botón muestra u oculta el chat (sin guardarlo); oculto, el `Paned` da todo el sitio
        // a la vista previa. Sin sesión de Twitch no hay chat ni botón: los dos aparecen cuando el
        // panel avisa de que hay chat que mostrar.
        let chat_toggle = gtk::ToggleButton::builder()
            .label("Chat")
            .tooltip_text("Mostrar u ocultar el chat de Twitch")
            .visible(false)
            .build();
        chat_toggle
            .bind_property("active", &chat, "visible")
            .sync_create()
            .build();
        header.pack_end(&chat_toggle);

        // Las columnas conservan su ancho; la vista previa se queda con el que sobra.
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&left)
            .end_child(&center)
            .resize_start_child(false)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .vexpand(true)
            .build();

        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.append(&paned);
        column.append(&status_bar(&mut widgets));
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&column));
        overlay.add_overlay(toasts.widget());
        root.set_child(Some(&overlay));

        widgets.go_live.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(AppMsg::GoLive)
        });
        add_actions(&root, &sender);
        // xdg-foreign solo exporta una superficie ya mapeada.
        root.connect_map({
            let link = link.clone();
            move |w| export_handle(&link, w)
        });
        glib::timeout_add_local(Duration::from_millis(500), {
            let input = sender.input_sender().clone();
            move || {
                if input.send(AppMsg::Tick).is_ok() {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            }
        });
        link.subscribe(sender.input_sender(), AppMsg::Snapshot);

        let model = App {
            link: Some(link),
            snapshot: None,
            _toasts: toasts,
            parts: Some(parts),
            settings: None,
            chat_toggle: Some(chat_toggle),
            chat_signed_in: false,
        };
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: AppMsg, sender: ComponentSender<Self>, root: &Self::Root) {
        let Some(link) = self.link.clone() else {
            return;
        };
        match msg {
            AppMsg::Core(CoreEvent::Snapshot(s)) => link.adopt(s, false),
            AppMsg::Core(CoreEvent::Notice(text)) => link.toast(text),
            AppMsg::Core(CoreEvent::Levels(l)) => {
                if let Some(parts) = &self.parts {
                    parts.mixer.emit(MixerMsg::Levels(l));
                }
            }
            AppMsg::Snapshot(s) => self.snapshot = Some(s),
            // Al empezar la sesión (o al abrir la app con ella) se muestra el chat; al cerrarla
            // desaparecen el chat y su botón.
            AppMsg::ChatAvailable(on) => {
                if let Some(toggle) = &self.chat_toggle {
                    toggle.set_visible(on);
                    toggle.set_active(on);
                }
            }
            AppMsg::ChatSignedIn(on) => {
                self.chat_signed_in = on;
                if let Some(settings) = &self.settings {
                    settings.emit(SettingsMsg::SignedIn(on));
                }
            }
            AppMsg::SignOut => {
                if let Some(parts) = &self.parts {
                    parts.chat.emit(ChatMsg::SignOut);
                }
            }
            AppMsg::Tick => {}
            AppMsg::GoLive => {
                if link.snapshot().is_live() {
                    confirm_stop(root, &sender);
                } else {
                    link.send(Command::StartAll);
                }
            }
            AppMsg::StopConfirmed => {
                link.send(Command::StopAll);
            }
            AppMsg::OpenSettings(page) => match &self.settings {
                Some(settings) => settings.emit(SettingsMsg::Present(page)),
                None => {
                    let settings = Settings::builder()
                        .launch(SettingsInit {
                            link,
                            parent: root.clone().upcast(),
                            page,
                            signed_in: self.chat_signed_in,
                        })
                        .forward(sender.input_sender(), |out| match out {
                            SettingsOut::Closed => AppMsg::SettingsClosed,
                            SettingsOut::SignOut => AppMsg::SignOut,
                        });
                    self.settings = Some(settings);
                }
            },
            AppMsg::SettingsClosed => self.settings = None,
            // La selección es una sola en la UI: cada lado avisa al otro de lo que eligió el
            // usuario, y lo que llega de fuera no se devuelve.
            AppMsg::PreviewSelected(id) => {
                if let Some(parts) = &self.parts {
                    parts.sources.emit(SourcesMsg::Select(id));
                }
            }
            AppMsg::ListSelected(id) => {
                if let Some(parts) = &self.parts {
                    parts.preview.emit(PreviewMsg::Select(id));
                }
            }
            AppMsg::About => {
                gtk::AboutDialog::builder()
                    .transient_for(root)
                    .modal(true)
                    .program_name("Jito")
                    .version(env!("CARGO_PKG_VERSION"))
                    .comments("Transmisión en vivo para Linux/Wayland.")
                    .license_type(gtk::License::Gpl30)
                    .build()
                    .present();
            }
        }
    }

    fn update_view(&self, w: &mut AppWidgets, _: ComponentSender<Self>) {
        let Some(s) = &self.snapshot else {
            return;
        };
        w.subtitle.set_label(&format!(
            "{}×{} a {} fps",
            s.canvas.width, s.canvas.height, s.canvas.fps
        ));
        if s.is_live() {
            w.go_live.set_label("Detener transmisión");
            w.go_live.remove_css_class("suggested-action");
            w.go_live.add_css_class("destructive-action");
        } else {
            w.go_live.set_label("Iniciar transmisión");
            w.go_live.remove_css_class("destructive-action");
            w.go_live.add_css_class("suggested-action");
        }
        // El tiempo en vivo lo cuenta la UI a partir de `live_since`.
        w.indicator.set_visible(s.live_since.is_some());
        if let Some(since) = s.live_since {
            w.indicator.set_label(&format!(
                "● EN VIVO  {}",
                hms(since.elapsed().as_secs_f64())
            ));
        }
        set_process(&w.engine, "Motor", &s.engine);
        set_process(&w.browser, "Navegador", &s.browser_host);
        w.path
            .set_label(&format!("Vídeo: {}", labels::video_path(s)));
        let web = s
            .sources
            .iter()
            .any(|src| matches!(src.kind, SourceKind::Browser { .. }));
        w.alpha
            .set_visible(web && s.capabilities.as_ref().is_some_and(|c| !c.web_alpha));
        w.rev.set_label(&format!("rev {}", s.rev));
    }
}

/// Cabecera con el título, el subtítulo del lienzo, el indicador en vivo, el botón de transmisión
/// y el menú. Devuelve también los widgets que se actualizan (los de la barra de estado se crean
/// después, en `status_bar`).
fn header_bar() -> (gtk::HeaderBar, AppWidgets) {
    let header = gtk::HeaderBar::new();
    let titles = gtk::Box::new(gtk::Orientation::Vertical, 0);
    titles.set_valign(gtk::Align::Center);
    let title = gtk::Label::new(Some("Jito"));
    title.add_css_class("title");
    let subtitle = gtk::Label::new(None);
    subtitle.add_css_class("subtitle");
    titles.append(&title);
    titles.append(&subtitle);
    header.set_title_widget(Some(&titles));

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

    let go_live = gtk::Button::with_label("Iniciar transmisión");
    go_live.add_css_class("suggested-action");
    header.pack_end(&go_live);
    let indicator = gtk::Label::new(None);
    indicator.add_css_class("live-indicator");
    indicator.add_css_class("numeric");
    indicator.set_visible(false);
    header.pack_end(&indicator);

    let label = gtk::Label::new;
    let widgets = AppWidgets {
        subtitle,
        go_live,
        indicator,
        engine: label(None),
        browser: label(None),
        path: label(None),
        alpha: label(None),
        rev: label(None),
    };
    (header, widgets)
}

fn status_bar(w: &mut AppWidgets) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    bar.add_css_class("statusbar");
    for l in [&w.engine, &w.browser, &w.path] {
        l.add_css_class("dim-label");
        l.add_css_class("numeric");
        bar.append(l);
    }
    w.alpha.add_css_class("warning");
    w.alpha
        .set_label("Las fuentes web se verán opacas (falta el vacompositor parcheado)");
    w.alpha.set_visible(false);
    bar.append(&w.alpha);
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    bar.append(&spacer);
    w.rev.add_css_class("dim-label");
    w.rev.add_css_class("numeric");
    bar.append(&w.rev);
    bar
}

/// La configuración existe pero no se puede leer: no se arranca para no sobrescribirla.
fn startup_error(window: &gtk::ApplicationWindow, error: &str) {
    let page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .build();
    let icon = gtk::Image::from_icon_name("dialog-error-symbolic");
    icon.set_pixel_size(64);
    icon.add_css_class("dim-label");
    let title = gtk::Label::new(Some("No se pudo abrir la configuración"));
    title.add_css_class("title-2");
    let detail = gtk::Label::builder()
        .label(format!(
            "{error}\n\nCorrige o mueve el archivo y vuelve a abrir Tomate."
        ))
        .wrap(true)
        .max_width_chars(70)
        .justify(gtk::Justification::Center)
        .build();
    page.append(&icon);
    page.append(&title);
    page.append(&detail);
    window.set_child(Some(&page));
}

/// Exporta la ventana (xdg-foreign) para que los diálogos del portal cuelguen de ella. El handle
/// sigue exportado mientras viva la ventana. Fuera de Wayland, los diálogos salen sin padre.
fn export_handle(link: &Rc<CoreLink>, window: &gtk::ApplicationWindow) {
    let Some(toplevel) = window
        .surface()
        .and_then(|s| s.downcast::<gdk_wayland::WaylandToplevel>().ok())
    else {
        return;
    };
    let link = link.clone();
    toplevel.export_handle(move |_, handle| match handle {
        Ok(h) => {
            link.send(Command::SetParentWindow(Some(format!("wayland:{h}"))));
        }
        Err(e) => eprintln!("[tomate] exportar la ventana para el portal: {e}"),
    });
}

fn confirm_stop(root: &gtk::ApplicationWindow, sender: &ComponentSender<App>) {
    let dialog = gtk::AlertDialog::builder()
        .message("¿Detener la transmisión?")
        .detail("Se cortará la emisión en todos los destinos.")
        .buttons(["Cancelar", "Detener"])
        .cancel_button(0)
        .default_button(0)
        .modal(true)
        .build();
    let sender = sender.clone();
    dialog.choose(Some(root), None::<&gio::Cancellable>, move |res| {
        if res == Ok(1) {
            sender.input(AppMsg::StopConfirmed);
        }
    });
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

fn add_actions(window: &gtk::ApplicationWindow, sender: &ComponentSender<App>) {
    let add = |name: &str, msg: fn() -> AppMsg| {
        let action = gio::SimpleAction::new(name, None);
        let sender = sender.clone();
        action.connect_activate(move |_, _| sender.input(msg()));
        window.add_action(&action);
    };
    add("settings", || AppMsg::OpenSettings(None));
    add("about", || AppMsg::About);
}
