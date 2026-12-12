//! Página Codificación: lo que informó el motor al arrancar y los perfiles de codificación. Un
//! perfil que usa un destino transmitiendo se muestra bloqueado (regla 8).

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Command, Id, Profile, Snapshot};

use super::index_of;
use crate::core_link::CoreLink;
use crate::labels;

const PROFILE_RESOLUTIONS: [(u32, u32); 3] = [(854, 480), (1280, 720), (1920, 1080)];
const PROFILE_RESOLUTION_LABELS: [&str; 3] = ["854×480", "1280×720", "1920×1080"];

#[derive(Debug)]
pub enum EncodingPageMsg {
    Snapshot(Arc<Snapshot>),
}

pub struct EncodingPage {
    link: Rc<CoreLink>,
    video_path: String,
    encoders: String,
    web_alpha: String,
    profiles: FactoryVecDeque<ProfileGroup>,
    profile_ids: Vec<Id>,
}

#[relm4::component(pub)]
impl SimpleComponent for EncodingPage {
    type Init = Rc<CoreLink>;
    type Input = EncodingPageMsg;
    type Output = ();

    view! {
        gtk::ScrolledWindow {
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
        }
    }

    fn init(
        link: Rc<CoreLink>,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = EncodingPage {
            link: link.clone(),
            video_path: String::new(),
            encoders: String::new(),
            web_alpha: String::new(),
            profiles: FactoryVecDeque::builder()
                .launch(gtk::Box::default())
                .detach(),
            profile_ids: Vec::new(),
        };
        let profiles_box = model.profiles.widget();
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), EncodingPageMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: EncodingPageMsg, _: ComponentSender<Self>) {
        match msg {
            EncodingPageMsg::Snapshot(s) => self.sync(&s),
        }
    }
}

impl EncodingPage {
    fn sync(&mut self, s: &Snapshot) {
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
}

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
