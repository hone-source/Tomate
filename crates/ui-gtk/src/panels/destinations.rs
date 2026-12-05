//! Destinos (multistreaming): estado de cada salida e interruptor propio. Cada destino es una
//! salida independiente (regla 12) y los de perfil idéntico comparten codificación (regla 13).

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Command, DestState, Destination, Id, Snapshot};

use crate::core_link::CoreLink;
use crate::labels;

#[derive(Debug)]
pub enum DestinationsMsg {
    Snapshot(Arc<Snapshot>),
}

#[derive(Debug)]
pub enum DestinationsOut {
    /// Abrir los ajustes en la página de destinos.
    Manage,
}

pub struct Destinations {
    link: Rc<CoreLink>,
    rows: FactoryVecDeque<DestRow>,
    ids: Vec<Id>,
}

#[relm4::component(pub)]
impl SimpleComponent for Destinations {
    type Init = Rc<CoreLink>;
    type Input = DestinationsMsg;
    type Output = DestinationsOut;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_size_request: (380, -1),
            set_hexpand: true,
            add_css_class: "dock",

            gtk::Label {
                set_label: "Destinos",
                set_xalign: 0.0,
                add_css_class: "dock-title",
            },
            gtk::ScrolledWindow {
                set_hscrollbar_policy: gtk::PolicyType::Never,
                set_vexpand: true,

                #[local_ref]
                list -> gtk::ListBox {
                    add_css_class: "dock-list",
                    set_selection_mode: gtk::SelectionMode::None,
                    set_show_separators: true,
                },
            },
            gtk::Box {
                add_css_class: "dock-footer",

                gtk::Button {
                    set_label: "Gestionar destinos…",
                    set_tooltip_text: Some("URL, perfil y stream key de cada destino"),
                    add_css_class: "flat",
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(DestinationsOut::Manage);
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
        let rows = FactoryVecDeque::builder()
            .launch(gtk::ListBox::default())
            .detach();
        link.subscribe(sender.input_sender(), DestinationsMsg::Snapshot);
        let model = Destinations {
            link,
            rows,
            ids: Vec::new(),
        };
        let list = model.rows.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: DestinationsMsg, _: ComponentSender<Self>) {
        let DestinationsMsg::Snapshot(s) = msg;
        let ids: Vec<Id> = s.destinations.iter().map(|d| d.id.clone()).collect();
        let mut rows = self.rows.guard();
        if ids != self.ids {
            rows.clear();
            for id in &ids {
                rows.push_back((self.link.clone(), id.clone()));
            }
            self.ids = ids;
        }
        for (i, d) in s.destinations.iter().enumerate() {
            if let Some(row) = rows.get_mut(i) {
                row.name = d.name.clone();
                row.subtitle = subtitle(&s, d);
                row.state = d.state.clone();
                row.enabled = d.enabled;
            }
        }
    }
}

#[derive(Debug)]
pub enum RowMsg {
    SetEnabled(bool),
}

pub struct DestRow {
    link: Rc<CoreLink>,
    id: Id,
    name: String,
    subtitle: String,
    state: DestState,
    enabled: bool,
}

#[relm4::factory(pub)]
impl FactoryComponent for DestRow {
    type Init = (Rc<CoreLink>, Id);
    type Input = RowMsg;
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = gtk::ListBox;

    view! {
        gtk::Box {
            set_spacing: 8,
            add_css_class: "dest-row",

            gtk::Image {
                set_icon_name: Some("network-transmit-symbolic"),
                set_valign: gtk::Align::Start,
            },
            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_hexpand: true,

                gtk::Label {
                    set_xalign: 0.0,
                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                    #[watch]
                    set_label: &self.name,
                },
                gtk::Label {
                    set_xalign: 0.0,
                    set_wrap: true,
                    set_wrap_mode: gtk::pango::WrapMode::WordChar,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    #[watch]
                    set_label: &self.subtitle,
                },
            },
            gtk::Label {
                set_valign: gtk::Align::Center,
                #[watch]
                set_label: labels::dest_state(&self.state),
                #[watch]
                set_css_classes: &["pill", labels::dest_state_css(&self.state)],
            },
            gtk::Switch {
                set_valign: gtk::Align::Center,
                set_tooltip_text: Some("Transmitir a este destino"),
                #[watch]
                #[block_signal(switched)]
                set_active: self.enabled,
                connect_active_notify[sender] => move |sw| {
                    let _ = sender.input_sender().send(RowMsg::SetEnabled(sw.is_active()));
                } @switched,
            },
        }
    }

    fn init_model(
        (link, id): (Rc<CoreLink>, Id),
        _: &DynamicIndex,
        _: FactorySender<Self>,
    ) -> Self {
        DestRow {
            link,
            id,
            name: String::new(),
            subtitle: String::new(),
            state: DestState::Stopped,
            enabled: false,
        }
    }

    fn update(&mut self, msg: RowMsg, _: FactorySender<Self>) {
        let RowMsg::SetEnabled(enabled) = msg;
        if enabled != self.enabled {
            self.enabled = enabled;
            self.link.send(Command::SetDestinationEnabled {
                id: self.id.clone(),
                enabled,
            });
        }
    }
}

fn subtitle(s: &Snapshot, d: &Destination) -> String {
    let profile = s.profile(&d.profile).map_or_else(
        || "sin perfil".into(),
        |p| labels::profile_summary(p, s.canvas.fps),
    );
    let shared: Vec<String> = s
        .sharing_with(d)
        .iter()
        .map(|o| format!("«{}»", o.name))
        .collect();
    let encoding = if shared.is_empty() {
        "Codificación propia".to_string()
    } else {
        format!("Comparte codificación con {}", shared.join(", "))
    };
    let state = match &d.state {
        DestState::Stopped if !d.has_key => "Falta la stream key".to_string(),
        DestState::Stopped => "Listo para transmitir".to_string(),
        DestState::Starting => "Leyendo la stream key…".to_string(),
        DestState::Waiting { reason } => format!("Esperando: {reason}"),
        DestState::Connecting { attempt: 0 } => "Conectando…".to_string(),
        DestState::Connecting { attempt } => format!("Conectando (intento {attempt})…"),
        DestState::Live => "Transmitiendo".to_string(),
        DestState::Reconnecting {
            attempt,
            retry_in_ms,
            reason,
        } => format!(
            "Reintento {attempt} en {} s: {reason}",
            retry_in_ms.div_ceil(1000)
        ),
        DestState::Failed { reason } => format!("Error no recuperable: {reason}"),
    };
    format!("{} · {profile}\n{encoding}\n{state}", d.url)
}
