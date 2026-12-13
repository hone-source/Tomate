//! Página Cuenta de Twitch (regla 17): conectarla trae el canal del chat y la stream key del
//! destino de Twitch. Es el único sitio donde se inicia sesión: sin sesión, el panel del chat no se
//! muestra. La ventana de Twitch (con el código y la alternativa del navegador) la abre el panel
//! del chat, que sigue la conexión aunque esté oculto.
//!
//! Para el usuario hay una sola sesión: la cuenta conectada y la sesión del chat. Esta página
//! muestra las dos juntas (si el chat tiene sesión lo avisa la ventana, porque el núcleo no lo
//! sabe), y «Cerrar sesión» lo pide hacia fuera: lo hace el panel del chat, que tiene la sesión.

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{Command, Snapshot, Twitch, TwitchConnection};

use crate::core_link::CoreLink;
use crate::labels;

pub struct TwitchPageInit {
    pub link: Rc<CoreLink>,
    /// El chat tiene sesión de Twitch.
    pub signed_in: bool,
}

#[derive(Debug)]
pub enum TwitchPageMsg {
    Snapshot(Arc<Snapshot>),
    /// El chat tiene (o ya no tiene) sesión de Twitch.
    SignedIn(bool),
    Connect,
    Cancel,
    SignOut,
}

#[derive(Debug)]
pub enum TwitchPageOut {
    /// Cerrar la sesión de Twitch: borrar la del chat y olvidar la cuenta y el canal.
    SignOut,
}

pub struct TwitchPage {
    link: Rc<CoreLink>,
    twitch: Twitch,
    signed_in: bool,
}

#[relm4::component(pub)]
impl Component for TwitchPage {
    type Init = TwitchPageInit;
    type Input = TwitchPageMsg;
    type Output = TwitchPageOut;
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
                set_label: "Un solo inicio de sesión: en la ventana de Twitch que se abre entras con tu cuenta y autorizas a Jito. Jito trae el nombre de tu canal para el chat y tu stream key para el destino de Twitch (que se crea si no hay ninguno) y los guarda (la key, en el almacén de secretos), y el chat de tu canal aparece a la derecha, con tu sesión para escribir. Sin sesión no se muestra ningún chat. El acceso a la API no se guarda: se usa una vez y se revoca. Al cerrar la sesión, Jito olvida la cuenta y el canal y borra lo que guardó el chat; la stream key se queda en el destino.",
                set_xalign: 0.0,
                set_wrap: true,
                add_css_class: "caption",
                add_css_class: "dim-label",
            },
            gtk::Label {
                set_xalign: 0.0,
                set_wrap: true,
                #[watch]
                set_label: &labels::twitch_status(&model.twitch, model.signed_in),
            },
            gtk::Box {
                set_spacing: 6,

                gtk::Button {
                    set_label: "Iniciar sesión con Twitch",
                    add_css_class: "suggested-action",
                    #[watch]
                    set_visible: model.idle() && !model.session(),
                    #[watch]
                    set_sensitive: model.twitch.available,
                    connect_clicked => TwitchPageMsg::Connect,
                },
                gtk::Button {
                    set_label: "Cerrar sesión",
                    set_tooltip_text: Some("Cierra la sesión de Twitch en Jito: olvida la cuenta y el canal y borra lo que guardó el chat. La stream key se queda en el destino"),
                    #[watch]
                    set_visible: model.idle() && model.twitch.account.is_some(),
                    connect_clicked => TwitchPageMsg::SignOut,
                },
                gtk::Button {
                    set_label: "Cancelar",
                    #[watch]
                    set_visible: !model.idle(),
                    connect_clicked => TwitchPageMsg::Cancel,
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
        init: TwitchPageInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let TwitchPageInit { link, signed_in } = init;
        let model = TwitchPage {
            link: link.clone(),
            twitch: Twitch::default(),
            signed_in,
        };
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), TwitchPageMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: TwitchPageMsg, sender: ComponentSender<Self>, _: &Self::Root) {
        match msg {
            TwitchPageMsg::Snapshot(s) => self.twitch = s.twitch.clone(),
            TwitchPageMsg::SignedIn(on) => self.signed_in = on,
            TwitchPageMsg::Connect => self.send(Command::ConnectTwitch),
            TwitchPageMsg::Cancel => self.send(Command::CancelTwitch),
            TwitchPageMsg::SignOut => {
                let _ = sender.output(TwitchPageOut::SignOut);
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

    fn idle(&self) -> bool {
        self.twitch.connection == TwitchConnection::Idle
    }

    /// Sesión completa: cuenta conectada y chat con sesión.
    fn session(&self) -> bool {
        self.signed_in && self.twitch.account.is_some()
    }
}
