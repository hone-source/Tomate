//! Mezclador de audio: una tira por fuente con audio de la escena en programa (incluido el audio
//! de las Browser Sources). Volumen y silencio; los medidores de nivel llegarán cuando el motor
//! publique los niveles como eventos.

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Command, Id, Snapshot};

use crate::core_link::CoreLink;
use crate::widgets::db;

const MIN_DB: f64 = -60.0;
const MAX_DB: f64 = 6.0;

#[derive(Debug)]
pub enum MixerMsg {
    Snapshot(Arc<Snapshot>),
}

pub struct Mixer {
    link: Rc<CoreLink>,
    strips: FactoryVecDeque<Strip>,
    /// (id, nombre) de las tiras actuales: si cambia, se reconstruyen.
    keys: Vec<(Id, String)>,
}

#[relm4::component(pub)]
impl SimpleComponent for Mixer {
    type Init = Rc<CoreLink>;
    type Input = MixerMsg;
    type Output = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_size_request: (280, -1),
            set_hexpand: true,
            add_css_class: "dock",

            gtk::Label {
                set_label: "Mezclador de audio",
                set_xalign: 0.0,
                add_css_class: "dock-title",
            },
            gtk::ScrolledWindow {
                set_hscrollbar_policy: gtk::PolicyType::Never,
                set_vexpand: true,

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,

                    gtk::Label {
                        set_label: "La escena no tiene fuentes de audio",
                        set_margin_top: 16,
                        add_css_class: "dim-label",
                        #[watch]
                        set_visible: model.keys.is_empty(),
                    },
                    #[local_ref]
                    column -> gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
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
        let strips = FactoryVecDeque::builder()
            .launch(gtk::Box::default())
            .detach();
        link.subscribe(sender.input_sender(), MixerMsg::Snapshot);
        let model = Mixer {
            link,
            strips,
            keys: Vec::new(),
        };
        let column = model.strips.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: MixerMsg, _: ComponentSender<Self>) {
        let MixerMsg::Snapshot(s) = msg;
        let items: Vec<_> = s
            .program_scene()
            .map(|sc| {
                sc.items
                    .iter()
                    .filter_map(|i| s.source(&i.source).map(|src| (i, src)))
                    .filter(|(_, src)| src.kind.has_audio())
                    .collect()
            })
            .unwrap_or_default();
        let keys: Vec<(Id, String)> = items
            .iter()
            .map(|(_, src)| (src.id.clone(), src.name.clone()))
            .collect();
        let mut strips = self.strips.guard();
        if keys != self.keys {
            strips.clear();
            for (id, name) in &keys {
                strips.push_back((self.link.clone(), id.clone(), name.clone()));
            }
            self.keys = keys;
        }
        for (i, (item, src)) in items.iter().enumerate() {
            if let Some(st) = strips.get_mut(i) {
                st.volume_db = src.volume_db;
                st.muted = src.muted;
                st.in_scene = item.visible;
            }
        }
    }
}

#[derive(Debug)]
pub enum StripMsg {
    Volume(f64),
    Muted(bool),
}

pub struct Strip {
    link: Rc<CoreLink>,
    id: Id,
    name: String,
    volume_db: f64,
    muted: bool,
    /// Visible en la escena; una fuente oculta sigue sonando y se muestra atenuada.
    in_scene: bool,
}

#[relm4::factory(pub)]
impl FactoryComponent for Strip {
    type Init = (Rc<CoreLink>, Id, String);
    type Input = StripMsg;
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = gtk::Box;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 2,
            add_css_class: "mixer-strip",
            #[watch]
            set_opacity: if self.in_scene { 1.0 } else { 0.55 },

            gtk::Box {
                set_spacing: 6,

                gtk::Label {
                    set_label: &self.name,
                    set_xalign: 0.0,
                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                },
                gtk::Label {
                    set_label: "oculta en la escena",
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    #[watch]
                    set_visible: !self.in_scene,
                },
                gtk::Box {
                    set_hexpand: true,
                },
                gtk::Label {
                    add_css_class: "caption",
                    add_css_class: "numeric",
                    #[watch]
                    set_label: &db(self.volume_db),
                },
            },
            gtk::Box {
                set_spacing: 4,

                gtk::ToggleButton {
                    set_tooltip_text: Some("Silenciar"),
                    set_valign: gtk::Align::Center,
                    add_css_class: "flat",
                    #[watch]
                    #[block_signal(mute_toggled)]
                    set_active: self.muted,
                    #[watch]
                    set_icon_name: if self.muted {
                        "audio-volume-muted-symbolic"
                    } else {
                        "audio-volume-high-symbolic"
                    },
                    connect_toggled[sender] => move |b| {
                        let _ = sender.input_sender().send(StripMsg::Muted(b.is_active()));
                    } @mute_toggled,
                },
                gtk::Scale::with_range(gtk::Orientation::Horizontal, MIN_DB, MAX_DB, 0.5) {
                    set_draw_value: false,
                    set_hexpand: true,
                    set_tooltip_text: Some("Volumen"),
                    add_mark: (0.0, gtk::PositionType::Bottom, None),
                    #[watch]
                    #[block_signal(volume_changed)]
                    set_value: self.volume_db,
                    connect_value_changed[sender] => move |s| {
                        let _ = sender.input_sender().send(StripMsg::Volume(s.value()));
                    } @volume_changed,
                },
            },
        }
    }

    fn init_model(
        (link, id, name): (Rc<CoreLink>, Id, String),
        _: &DynamicIndex,
        _: FactorySender<Self>,
    ) -> Self {
        Strip {
            link,
            id,
            name,
            volume_db: 0.0,
            muted: false,
            in_scene: true,
        }
    }

    fn update(&mut self, msg: StripMsg, _: FactorySender<Self>) {
        match msg {
            StripMsg::Volume(db) if (db - self.volume_db).abs() > 0.01 => {
                self.volume_db = db;
                self.link.send(Command::SetVolume {
                    source: self.id.clone(),
                    db,
                });
            }
            StripMsg::Muted(muted) if muted != self.muted => {
                self.muted = muted;
                self.link.send(Command::SetMuted {
                    source: self.id.clone(),
                    muted,
                });
            }
            StripMsg::Volume(_) | StripMsg::Muted(_) => {}
        }
    }
}
