//! Panel del chat de Twitch, a la derecha de la ventana (regla 16): cabecera con el canal, estados
//! sin canal y con el visor caído, y botones para recargar, cambiar el canal e iniciar o cerrar la
//! sesión. El chat lo muestra un visor intercambiable ([`Viewer`]): hoy, el chat emergente de
//! Twitch en WebKitGTK ([`webkit`]), en el que se escribe con su propio campo. Una página propia o
//! un chat nativo de GTK lo sustituirían cambiando [`new_viewer`], sin tocar el panel, el núcleo ni
//! Ajustes. El chat nunca entra en la emisión.
//!
//! Iniciar sesión es conectar la cuenta de Twitch (regla 17), venga de aquí o de Ajustes: mientras
//! el núcleo espera la autorización, el panel abre la página de activación en el visor, con su
//! sesión, y la cierra cuando la conexión termina. Así un solo inicio de sesión trae el canal y la
//! stream key y deja el chat listo para escribir. El visor se crea con el primer canal o al
//! iniciar sesión, así que sin ninguno de los dos no arranca nada.

mod webkit;

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{Command, Snapshot, TwitchConnection};

use crate::core_link::CoreLink;

/// Lo que el panel necesita del visor del chat.
trait Viewer {
    fn widget(&self) -> &gtk::Widget;
    /// Muestra el chat de ese canal (ya validado por el núcleo).
    fn show(&self, channel: &str);
    /// Deja de mostrar el chat y de recibir mensajes.
    fn clear(&self);
    /// Vuelve a cargar el canal actual, también después de un fallo.
    fn reload(&self);
    /// Abre la página donde el usuario autoriza a Jito (con el código ya puesto), en la sesión
    /// del visor: si no la tiene, inicia sesión ahí. El visor avisa con
    /// [`ViewerEvent::SignedIn`] cuando la sesión empieza.
    fn open_activation(&self, uri: &str, user_code: &str);
    /// Cierra esa página: la conexión terminó o se canceló.
    fn close_activation(&self);
    /// Cierra la sesión y borra lo que guardó.
    fn sign_out(&self);
}

/// Aviso del visor al panel.
#[derive(Debug)]
pub enum ViewerEvent {
    /// El visor dejó de funcionar (su proceso cayó o se perdió la conexión) y no se recupera
    /// solo: el panel ofrece recargar.
    Failed,
    /// Hay (o ya no hay) sesión con la que escribir.
    SignedIn(bool),
    /// La página del chat pidió iniciar sesión.
    LoginRequested,
    /// El usuario cerró la página de activación.
    ActivationClosed,
}

/// Elige el visor. `events` recibe sus avisos.
fn new_viewer(events: impl Fn(ViewerEvent) + 'static) -> Box<dyn Viewer> {
    Box::new(webkit::WebKitViewer::new(events))
}

#[derive(Debug)]
pub enum ChatMsg {
    Snapshot(Arc<Snapshot>),
    Reload,
    ChooseChannel,
    /// Inicia sesión (conecta la cuenta) o la cierra, según el estado.
    Session,
    Viewer(ViewerEvent),
}

#[derive(Debug)]
pub enum ChatOut {
    /// Abrir Ajustes en la página del chat.
    ChooseChannel,
}

pub struct Chat {
    link: Rc<CoreLink>,
    channel: Option<String>,
    /// Canal que muestra ahora el visor.
    shown: Option<String>,
    failed: bool,
    /// El visor tiene sesión con la que escribir.
    signed_in: bool,
    /// Hay Client ID: se puede iniciar sesión.
    can_sign_in: bool,
    /// Página de activación abierta en el visor.
    activation: Option<String>,
    viewer: Option<Box<dyn Viewer>>,
    /// Contenedor del visor, que se añade al llegar el primer canal.
    viewer_box: gtk::Box,
}

#[relm4::component(pub)]
impl Component for Chat {
    type Init = Rc<CoreLink>;
    type Input = ChatMsg;
    type Output = ChatOut;
    type CommandOutput = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_size_request: (280, -1),
            add_css_class: "dock",

            gtk::Label {
                set_xalign: 0.0,
                set_ellipsize: gtk::pango::EllipsizeMode::End,
                add_css_class: "dock-title",
                #[watch]
                set_label: &match &model.channel {
                    Some(c) => format!("Chat · {c}"),
                    None => "Chat".into(),
                },
            },
            #[name = "stack"]
            gtk::Stack {
                set_vexpand: true,

                add_named[Some("empty")] = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 8,
                    set_valign: gtk::Align::Center,
                    set_margin_start: 12,
                    set_margin_end: 12,

                    gtk::Label {
                        set_label: "Inicia sesión con Twitch para ver tu chat y escribir en él, o elige otro canal para solo leerlo.",
                        set_wrap: true,
                        set_justify: gtk::Justification::Center,
                        add_css_class: "dim-label",
                    },
                    gtk::Button {
                        set_label: "Iniciar sesión con Twitch",
                        set_tooltip_text: Some("Trae tu canal y tu stream key, y deja el chat listo para escribir"),
                        set_halign: gtk::Align::Center,
                        add_css_class: "suggested-action",
                        #[watch]
                        set_sensitive: model.can_sign_in,
                        connect_clicked => ChatMsg::Session,
                    },
                    gtk::Button {
                        set_label: "Elegir canal…",
                        set_halign: gtk::Align::Center,
                        connect_clicked => ChatMsg::ChooseChannel,
                    },
                },
                add_named[Some("failed")] = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 8,
                    set_valign: gtk::Align::Center,
                    set_margin_start: 12,
                    set_margin_end: 12,

                    gtk::Label {
                        set_label: "El chat se cerró inesperadamente.",
                        set_wrap: true,
                        set_justify: gtk::Justification::Center,
                        add_css_class: "dim-label",
                    },
                    gtk::Button {
                        set_label: "Recargar",
                        set_halign: gtk::Align::Center,
                        connect_clicked => ChatMsg::Reload,
                    },
                },
                add_named[Some("viewer")] = &gtk::Box {
                    #[local_ref]
                    viewer_box -> gtk::Box {
                        set_hexpand: true,
                        set_vexpand: true,
                    },
                },
            },
            gtk::Box {
                add_css_class: "dock-footer",

                gtk::Button {
                    set_icon_name: "view-refresh-symbolic",
                    set_tooltip_text: Some("Recargar el chat"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.channel.is_some(),
                    connect_clicked => ChatMsg::Reload,
                },
                gtk::Button {
                    set_icon_name: "document-edit-symbolic",
                    set_tooltip_text: Some("Cambiar el canal"),
                    add_css_class: "flat",
                    connect_clicked => ChatMsg::ChooseChannel,
                },
                gtk::Button {
                    set_hexpand: true,
                    set_halign: gtk::Align::End,
                    add_css_class: "flat",
                    #[watch]
                    set_visible: model.channel.is_some(),
                    #[watch]
                    set_sensitive: model.signed_in || model.can_sign_in,
                    #[watch]
                    set_label: if model.signed_in {
                        "Cerrar sesión"
                    } else {
                        "Iniciar sesión con Twitch"
                    },
                    #[watch]
                    set_tooltip_text: Some(if model.signed_in {
                        "Cierra la sesión del chat y borra lo que guardó"
                    } else {
                        "Trae tu canal y tu stream key, y deja el chat listo para escribir"
                    }),
                    connect_clicked => ChatMsg::Session,
                },
            },
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Chat {
            link: link.clone(),
            channel: None,
            shown: None,
            failed: false,
            signed_in: false,
            can_sign_in: false,
            activation: None,
            viewer: None,
            viewer_box: gtk::Box::default(),
        };
        let viewer_box = &model.viewer_box;
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), ChatMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: ChatMsg, sender: ComponentSender<Self>, _: &Self::Root) {
        match msg {
            ChatMsg::Snapshot(s) => {
                self.channel = s.chat_channel.clone();
                let changed = self.channel != self.shown;
                if changed {
                    self.show(&sender);
                }
                self.can_sign_in = s.twitch.available;
                // Si el canal acaba de cambiar, el chat ya se está cargando con la sesión nueva.
                self.sync_activation(&s.twitch.connection, !changed, &sender);
            }
            ChatMsg::Reload => {
                self.failed = false;
                match &self.viewer {
                    Some(viewer) if self.shown.is_some() => viewer.reload(),
                    _ => self.show(&sender),
                }
            }
            ChatMsg::ChooseChannel => {
                let _ = sender.output(ChatOut::ChooseChannel);
            }
            ChatMsg::Session => {
                if self.signed_in {
                    if let Some(viewer) = &self.viewer {
                        viewer.sign_out();
                    }
                } else {
                    self.link.send(Command::ConnectTwitch);
                }
            }
            ChatMsg::Viewer(ViewerEvent::Failed) => self.failed = true,
            ChatMsg::Viewer(ViewerEvent::SignedIn(on)) => self.signed_in = on,
            ChatMsg::Viewer(ViewerEvent::LoginRequested) => {
                self.link.send(Command::ConnectTwitch);
            }
            // Cerrar la página abandona la conexión, para que Ajustes no se quede esperando.
            ChatMsg::Viewer(ViewerEvent::ActivationClosed) => {
                if self.activation.take().is_some() {
                    self.link.send(Command::CancelTwitch);
                }
            }
        }
    }

    fn post_view() {
        let page = match (&model.channel, model.failed) {
            (None, _) => "empty",
            (Some(_), true) => "failed",
            (Some(_), false) => "viewer",
        };
        stack.set_visible_child_name(page);
    }
}

impl Chat {
    /// Muestra el canal actual, creando el visor si aún no existe; sin canal, lo vacía.
    fn show(&mut self, sender: &ComponentSender<Self>) {
        self.failed = false;
        self.shown = self.channel.clone();
        match self.channel.clone() {
            Some(channel) => self.viewer(sender).show(&channel),
            None => {
                if let Some(viewer) = &self.viewer {
                    viewer.clear();
                }
            }
        }
    }

    /// El visor, que se crea la primera vez que hace falta.
    fn viewer(&mut self, sender: &ComponentSender<Self>) -> &dyn Viewer {
        let viewer = self.viewer.get_or_insert_with(|| {
            let input = sender.input_sender().clone();
            let viewer = new_viewer(move |e| {
                let _ = input.send(ChatMsg::Viewer(e));
            });
            self.viewer_box.append(viewer.widget());
            viewer
        });
        &**viewer
    }

    /// Abre la página de activación mientras el núcleo espera la autorización y la cierra cuando
    /// la conexión termina; con `reload`, recarga entonces el chat para que tome la sesión.
    fn sync_activation(
        &mut self,
        connection: &TwitchConnection,
        reload: bool,
        sender: &ComponentSender<Self>,
    ) {
        match connection {
            TwitchConnection::Waiting {
                user_code,
                verification_uri,
            } => {
                if self.activation.as_deref() != Some(verification_uri.as_str()) {
                    self.activation = Some(verification_uri.clone());
                    self.viewer(sender)
                        .open_activation(verification_uri, user_code);
                }
            }
            TwitchConnection::Requesting => {}
            TwitchConnection::Idle => {
                if self.activation.take().is_some()
                    && let Some(viewer) = &self.viewer
                {
                    viewer.close_activation();
                    if reload && self.shown.is_some() {
                        viewer.reload();
                    }
                }
            }
        }
    }
}
