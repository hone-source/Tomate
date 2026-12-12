//! Página Chat: el canal cuyo chat muestra el panel de la derecha. El núcleo lo normaliza al
//! aplicarlo, y el campo refleja lo que aceptó.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{Command, Snapshot};

use super::SettingsPage;
use crate::core_link::CoreLink;

#[derive(Debug)]
pub enum ChatPageMsg {
    Snapshot(Arc<Snapshot>),
    Edited(String),
    Apply,
}

pub struct ChatPage {
    link: Rc<CoreLink>,
    /// Canal del chat según el núcleo, y texto del campo mientras se edita.
    channel: Option<String>,
    text: String,
    /// Texto que poner en el campo en la próxima actualización de la vista: el del núcleo cuando
    /// cambia o tras aplicar (así un canal rechazado vuelve atrás).
    reset: Cell<Option<String>>,
}

/// La salida es la página de Ajustes a la que llevar (la de la cuenta de Twitch).
#[relm4::component(pub)]
impl SimpleComponent for ChatPage {
    type Init = Rc<CoreLink>;
    type Input = ChatPageMsg;
    type Output = SettingsPage;

    view! {
        gtk::Box {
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
                #[name = "entry"]
                attach[1, 0, 1, 1] = &gtk::Entry {
                    set_hexpand: true,
                    set_placeholder_text: Some("Nombre del canal, como en twitch.tv/nombre"),
                    connect_changed[sender] => move |e| {
                        let _ = sender.input_sender().send(ChatPageMsg::Edited(e.text().into()));
                    },
                    connect_activate => ChatPageMsg::Apply,
                },
                attach[2, 0, 1, 1] = &gtk::Button {
                    set_label: "Aplicar",
                    connect_clicked => ChatPageMsg::Apply,
                },
            },
            gtk::Button {
                set_label: "Rellenar desde tu cuenta de Twitch…",
                set_halign: gtk::Align::Start,
                add_css_class: "flat",
                connect_clicked[sender] => move |_| {
                    let _ = sender.output(SettingsPage::Twitch);
                },
            },
            gtk::Label {
                set_label: "Al iniciar sesión con tu cuenta de Twitch, el chat queda listo para escribir.",
                set_xalign: 0.0,
                set_wrap: true,
                add_css_class: "caption",
                add_css_class: "dim-label",
            },
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = ChatPage {
            link: link.clone(),
            channel: None,
            text: String::new(),
            reset: Cell::new(None),
        };
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), ChatPageMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: ChatPageMsg, _: ComponentSender<Self>) {
        match msg {
            ChatPageMsg::Snapshot(s) => self.sync(&s),
            ChatPageMsg::Edited(text) => self.text = text,
            ChatPageMsg::Apply => {
                let text = self.text.trim();
                if Some(text) != self.channel.as_deref() {
                    let channel = (!text.is_empty()).then(|| text.to_string());
                    self.link.send(Command::SetChatChannel(channel));
                }
                // Refleja lo que el núcleo aceptó, ya normalizado, o vuelve a su valor.
                let s = self.link.snapshot();
                self.sync(&s);
                self.reset
                    .set(Some(self.channel.clone().unwrap_or_default()));
            }
        }
    }

    fn post_view() {
        if let Some(text) = model.reset.take() {
            entry.set_text(&text);
        }
    }
}

impl ChatPage {
    fn sync(&mut self, s: &Snapshot) {
        if s.chat_channel != self.channel {
            self.channel = s.chat_channel.clone();
            self.reset
                .set(Some(self.channel.clone().unwrap_or_default()));
        }
    }
}
