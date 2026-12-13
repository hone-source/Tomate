//! Página Cuenta de Twitch (regla 17): conectarla trae el canal del chat y la stream key del
//! destino de Twitch. Es el único sitio donde se inicia sesión: sin sesión, el panel del chat no se
//! muestra. La ventana de Twitch la abre el panel del chat, que sigue la conexión aunque esté
//! oculto; aquí se ve el código y se ofrece abrir la página de autorización en el navegador del
//! sistema.

use std::rc::Rc;
use std::sync::Arc;

use gtk::gio;
use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{Command, Snapshot, Twitch, TwitchConnection};

use crate::core_link::CoreLink;
use crate::labels;

#[derive(Debug)]
pub enum TwitchPageMsg {
    Snapshot(Arc<Snapshot>),
    Connect,
    Cancel,
    Forget,
    /// Abre en el navegador del sistema la página donde se introduce el código (alternativa a la
    /// ventana de Twitch de Jito; así no se inicia la sesión del chat).
    OpenActivate,
}

pub struct TwitchPage {
    link: Rc<CoreLink>,
    twitch: Twitch,
}

#[relm4::component(pub)]
impl Component for TwitchPage {
    type Init = Rc<CoreLink>;
    type Input = TwitchPageMsg;
    type Output = ();
    type CommandOutput = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 6,
            add_css_class: "dialog-content",

            gtk::Label {
                set_label: "Cuenta de Twitch",
                set_xalign: 0.0,
                add_css_class: "heading",
            },
            gtk::Label {
                set_label: "Un solo inicio de sesión: en la ventana de Twitch que se abre entras con tu cuenta y autorizas a Jito. Jito trae el nombre de tu canal para el chat y tu stream key para el destino de Twitch (que se crea si no hay ninguno) y los guarda (la key, en el almacén de secretos), y el chat de tu canal aparece a la derecha, con tu sesión para escribir, hasta que la cierres. Sin sesión no se muestra ningún chat. El acceso a la API no se guarda: se usa una vez y se revoca.",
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
                    connect_clicked => TwitchPageMsg::Connect,
                },
                gtk::Button {
                    set_label: "Abrir en tu navegador",
                    set_tooltip_text: Some("Si no puedes entrar en la ventana de Twitch de Jito: se conecta la cuenta, pero el chat no queda con tu sesión y no se muestra"),
                    add_css_class: "flat",
                    #[watch]
                    set_visible: matches!(model.twitch.connection, TwitchConnection::Waiting { .. }),
                    connect_clicked => TwitchPageMsg::OpenActivate,
                },
                gtk::Button {
                    set_label: "Cancelar",
                    #[watch]
                    set_visible: model.twitch.connection != TwitchConnection::Idle,
                    connect_clicked => TwitchPageMsg::Cancel,
                },
                gtk::Button {
                    set_label: "Olvidar la cuenta",
                    set_tooltip_text: Some("El canal y la stream key se quedan"),
                    add_css_class: "flat",
                    #[watch]
                    set_visible: model.twitch.connection == TwitchConnection::Idle
                        && model.twitch.account.is_some(),
                    connect_clicked => TwitchPageMsg::Forget,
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
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = TwitchPage {
            link: link.clone(),
            twitch: Twitch::default(),
        };
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), TwitchPageMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: TwitchPageMsg, _: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            TwitchPageMsg::Snapshot(s) => self.twitch = s.twitch.clone(),
            TwitchPageMsg::Connect => self.send(Command::ConnectTwitch),
            TwitchPageMsg::Cancel => self.send(Command::CancelTwitch),
            TwitchPageMsg::Forget => self.send(Command::ForgetTwitch),
            TwitchPageMsg::OpenActivate => {
                if let TwitchConnection::Waiting {
                    verification_uri, ..
                } = &self.twitch.connection
                {
                    open_uri(root, verification_uri);
                }
            }
        }
    }
}

impl TwitchPage {
    /// Envía la orden y refleja al momento el estado de la conexión que deja.
    fn send(&mut self, cmd: Command) {
        self.link.send(cmd);
        self.twitch = self.link.snapshot().twitch.clone();
    }
}

/// Abre una página en el navegador del sistema (en Flatpak, por el portal OpenURI).
fn open_uri(widget: &impl IsA<gtk::Widget>, uri: &str) {
    let parent = widget.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(uri).launch(parent.as_ref(), None::<&gio::Cancellable>, |r| {
        if let Err(e) = r {
            eprintln!("[tomate] abrir la página de Twitch: {e}");
        }
    });
}
