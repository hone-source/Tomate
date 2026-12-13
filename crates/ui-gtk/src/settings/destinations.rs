//! Página Destinos: nombre, servidor, perfil, stream key y, en los de Twitch, pista VOD de cada
//! destino. Con el destino transmitiendo, su servidor, su perfil y su pista VOD no se tocan
//! (regla 8), y la key va al núcleo en un solo sentido (regla 9).

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Command, Destination, Id, Snapshot};
use tomate_protocol::engine::Secret;

use super::{SettingsPage, index_of};
use crate::core_link::CoreLink;

#[derive(Debug)]
pub enum DestinationsPageMsg {
    Snapshot(Arc<Snapshot>),
    Add,
}

pub struct DestinationsPage {
    link: Rc<CoreLink>,
    destinations: FactoryVecDeque<DestGroup>,
    destination_ids: Vec<Id>,
}

/// La salida es la página de Ajustes a la que llevar (la de la cuenta de Twitch).
#[relm4::component(pub)]
impl SimpleComponent for DestinationsPage {
    type Init = Rc<CoreLink>;
    type Input = DestinationsPageMsg;
    type Output = SettingsPage;

    view! {
        gtk::ScrolledWindow {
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
                        connect_clicked => DestinationsPageMsg::Add,
                    },
                    gtk::Button {
                        set_label: "Rellenar desde tu cuenta de Twitch…",
                        add_css_class: "flat",
                        connect_clicked[sender] => move |_| {
                            let _ = sender.output(SettingsPage::Twitch);
                        },
                    },
                },
            },
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = DestinationsPage {
            link: link.clone(),
            destinations: FactoryVecDeque::builder()
                .launch(gtk::Box::default())
                .detach(),
            destination_ids: Vec::new(),
        };
        let destinations_box = model.destinations.widget();
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), DestinationsPageMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: DestinationsPageMsg, _: ComponentSender<Self>) {
        match msg {
            DestinationsPageMsg::Snapshot(s) => self.sync(&s),
            DestinationsPageMsg::Add => {
                self.link.send(Command::AddDestination);
            }
        }
    }
}

impl DestinationsPage {
    fn sync(&mut self, s: &Snapshot) {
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

#[derive(Debug)]
pub enum DestMsg {
    NameEdited(String),
    UrlEdited(String),
    /// Aplica nombre, URL, perfil y pista VOD, que van juntos en una orden.
    Apply,
    Profile(u32),
    Vod(bool),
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
    /// El servidor es de Twitch: se ofrece la pista VOD.
    twitch: bool,
    twitch_vod: bool,
    /// Transmitiendo: servidor, perfil y pista VOD no se tocan (regla 8).
    enabled: bool,
}

impl DestGroup {
    fn set(&mut self, d: &Destination) {
        self.name = d.name.clone();
        self.profile = index_of(&self.profile_ids, &d.profile);
        self.has_key = d.has_key;
        self.twitch = d.twitch;
        self.twitch_vod = d.twitch_vod;
        self.enabled = d.enabled;
    }

    fn refresh(&mut self) {
        let s = self.link.snapshot();
        if let Some(d) = s.destination(&self.id) {
            self.set(d);
        }
    }

    fn send_details(&mut self, profile: u32, twitch_vod: bool) {
        let Some(profile) = self.profile_ids.get(profile as usize).cloned() else {
            return;
        };
        let s = self.link.snapshot();
        let Some(d) = s.destination(&self.id) else {
            return;
        };
        let (name, url) = (self.name_text.clone(), self.url_text.trim().to_string());
        if name != d.name || url != d.url || profile != d.profile || twitch_vod != d.twitch_vod {
            self.link.send(Command::UpdateDestination {
                id: self.id.clone(),
                name,
                url,
                profile,
                twitch_vod,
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
                    "Transmitiendo: detén el destino para cambiar el servidor, el perfil o la pista VOD"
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
                attach[1, 4, 2, 1] = &gtk::CheckButton {
                    set_label: Some("Pista VOD de Twitch"),
                    set_tooltip_text: Some(
                        "Envía una segunda mezcla de audio que Twitch guarda en la VOD en vez del \
                         audio del directo",
                    ),
                    #[watch]
                    set_visible: self.twitch,
                    #[watch]
                    set_sensitive: !self.enabled,
                    #[watch]
                    #[block_signal(vod_toggled)]
                    set_active: self.twitch_vod,
                    connect_toggled[sender] => move |c| {
                        let _ = sender.input_sender().send(DestMsg::Vod(c.is_active()));
                    } @vod_toggled,
                },
                attach[1, 5, 2, 1] = &gtk::Label {
                    set_xalign: 0.0,
                    set_wrap: true,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    set_label: "La VOD se guarda sin las fuentes que marques con «Pista VOD» en \
                                sus propiedades (por ejemplo, la música)",
                    #[watch]
                    set_visible: self.twitch && self.twitch_vod,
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
            twitch: d.twitch,
            twitch_vod: d.twitch_vod,
            enabled: d.enabled,
        };
        group.set(&d);
        group
    }

    fn update(&mut self, msg: DestMsg, _: FactorySender<Self>) {
        match msg {
            DestMsg::NameEdited(text) => self.name_text = text,
            DestMsg::UrlEdited(text) => self.url_text = text,
            DestMsg::Apply => self.send_details(self.profile, self.twitch_vod),
            DestMsg::Profile(i) => self.send_details(i, self.twitch_vod),
            DestMsg::Vod(on) => self.send_details(self.profile, on),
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
