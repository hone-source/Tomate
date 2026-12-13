//! Panel del chat de Twitch, a la derecha de la ventana (regla 16): cabecera con el canal, estado
//! con el visor caído y un botón para recargar. El chat solo se muestra con la
//! sesión iniciada y es siempre el de la cuenta con que se inicia: no se elige a mano. Sin sesión
//! no hay nada que mostrar, y el panel lo avisa a la ventana ([`ChatOut::Available`]), que lo
//! oculta junto con su botón. El chat lo muestra un visor intercambiable ([`Viewer`]): hoy, el chat
//! emergente de Twitch en WebKitGTK ([`webkit`]), en el que se escribe con su propio campo. Una
//! página propia o un chat nativo de GTK lo sustituirían cambiando [`new_viewer`], sin tocar el
//! panel, el núcleo ni Ajustes. El chat nunca entra en la emisión.
//!
//! Iniciar sesión es conectar la cuenta de Twitch (regla 17), desde Ajustes: mientras el núcleo
//! espera la autorización, el panel abre la página de activación en el visor, con su sesión,
//! aunque esté oculto, y la cierra cuando la conexión termina. Así un solo inicio de sesión trae el
//! canal y la stream key y deja el chat listo para escribir. El visor se crea con el primer canal
//! (para saber si hay sesión) o al iniciar sesión, así que sin ninguno de los dos no arranca nada,
//! y solo carga la página del chat con sesión.
//!
//! Para el usuario hay una sola sesión, y solo se cierra en Ajustes, que lo pide al panel a través
//! de la ventana ([`ChatMsg::SignOut`]): el panel borra la sesión del visor y olvida la cuenta y el
//! canal; la stream key se queda en su destino. El panel avisa a la ventana de si el visor tiene
//! sesión ([`ChatOut::SignedIn`]), para que Ajustes la muestre: el núcleo no sabe nada de ella
//! (regla 16).

mod activation;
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
    /// Cierra la sesión y borra lo que guardó. El visor avisa con [`ViewerEvent::SignedIn`] y el
    /// panel vacía entonces el chat.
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
    /// Cierra la sesión de Twitch
    SignOut,
    Viewer(ViewerEvent),
}

#[derive(Debug)]
pub enum ChatOut {
    /// Hay (o ya no hay) chat que mostrar: sesión iniciada y canal.
    Available(bool),
    /// El visor tiene (o ya no tiene) sesión de Twitch, haya canal o no.
    SignedIn(bool),
}

pub struct Chat {
    link: Rc<CoreLink>,
    channel: Option<String>,
    /// Canal que muestra ahora el visor: el del núcleo, solo con sesión.
    shown: Option<String>,
    failed: bool,
    /// El visor tiene sesión con la que escribir.
    signed_in: bool,
    /// Lo último que se avisó a la ventana con [`ChatOut::Available`].
    available: bool,
    /// Página de activación abierta en el visor.
    activation: Option<String>,
    viewer: Option<Box<dyn Viewer>>,
    /// Contenedor del visor, que se añade al crearlo.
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
                    connect_clicked => ChatMsg::Reload,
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
            available: false,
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
                // Con canal hace falta el visor para saber si hay sesión.
                if self.channel.is_some() {
                    self.viewer(&sender);
                }
                let changed = self.sync(&sender);
                // Si el chat acaba de cambiar, ya se está cargando con la sesión nueva.
                self.sync_activation(&s.twitch.connection, !changed, &sender);
            }
            ChatMsg::Reload => {
                self.failed = false;
                if let Some(viewer) = &self.viewer
                    && self.shown.is_some()
                {
                    viewer.reload();
                }
            }
            // Una sola sesión para el usuario: se abandona la conexión en curso (el visor cierra su
            // página sin avisar), se borra la sesión del visor y se olvidan la cuenta y el canal.
            ChatMsg::SignOut => {
                self.activation = None;
                self.link.send(Command::CancelTwitch);
                if let Some(viewer) = &self.viewer {
                    viewer.sign_out();
                }
                self.link.send(Command::ForgetTwitch);
            }
            ChatMsg::Viewer(ViewerEvent::Failed) => self.failed = true,
            ChatMsg::Viewer(ViewerEvent::SignedIn(on)) => {
                self.signed_in = on;
                self.sync(&sender);
                let _ = sender.output(ChatOut::SignedIn(on));
            }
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
        stack.set_visible_child_name(if model.failed { "failed" } else { "viewer" });
    }
}

impl Chat {
    /// Carga el chat del canal si hay sesión, o lo vacía si no, y avisa a la ventana cuando cambia
    /// si hay chat que mostrar. Devuelve si cambió el chat cargado.
    fn sync(&mut self, sender: &ComponentSender<Self>) -> bool {
        let wanted = self.channel.clone().filter(|_| self.signed_in);
        let changed = wanted != self.shown;
        if changed {
            self.failed = false;
            self.shown = wanted;
            // Con sesión, el visor ya existe: es quien la detecta.
            if let Some(viewer) = &self.viewer {
                match &self.shown {
                    Some(channel) => viewer.show(channel),
                    None => viewer.clear(),
                }
            }
        }
        let available = self.shown.is_some();
        if available != self.available {
            self.available = available;
            let _ = sender.output(ChatOut::Available(available));
        }
        changed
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
