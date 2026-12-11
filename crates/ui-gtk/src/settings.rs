//! Ajustes: lienzo, perfiles de codificación, destinos, canal del chat y cuenta de Twitch, en
//! páginas con una barra lateral. Los cambios se aplican al momento. Con un destino transmitiendo,
//! lo que no se puede cambiar en vivo (regla 8) se muestra bloqueado. Conectar la cuenta de Twitch
//! rellena el canal y la stream key (regla 17).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gio, glib};
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{
    Canvas, Command, Destination, Id, Profile, Snapshot, Twitch, TwitchConnection,
};
use tomate_protocol::engine::Secret;

use crate::core_link::CoreLink;
use crate::labels;

const RESOLUTIONS: [(u32, u32); 3] = [(1280, 720), (1920, 1080), (2560, 1440)];
const RESOLUTION_LABELS: [&str; 3] = ["1280×720", "1920×1080", "2560×1440"];
const FPS: [u32; 3] = [24, 30, 60];
const FPS_LABELS: [&str; 3] = ["24", "30", "60"];
const PROFILE_RESOLUTIONS: [(u32, u32); 3] = [(854, 480), (1280, 720), (1920, 1080)];
const PROFILE_RESOLUTION_LABELS: [&str; 3] = ["854×480", "1280×720", "1920×1080"];

/// Posición de `value` en `list`, o «ninguna» para un `DropDown`.
fn index_of<T: PartialEq>(list: &[T], value: &T) -> u32 {
    list.iter()
        .position(|v| v == value)
        .map_or(gtk::INVALID_LIST_POSITION, |i| i as u32)
}

pub struct SettingsInit {
    pub link: Rc<CoreLink>,
    pub parent: gtk::Window,
    /// Página que se abre («destinos»); por defecto, la primera.
    pub page: Option<&'static str>,
}

#[derive(Debug)]
pub enum SettingsMsg {
    Snapshot(Arc<Snapshot>),
    /// Vuelve a mostrar la ventana, en esa página si se indica.
    Present(Option<&'static str>),
    /// Pasa a otra página sin volver a presentar la ventana.
    ShowPage(&'static str),
    Resolution(u32),
    Fps(u32),
    AddDestination,
    ChatEdited(String),
    ApplyChat,
    ConnectTwitch,
    CancelTwitch,
    ForgetTwitch,
    /// Abre en el navegador del sistema la página donde se introduce el código (alternativa a la
    /// ventana de Twitch de Jito; así no se inicia la sesión del chat).
    OpenActivate,
}

#[derive(Debug)]
pub enum SettingsOut {
    Closed,
}

pub struct Settings {
    link: Rc<CoreLink>,
    live: bool,
    resolution: u32,
    fps: u32,
    video_path: String,
    encoders: String,
    web_alpha: String,
    profiles: FactoryVecDeque<ProfileGroup>,
    profile_ids: Vec<Id>,
    destinations: FactoryVecDeque<DestGroup>,
    destination_ids: Vec<Id>,
    /// Página que mostrar en la próxima actualización de la vista.
    page: Cell<Option<&'static str>>,
    /// Canal del chat según el núcleo, y texto del campo mientras se edita.
    chat_channel: Option<String>,
    chat_text: String,
    /// Texto que poner en el campo en la próxima actualización de la vista: el del núcleo cuando
    /// cambia o tras aplicar (así un canal rechazado vuelve atrás).
    chat_reset: Cell<Option<String>>,
    twitch: Twitch,
}

#[relm4::component(pub)]
impl Component for Settings {
    type Init = SettingsInit;
    type Input = SettingsMsg;
    type Output = SettingsOut;
    type CommandOutput = ();

    view! {
        gtk::Window {
            set_title: Some("Ajustes"),
            set_modal: true,
            set_transient_for: Some(&parent),
            set_default_size: (760, 560),
            connect_close_request[sender] => move |_| {
                let _ = sender.output(SettingsOut::Closed);
                glib::Propagation::Proceed
            },

            gtk::Box {
                gtk::StackSidebar {
                    set_stack: &stack,
                    set_size_request: (160, -1),
                },
                gtk::Separator {
                    set_orientation: gtk::Orientation::Vertical,
                },
                #[name = "stack"]
                gtk::Stack {
                    set_hexpand: true,
                    set_vexpand: true,

                    add_titled[Some("lienzo"), "Lienzo"] = &gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 6,
                        add_css_class: "dialog-content",

                        gtk::Label {
                            set_label: "Lienzo",
                            set_xalign: 0.0,
                            add_css_class: "heading",
                        },
                        gtk::Label {
                            set_label: "Resolución y fotogramas por segundo de la composición",
                            set_xalign: 0.0,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                        },
                        gtk::Box {
                            set_spacing: 6,
                            add_css_class: "lock-banner",
                            #[watch]
                            set_visible: model.live,

                            gtk::Image {
                                set_icon_name: Some("changes-prevent-symbolic"),
                            },
                            gtk::Label {
                                set_label: "Hay destinos transmitiendo: la resolución y los fps no se pueden cambiar en vivo",
                                set_wrap: true,
                                set_xalign: 0.0,
                            },
                        },
                        gtk::Grid {
                            set_row_spacing: 4,
                            set_column_spacing: 8,

                            attach[0, 0, 1, 1] = &gtk::Label {
                                set_label: "Resolución",
                                set_xalign: 1.0,
                                add_css_class: "field-label",
                            },
                            attach[1, 0, 1, 1] = &gtk::DropDown::from_strings(&RESOLUTION_LABELS) {
                                #[watch]
                                set_sensitive: !model.live,
                                #[watch]
                                #[block_signal(resolution_changed)]
                                set_selected: model.resolution,
                                connect_selected_notify[sender] => move |d| {
                                    let _ = sender.input_sender().send(SettingsMsg::Resolution(d.selected()));
                                } @resolution_changed,
                            },
                            attach[0, 1, 1, 1] = &gtk::Label {
                                set_label: "Fotogramas por segundo",
                                set_xalign: 1.0,
                                add_css_class: "field-label",
                            },
                            attach[1, 1, 1, 1] = &gtk::DropDown::from_strings(&FPS_LABELS) {
                                #[watch]
                                set_sensitive: !model.live,
                                #[watch]
                                #[block_signal(fps_changed)]
                                set_selected: model.fps,
                                connect_selected_notify[sender] => move |d| {
                                    let _ = sender.input_sender().send(SettingsMsg::Fps(d.selected()));
                                } @fps_changed,
                            },
                        },
                    },

                    add_titled[Some("codificacion"), "Codificación"] = &gtk::ScrolledWindow {
                        set_hscrollbar_policy: gtk::PolicyType::Never,

                        gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 6,
                            add_css_class: "dialog-content",

                            gtk::Label {
                                set_label: "Motor",
                                set_xalign: 0.0,
                                add_css_class: "heading",
                            },
                            gtk::Label {
                                set_label: "Lo que informó el motor al arrancar",
                                set_xalign: 0.0,
                                add_css_class: "caption",
                                add_css_class: "dim-label",
                            },
                            gtk::Grid {
                                set_row_spacing: 4,
                                set_column_spacing: 8,

                                attach[0, 0, 1, 1] = &gtk::Label {
                                    set_label: "Ruta de vídeo",
                                    set_xalign: 1.0,
                                    add_css_class: "field-label",
                                },
                                attach[1, 0, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_wrap: true,
                                    #[watch]
                                    set_label: &model.video_path,
                                },
                                attach[0, 1, 1, 1] = &gtk::Label {
                                    set_label: "Encoders de vídeo",
                                    set_xalign: 1.0,
                                    add_css_class: "field-label",
                                },
                                attach[1, 1, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_wrap: true,
                                    #[watch]
                                    set_label: &model.encoders,
                                },
                                attach[0, 2, 1, 1] = &gtk::Label {
                                    set_label: "Transparencia web",
                                    set_xalign: 1.0,
                                    add_css_class: "field-label",
                                },
                                attach[1, 2, 1, 1] = &gtk::Label {
                                    set_xalign: 0.0,
                                    set_wrap: true,
                                    #[watch]
                                    set_label: &model.web_alpha,
                                },
                            },
                            #[local_ref]
                            profiles_box -> gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 6,
                            },
                        },
                    },

                    add_titled[Some("destinos"), "Destinos"] = &gtk::ScrolledWindow {
                        set_hscrollbar_policy: gtk::PolicyType::Never,

                        gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 6,
                            add_css_class: "dialog-content",

                            #[local_ref]
                            destinations_box -> gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 6,
                            },
                            gtk::Box {
                                set_spacing: 6,

                                gtk::Button {
                                    set_label: "Añadir destino",
                                    connect_clicked => SettingsMsg::AddDestination,
                                },
                                gtk::Button {
                                    set_label: "Rellenar desde tu cuenta de Twitch…",
                                    add_css_class: "flat",
                                    connect_clicked => SettingsMsg::ShowPage("twitch"),
                                },
                            },
                        },
                    },

                    add_titled[Some("chat"), "Chat"] = &gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 6,
                        add_css_class: "dialog-content",

                        gtk::Label {
                            set_label: "Chat de Twitch",
                            set_xalign: 0.0,
                            add_css_class: "heading",
                        },
                        gtk::Label {
                            set_label: "Se muestra en el panel de la derecha, solo de lectura: no se inicia sesión ni se guarda nada. No sale en la emisión.",
                            set_xalign: 0.0,
                            set_wrap: true,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                        },
                        gtk::Grid {
                            set_row_spacing: 4,
                            set_column_spacing: 8,

                            attach[0, 0, 1, 1] = &gtk::Label {
                                set_label: "Canal",
                                set_xalign: 1.0,
                                add_css_class: "field-label",
                            },
                            #[name = "chat_entry"]
                            attach[1, 0, 1, 1] = &gtk::Entry {
                                set_hexpand: true,
                                set_placeholder_text: Some("Nombre del canal, como en twitch.tv/nombre"),
                                connect_changed[sender] => move |e| {
                                    let _ = sender.input_sender().send(SettingsMsg::ChatEdited(e.text().into()));
                                },
                                connect_activate => SettingsMsg::ApplyChat,
                            },
                            attach[2, 0, 1, 1] = &gtk::Button {
                                set_label: "Aplicar",
                                connect_clicked => SettingsMsg::ApplyChat,
                            },
                        },
                        gtk::Button {
                            set_label: "Rellenar desde tu cuenta de Twitch…",
                            set_halign: gtk::Align::Start,
                            add_css_class: "flat",
                            connect_clicked => SettingsMsg::ShowPage("twitch"),
                        },
                        gtk::Label {
                            set_label: "Al iniciar sesión con tu cuenta de Twitch, el chat queda listo para escribir.",
                            set_xalign: 0.0,
                            set_wrap: true,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                        },
                    },

                    add_titled[Some("twitch"), "Cuenta de Twitch"] = &gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 6,
                        add_css_class: "dialog-content",

                        gtk::Label {
                            set_label: "Cuenta de Twitch",
                            set_xalign: 0.0,
                            add_css_class: "heading",
                        },
                        gtk::Label {
                            set_label: "Un solo inicio de sesión: en la ventana de Twitch que se abre entras con tu cuenta y autorizas a Jito. Jito trae el nombre de tu canal para el chat y tu stream key para el destino de Twitch (que se crea si no hay ninguno) y los guarda (la key, en el almacén de secretos), y el chat queda con tu sesión para escribir hasta que la cierres. El acceso a la API no se guarda: se usa una vez y se revoca.",
                            set_xalign: 0.0,
                            set_wrap: true,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                        },
                        gtk::Label {
                            set_xalign: 0.0,
                            set_wrap: true,
                            #[watch]
                            set_label: &labels::twitch_status(&model.twitch),
                        },
                        gtk::Label {
                            set_xalign: 0.0,
                            set_selectable: true,
                            add_css_class: "device-code",
                            #[watch]
                            set_visible: matches!(model.twitch.connection, TwitchConnection::Waiting { .. }),
                            #[watch]
                            set_label: match &model.twitch.connection {
                                TwitchConnection::Waiting { user_code, .. } => user_code,
                                _ => "",
                            },
                        },
                        gtk::Box {
                            set_spacing: 6,

                            gtk::Button {
                                add_css_class: "suggested-action",
                                #[watch]
                                set_visible: model.twitch.connection == TwitchConnection::Idle,
                                #[watch]
                                set_sensitive: model.twitch.available,
                                #[watch]
                                set_label: if model.twitch.account.is_some() {
                                    "Volver a iniciar sesión"
                                } else {
                                    "Iniciar sesión con Twitch"
                                },
                                connect_clicked => SettingsMsg::ConnectTwitch,
                            },
                            gtk::Button {
                                set_label: "Abrir en tu navegador",
                                set_tooltip_text: Some("Si no puedes entrar en la ventana de Twitch de Jito: se conecta la cuenta, pero el chat no queda con tu sesión"),
                                add_css_class: "flat",
                                #[watch]
                                set_visible: matches!(model.twitch.connection, TwitchConnection::Waiting { .. }),
                                connect_clicked => SettingsMsg::OpenActivate,
                            },
                            gtk::Button {
                                set_label: "Cancelar",
                                #[watch]
                                set_visible: model.twitch.connection != TwitchConnection::Idle,
                                connect_clicked => SettingsMsg::CancelTwitch,
                            },
                            gtk::Button {
                                set_label: "Olvidar la cuenta",
                                set_tooltip_text: Some("El canal y la stream key se quedan"),
                                add_css_class: "flat",
                                #[watch]
                                set_visible: model.twitch.connection == TwitchConnection::Idle
                                    && model.twitch.account.is_some(),
                                connect_clicked => SettingsMsg::ForgetTwitch,
                            },
                        },
                        gtk::Label {
                            set_label: "Esta compilación no tiene el Client ID de la aplicación de Twitch: ponlo en el código o en TOMATE_TWITCH_CLIENT_ID.",
                            set_xalign: 0.0,
                            set_wrap: true,
                            add_css_class: "caption",
                            add_css_class: "warning",
                            #[watch]
                            set_visible: !model.twitch.available,
                        },
                    },
                },
            },
        }
    }

    fn init(
        init: SettingsInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let SettingsInit { link, parent, page } = init;
        let model = Settings {
            link: link.clone(),
            live: false,
            resolution: gtk::INVALID_LIST_POSITION,
            fps: gtk::INVALID_LIST_POSITION,
            video_path: String::new(),
            encoders: String::new(),
            web_alpha: String::new(),
            profiles: FactoryVecDeque::builder()
                .launch(gtk::Box::default())
                .detach(),
            profile_ids: Vec::new(),
            destinations: FactoryVecDeque::builder()
                .launch(gtk::Box::default())
                .detach(),
            destination_ids: Vec::new(),
            page: Cell::new(page),
            chat_channel: None,
            chat_text: String::new(),
            chat_reset: Cell::new(None),
            twitch: Twitch::default(),
        };
        let profiles_box = model.profiles.widget();
        let destinations_box = model.destinations.widget();
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), SettingsMsg::Snapshot);
        root.present();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: SettingsMsg, _: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            // La ventana de Twitch la abre el panel del chat, que sigue la conexión.
            SettingsMsg::Snapshot(s) => self.sync(&s),
            SettingsMsg::Present(page) => {
                self.page.set(page);
                root.present();
            }
            SettingsMsg::ShowPage(page) => self.page.set(Some(page)),
            SettingsMsg::Resolution(i) => {
                let s = self.link.snapshot();
                if let Some(&(width, height)) = RESOLUTIONS.get(i as usize) {
                    self.set_canvas(Canvas {
                        width,
                        height,
                        ..s.canvas
                    });
                }
            }
            SettingsMsg::Fps(i) => {
                let s = self.link.snapshot();
                if let Some(&fps) = FPS.get(i as usize) {
                    self.set_canvas(Canvas { fps, ..s.canvas });
                }
            }
            SettingsMsg::AddDestination => {
                self.link.send(Command::AddDestination);
            }
            SettingsMsg::ChatEdited(text) => self.chat_text = text,
            SettingsMsg::ApplyChat => {
                let text = self.chat_text.trim();
                if Some(text) != self.chat_channel.as_deref() {
                    let channel = (!text.is_empty()).then(|| text.to_string());
                    self.link.send(Command::SetChatChannel(channel));
                }
                // Refleja lo que el núcleo aceptó, ya normalizado, o vuelve a su valor.
                let s = self.link.snapshot();
                self.sync(&s);
                self.chat_reset
                    .set(Some(self.chat_channel.clone().unwrap_or_default()));
            }
            SettingsMsg::ConnectTwitch => {
                self.link.send(Command::ConnectTwitch);
                self.sync(&self.link.snapshot());
            }
            SettingsMsg::CancelTwitch => {
                self.link.send(Command::CancelTwitch);
                self.sync(&self.link.snapshot());
            }
            SettingsMsg::ForgetTwitch => {
                self.link.send(Command::ForgetTwitch);
                self.sync(&self.link.snapshot());
            }
            SettingsMsg::OpenActivate => {
                if let TwitchConnection::Waiting {
                    verification_uri, ..
                } = &self.twitch.connection
                {
                    open_uri(root, verification_uri);
                }
            }
        }
    }

    fn post_view() {
        if let Some(page) = model.page.take() {
            stack.set_visible_child_name(page);
        }
        if let Some(text) = model.chat_reset.take() {
            chat_entry.set_text(&text);
        }
    }
}

/// Abre una página en el navegador del sistema (en Flatpak, por el portal OpenURI).
fn open_uri(parent: &gtk::Window, uri: &str) {
    gtk::UriLauncher::new(uri).launch(Some(parent), None::<&gio::Cancellable>, |r| {
        if let Err(e) = r {
            eprintln!("[tomate] abrir la página de Twitch: {e}");
        }
    });
}

impl Settings {
    fn set_canvas(&mut self, canvas: Canvas) {
        if canvas != self.link.snapshot().canvas {
            self.link.send(Command::SetCanvas(canvas));
        }
        // Refleja lo que el núcleo aceptó (o devuelve el control a su valor).
        let s = self.link.snapshot();
        self.sync(&s);
    }

    fn sync(&mut self, s: &Snapshot) {
        if s.chat_channel != self.chat_channel {
            self.chat_channel = s.chat_channel.clone();
            self.chat_reset
                .set(Some(self.chat_channel.clone().unwrap_or_default()));
        }
        self.live = s.is_live();
        self.twitch = s.twitch.clone();
        self.resolution = index_of(&RESOLUTIONS, &(s.canvas.width, s.canvas.height));
        self.fps = index_of(&FPS, &s.canvas.fps);
        self.video_path = labels::video_path(s);
        match &s.capabilities {
            Some(c) => {
                self.encoders = if c.video_encoders.is_empty() {
                    "ninguno".into()
                } else {
                    c.video_encoders.join(", ")
                };
                self.web_alpha = if c.web_alpha {
                    "Se mezcla el alfa por píxel".into()
                } else {
                    "No: falta el vacompositor parcheado (tools/gst-va); se verán opacas".into()
                };
            }
            None => {
                self.encoders = "sin datos del motor".into();
                self.web_alpha = "sin datos del motor".into();
            }
        }

        let profile_ids: Vec<Id> = s.profiles.iter().map(|p| p.id.clone()).collect();
        {
            let mut groups = self.profiles.guard();
            if profile_ids != self.profile_ids {
                groups.clear();
                for p in &s.profiles {
                    groups.push_back((self.link.clone(), p.clone()));
                }
                self.profile_ids = profile_ids;
            }
            for (i, p) in s.profiles.iter().enumerate() {
                if let Some(g) = groups.get_mut(i) {
                    g.set(s, p);
                }
            }
        }

        let destination_ids: Vec<Id> = s.destinations.iter().map(|d| d.id.clone()).collect();
        let mut groups = self.destinations.guard();
        if destination_ids != self.destination_ids {
            groups.clear();
            let profiles: Vec<(Id, String)> = s
                .profiles
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect();
            for d in &s.destinations {
                groups.push_back((self.link.clone(), profiles.clone(), d.clone()));
            }
            self.destination_ids = destination_ids;
        }
        for (i, d) in s.destinations.iter().enumerate() {
            if let Some(g) = groups.get_mut(i) {
                g.set(d);
            }
        }
    }
}

// ───────────────────────── Perfiles ─────────────────────────

#[derive(Debug)]
pub enum ProfileMsg {
    Resolution(u32),
    Bitrate(f64),
    Keyframes(f64),
}

pub struct ProfileGroup {
    link: Rc<CoreLink>,
    profile: Profile,
    resolution: u32,
    /// Lo usa un destino que transmite: no se toca (regla 8).
    locked: bool,
}

impl ProfileGroup {
    fn set(&mut self, s: &Snapshot, p: &Profile) {
        self.profile = p.clone();
        self.resolution = index_of(&PROFILE_RESOLUTIONS, &(p.width, p.height));
        self.locked = s
            .destinations
            .iter()
            .any(|d| d.enabled && d.profile == p.id);
    }

    /// Cada cambio parte del perfil actual del núcleo, no del que había al abrir.
    fn update_profile(&mut self, change: impl FnOnce(&mut Profile)) {
        let s = self.link.snapshot();
        let Some(current) = s.profile(&self.profile.id) else {
            return;
        };
        let mut new = current.clone();
        change(&mut new);
        if &new != current {
            self.link.send(Command::UpdateProfile(new));
        }
        let s = self.link.snapshot();
        if let Some(p) = s.profile(&self.profile.id) {
            self.set(&s, p);
        }
    }
}

#[relm4::factory(pub)]
impl FactoryComponent for ProfileGroup {
    type Init = (Rc<CoreLink>, Profile);
    type Input = ProfileMsg;
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = gtk::Box;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 4,
            add_css_class: "group",

            gtk::Label {
                set_xalign: 0.0,
                add_css_class: "heading",
                #[watch]
                set_label: &format!("Perfil {}", self.profile.name),
            },
            gtk::Label {
                set_label: "Los destinos con el mismo perfil comparten una sola codificación",
                set_xalign: 0.0,
                add_css_class: "caption",
                add_css_class: "dim-label",
            },
            gtk::Box {
                set_spacing: 6,
                add_css_class: "lock-banner",
                #[watch]
                set_visible: self.locked,

                gtk::Image {
                    set_icon_name: Some("changes-prevent-symbolic"),
                },
                gtk::Label {
                    set_label: "Lo usa un destino que transmite: detén ese destino para cambiar el perfil",
                    set_wrap: true,
                    set_xalign: 0.0,
                },
            },
            gtk::Grid {
                set_row_spacing: 4,
                set_column_spacing: 8,

                attach[0, 0, 1, 1] = &gtk::Label {
                    set_label: "Códecs",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 0, 1, 1] = &gtk::Label {
                    set_xalign: 0.0,
                    #[watch]
                    set_label: &format!("Vídeo H.264 · audio AAC a {} kbps", self.profile.audio_kbps),
                },
                attach[0, 1, 1, 1] = &gtk::Label {
                    set_label: "Resolución",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 1, 1, 1] = &gtk::DropDown::from_strings(&PROFILE_RESOLUTION_LABELS) {
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_sensitive: !self.locked,
                    #[watch]
                    #[block_signal(resolution_changed)]
                    set_selected: self.resolution,
                    connect_selected_notify[sender] => move |d| {
                        let _ = sender.input_sender().send(ProfileMsg::Resolution(d.selected()));
                    } @resolution_changed,
                },
                attach[0, 2, 1, 1] = &gtk::Label {
                    set_label: "Bitrate de vídeo (kbps)",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 2, 1, 1] = &gtk::SpinButton::with_range(500.0, 12000.0, 250.0) {
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_sensitive: !self.locked,
                    #[watch]
                    #[block_signal(bitrate_changed)]
                    set_value: f64::from(self.profile.bitrate_kbps),
                    connect_value_changed[sender] => move |s| {
                        let _ = sender.input_sender().send(ProfileMsg::Bitrate(s.value()));
                    } @bitrate_changed,
                },
                attach[0, 3, 1, 1] = &gtk::Label {
                    set_label: "Keyframe cada (s)",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 3, 1, 1] = &gtk::SpinButton::with_range(1.0, 10.0, 1.0) {
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_sensitive: !self.locked,
                    #[watch]
                    #[block_signal(keyframes_changed)]
                    set_value: f64::from(self.profile.keyframe_s),
                    connect_value_changed[sender] => move |s| {
                        let _ = sender.input_sender().send(ProfileMsg::Keyframes(s.value()));
                    } @keyframes_changed,
                },
            },
        }
    }

    fn init_model(
        (link, profile): (Rc<CoreLink>, Profile),
        _: &DynamicIndex,
        _: FactorySender<Self>,
    ) -> Self {
        ProfileGroup {
            link,
            profile,
            resolution: gtk::INVALID_LIST_POSITION,
            locked: false,
        }
    }

    fn update(&mut self, msg: ProfileMsg, _: FactorySender<Self>) {
        match msg {
            ProfileMsg::Resolution(i) => {
                if let Some(&(width, height)) = PROFILE_RESOLUTIONS.get(i as usize) {
                    self.update_profile(|p| {
                        p.width = width;
                        p.height = height;
                    });
                }
            }
            ProfileMsg::Bitrate(v) => self.update_profile(|p| p.bitrate_kbps = v as u32),
            ProfileMsg::Keyframes(v) => self.update_profile(|p| p.keyframe_s = v as u32),
        }
    }
}

// ───────────────────────── Destinos ─────────────────────────

#[derive(Debug)]
pub enum DestMsg {
    NameEdited(String),
    UrlEdited(String),
    /// Aplica nombre, URL y perfil, que van juntos en una orden.
    Apply,
    Profile(u32),
    /// La key se envía al núcleo y no vuelve nunca a la UI (regla 9).
    Key(Secret),
    Remove,
}

pub struct DestGroup {
    link: Rc<CoreLink>,
    id: Id,
    name: String,
    /// Texto de los campos mientras se editan; solo se envían al aplicar.
    name_text: String,
    url_text: String,
    profile_ids: Vec<Id>,
    profile_names: Vec<String>,
    profile: u32,
    has_key: bool,
    /// Transmitiendo: servidor y perfil no se tocan (regla 8).
    enabled: bool,
}

impl DestGroup {
    fn set(&mut self, d: &Destination) {
        self.name = d.name.clone();
        self.profile = index_of(&self.profile_ids, &d.profile);
        self.has_key = d.has_key;
        self.enabled = d.enabled;
    }

    fn refresh(&mut self) {
        let s = self.link.snapshot();
        if let Some(d) = s.destination(&self.id) {
            self.set(d);
        }
    }

    fn send_details(&mut self, profile: u32) {
        let Some(profile) = self.profile_ids.get(profile as usize).cloned() else {
            return;
        };
        let s = self.link.snapshot();
        let Some(d) = s.destination(&self.id) else {
            return;
        };
        let (name, url) = (self.name_text.clone(), self.url_text.trim().to_string());
        if name != d.name || url != d.url || profile != d.profile {
            self.link.send(Command::UpdateDestination {
                id: self.id.clone(),
                name,
                url,
                profile,
            });
        }
        self.refresh();
    }
}

#[relm4::factory(pub)]
impl FactoryComponent for DestGroup {
    type Init = (Rc<CoreLink>, Vec<(Id, String)>, Destination);
    type Input = DestMsg;
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = gtk::Box;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 4,
            add_css_class: "group",

            gtk::Box {
                set_spacing: 6,

                gtk::Label {
                    set_xalign: 0.0,
                    set_hexpand: true,
                    add_css_class: "heading",
                    #[watch]
                    set_label: &self.name,
                },
                gtk::Button {
                    set_icon_name: "user-trash-symbolic",
                    set_tooltip_text: Some("Quitar destino"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: !self.enabled,
                    connect_clicked => DestMsg::Remove,
                },
            },
            gtk::Label {
                set_xalign: 0.0,
                set_wrap: true,
                add_css_class: "caption",
                add_css_class: "dim-label",
                #[watch]
                set_label: if self.enabled {
                    "Transmitiendo: detén el destino para cambiar el servidor o el perfil"
                } else {
                    "La stream key se guarda en el almacén de secretos del sistema y no se vuelve a mostrar"
                },
            },
            gtk::Grid {
                set_row_spacing: 4,
                set_column_spacing: 8,

                attach[0, 0, 1, 1] = &gtk::Label {
                    set_label: "Nombre",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 0, 1, 1] = &gtk::Entry {
                    set_hexpand: true,
                    set_text: &self.name_text,
                    connect_changed[sender] => move |e| {
                        let _ = sender.input_sender().send(DestMsg::NameEdited(e.text().into()));
                    },
                    connect_activate => DestMsg::Apply,
                },
                attach[2, 0, 1, 1] = &gtk::Button {
                    set_label: "Aplicar",
                    connect_clicked => DestMsg::Apply,
                },
                attach[0, 1, 1, 1] = &gtk::Label {
                    set_label: "Servidor",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 1, 1, 1] = &gtk::Entry {
                    set_hexpand: true,
                    set_text: &self.url_text,
                    set_placeholder_text: Some("URL sin la stream key"),
                    #[watch]
                    set_sensitive: !self.enabled,
                    connect_changed[sender] => move |e| {
                        let _ = sender.input_sender().send(DestMsg::UrlEdited(e.text().into()));
                    },
                    connect_activate => DestMsg::Apply,
                },
                attach[2, 1, 1, 1] = &gtk::Button {
                    set_label: "Aplicar",
                    #[watch]
                    set_sensitive: !self.enabled,
                    connect_clicked => DestMsg::Apply,
                },
                attach[0, 2, 1, 1] = &gtk::Label {
                    set_label: "Perfil",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                attach[1, 2, 1, 1] = &gtk::DropDown::from_strings(
                    &self.profile_names.iter().map(String::as_str).collect::<Vec<_>>(),
                ) {
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_sensitive: !self.enabled,
                    #[watch]
                    #[block_signal(profile_changed)]
                    set_selected: self.profile,
                    connect_selected_notify[sender] => move |d| {
                        let _ = sender.input_sender().send(DestMsg::Profile(d.selected()));
                    } @profile_changed,
                },
                attach[0, 3, 1, 1] = &gtk::Label {
                    set_label: "Stream key",
                    set_xalign: 1.0,
                    add_css_class: "field-label",
                },
                #[name = "key"]
                attach[1, 3, 1, 1] = &gtk::PasswordEntry {
                    set_hexpand: true,
                    set_show_peek_icon: true,
                    #[watch]
                    set_placeholder_text: Some(if self.has_key {
                        "Guardada (escribe otra para sustituirla)"
                    } else {
                        "Sin guardar"
                    }),
                    connect_activate[sender] => move |e| {
                        // Un solo sentido: el campo se vacía y la key no vuelve a la UI.
                        let value = e.text().to_string();
                        e.set_text("");
                        if !value.is_empty() {
                            let _ = sender.input_sender().send(DestMsg::Key(Secret::new(value)));
                        }
                    },
                },
                attach[2, 3, 1, 1] = &gtk::Button {
                    set_label: "Guardar",
                    connect_clicked[sender, key] => move |_| {
                        let value = key.text().to_string();
                        key.set_text("");
                        if !value.is_empty() {
                            let _ = sender.input_sender().send(DestMsg::Key(Secret::new(value)));
                        }
                    },
                },
            },
        }
    }

    fn init_model(
        (link, profiles, d): (Rc<CoreLink>, Vec<(Id, String)>, Destination),
        _: &DynamicIndex,
        _: FactorySender<Self>,
    ) -> Self {
        let mut group = DestGroup {
            link,
            id: d.id.clone(),
            name: d.name.clone(),
            name_text: d.name.clone(),
            url_text: d.url.clone(),
            profile_ids: profiles.iter().map(|p| p.0.clone()).collect(),
            profile_names: profiles.into_iter().map(|p| p.1).collect(),
            profile: gtk::INVALID_LIST_POSITION,
            has_key: d.has_key,
            enabled: d.enabled,
        };
        group.set(&d);
        group
    }

    fn update(&mut self, msg: DestMsg, _: FactorySender<Self>) {
        match msg {
            DestMsg::NameEdited(text) => self.name_text = text,
            DestMsg::UrlEdited(text) => self.url_text = text,
            DestMsg::Apply => self.send_details(self.profile),
            DestMsg::Profile(i) => self.send_details(i),
            DestMsg::Key(key) => {
                self.link.send(Command::SetStreamKey {
                    destination: self.id.clone(),
                    key,
                });
                self.refresh();
            }
            DestMsg::Remove => {
                self.link.send(Command::RemoveDestination(self.id.clone()));
            }
        }
    }
}
