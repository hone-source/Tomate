//! Avisos breves sobre el contenido de la ventana (portal cancelado, orden rechazada, error del
//! motor…). Se muestran de uno en uno, 5 s cada uno, en el orden en que llegan.

use std::collections::VecDeque;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use relm4::prelude::*;

const SHOWN_FOR: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum ToastMsg {
    Show(String),
    /// Fin del aviso con ese número; los de avisos ya sustituidos se ignoran.
    Expire(u64),
    Dismiss,
}

pub struct Toasts {
    queue: VecDeque<String>,
    text: String,
    shown: bool,
    serial: u64,
}

impl Toasts {
    fn show_next(&mut self, sender: &ComponentSender<Self>) {
        match self.queue.pop_front() {
            Some(text) => {
                self.text = text;
                self.shown = true;
                self.serial += 1;
                let (serial, sender) = (self.serial, sender.clone());
                glib::timeout_add_local_once(SHOWN_FOR, move || {
                    sender.input(ToastMsg::Expire(serial));
                });
            }
            None => self.shown = false,
        }
    }
}

#[relm4::component(pub)]
impl SimpleComponent for Toasts {
    type Init = ();
    type Input = ToastMsg;
    type Output = ();

    view! {
        gtk::Revealer {
            set_halign: gtk::Align::Center,
            set_valign: gtk::Align::End,
            set_margin_bottom: 40,
            set_transition_type: gtk::RevealerTransitionType::Crossfade,
            #[watch]
            set_reveal_child: model.shown,
            #[watch]
            set_can_target: model.shown,

            #[wrap(Some)]
            set_child = &gtk::Box {
                add_css_class: "toast",
                set_spacing: 8,

                gtk::Label {
                    set_wrap: true,
                    set_max_width_chars: 90,
                    set_xalign: 0.0,
                    #[watch]
                    set_label: &model.text,
                },
                gtk::Button {
                    set_icon_name: "window-close-symbolic",
                    set_tooltip_text: Some("Cerrar"),
                    set_valign: gtk::Align::Center,
                    add_css_class: "flat",
                    connect_clicked => ToastMsg::Dismiss,
                },
            },
        }
    }

    fn init(_: (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = Toasts {
            queue: VecDeque::new(),
            text: String::new(),
            shown: false,
            serial: 0,
        };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: ToastMsg, sender: ComponentSender<Self>) {
        match msg {
            ToastMsg::Show(text) => {
                self.queue.push_back(text);
                if !self.shown {
                    self.show_next(&sender);
                }
            }
            ToastMsg::Expire(serial) if serial == self.serial => self.show_next(&sender),
            ToastMsg::Expire(_) => {}
            ToastMsg::Dismiss => self.show_next(&sender),
        }
    }
}
