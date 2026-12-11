//! Panel del chat de Twitch, a la derecha de la ventana (regla 16): cabecera con el canal, estados
//! sin canal y con el visor caído, y botones para recargar y cambiar el canal. El chat lo muestra
//! un visor intercambiable ([`Viewer`]): hoy, el chat emergente de Twitch en WebKitGTK
//! ([`webkit`]). Una página propia o un chat nativo de GTK lo sustituirían cambiando
//! [`new_viewer`], sin tocar el panel, el núcleo ni Ajustes. El visor se crea con el primer canal,
//! así que sin canal no arranca nada; el chat nunca entra en la emisión.

mod webkit;

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::Snapshot;

use crate::core_link::CoreLink;

/// Lo que el panel necesita del visor del chat, solo de lectura.
trait Viewer {
    fn widget(&self) -> &gtk::Widget;
    /// Muestra el chat de ese canal (ya validado por el núcleo).
    fn show(&self, channel: &str);
    /// Deja de mostrar el chat y de recibir mensajes.
    fn clear(&self);
    /// Vuelve a cargar el canal actual, también después de un fallo.
    fn reload(&self);
}

/// Aviso del visor al panel.
#[derive(Debug)]
pub enum ViewerEvent {
    /// El visor dejó de funcionar (su proceso cayó o se perdió la conexión) y no se recupera
    /// solo: el panel ofrece recargar.
    Failed,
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
    Viewer(ViewerEvent),
}

#[derive(Debug)]
pub enum ChatOut {
    /// Abrir Ajustes en la página del chat.
    ChooseChannel,
}

pub struct Chat {
    channel: Option<String>,
    /// Canal que muestra ahora el visor.
    shown: Option<String>,
    failed: bool,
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
                        set_label: "Elige el canal de Twitch cuyo chat quieres ver aquí.",
                        set_wrap: true,
                        set_justify: gtk::Justification::Center,
                        add_css_class: "dim-label",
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
            },
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Chat {
            channel: None,
            shown: None,
            failed: false,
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
                if self.channel != self.shown {
                    self.show(&sender);
                }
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
            ChatMsg::Viewer(ViewerEvent::Failed) => self.failed = true,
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
        match &self.channel {
            Some(channel) => {
                let viewer = self.viewer.get_or_insert_with(|| {
                    let input = sender.input_sender().clone();
                    let viewer = new_viewer(move |e| {
                        let _ = input.send(ChatMsg::Viewer(e));
                    });
                    self.viewer_box.append(viewer.widget());
                    viewer
                });
                viewer.show(channel);
            }
            None => {
                if let Some(viewer) = &self.viewer {
                    viewer.clear();
                }
            }
        }
    }
}
