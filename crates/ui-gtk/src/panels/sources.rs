//! Fuentes de la escena en programa. Las fuentes son globales: una misma fuente puede estar en
//! varias escenas (regla 14) y la ventana del botón «+» permite añadir una que ya existe.

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Activity, Command, Id, Snapshot, Source};

use super::add_source::{AddSource, AddSourceInit, AddSourceOut};
use super::properties::{Properties, PropertiesInit};
use crate::core_link::CoreLink;
use crate::labels;

#[derive(Debug)]
pub enum SourcesMsg {
    Snapshot(Arc<Snapshot>),
    /// El usuario ha seleccionado una fila (o ninguna).
    Selected(Option<usize>),
    /// Selección hecha en otro sitio (la vista previa); no se devuelve como salida.
    Select(Option<Id>),
    Remove,
    Move {
        up: bool,
    },
    /// Abre la ventana para añadir una fuente.
    Add,
    AddClosed,
    /// Abre las propiedades de una fuente.
    Properties(Id),
    PropertiesClosed,
}

#[derive(Debug)]
pub enum SourcesOut {
    /// Ha cambiado la fuente seleccionada, por el usuario o porque dejó de estar en la escena.
    Selected(Option<Id>),
}

pub struct Sources {
    link: Rc<CoreLink>,
    rows: FactoryVecDeque<SourceRow>,
    /// Lo que obliga a reconstruir cada fila si cambia.
    keys: Vec<String>,
    /// Escena en programa: la que se edita.
    scene: Id,
    selected: Option<Id>,
    add: Option<Controller<AddSource>>,
    properties: Option<Controller<Properties>>,
}

#[relm4::component(pub)]
impl Component for Sources {
    type Init = Rc<CoreLink>;
    type Input = SourcesMsg;
    type Output = SourcesOut;
    type CommandOutput = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_size_request: (260, -1),
            add_css_class: "dock",

            gtk::Label {
                set_label: "Fuentes de la escena",
                set_xalign: 0.0,
                add_css_class: "dock-title",
            },
            gtk::ScrolledWindow {
                set_hscrollbar_policy: gtk::PolicyType::Never,
                set_vexpand: true,

                #[local_ref]
                list -> gtk::ListBox {
                    add_css_class: "dock-list",
                    connect_row_selected[sender] => move |_, row| {
                        let _ = sender.input_sender().send(SourcesMsg::Selected(row.map(|r| r.index() as usize)));
                    },
                },
            },
            gtk::Box {
                add_css_class: "dock-footer",

                gtk::Button {
                    set_icon_name: "list-add-symbolic",
                    set_tooltip_text: Some("Añadir fuente"),
                    add_css_class: "flat",
                    connect_clicked => SourcesMsg::Add,
                },
                gtk::Button {
                    set_icon_name: "list-remove-symbolic",
                    set_tooltip_text: Some("Quitar de la escena"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.selected.is_some(),
                    connect_clicked => SourcesMsg::Remove,
                },
                gtk::Button {
                    set_icon_name: "go-up-symbolic",
                    set_tooltip_text: Some("Subir"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.selected.is_some(),
                    connect_clicked => SourcesMsg::Move { up: true },
                },
                gtk::Button {
                    set_icon_name: "go-down-symbolic",
                    set_tooltip_text: Some("Bajar"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.selected.is_some(),
                    connect_clicked => SourcesMsg::Move { up: false },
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
            .forward(sender.input_sender(), |out| match out {
                RowOut::Properties(id) => SourcesMsg::Properties(id),
            });
        let model = Sources {
            link: link.clone(),
            rows,
            keys: Vec::new(),
            scene: Id::new(),
            selected: None,
            add: None,
            properties: None,
        };
        let list = model.rows.widget();
        let widgets = view_output!();
        link.subscribe(sender.input_sender(), SourcesMsg::Snapshot);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: SourcesMsg, sender: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            SourcesMsg::Snapshot(s) => {
                let before = self.selected.clone();
                self.sync(&s);
                // La fuente seleccionada ya no está en la escena en programa.
                if self.selected != before {
                    let _ = sender.output(SourcesOut::Selected(self.selected.clone()));
                }
            }
            SourcesMsg::Selected(i) => {
                let id = i.and_then(|i| self.rows.get(i)).map(|r| r.id.clone());
                // Solo un cambio real sale: así no rebota la selección que llega de fuera.
                if id != self.selected {
                    self.selected = id.clone();
                    let _ = sender.output(SourcesOut::Selected(id));
                }
            }
            SourcesMsg::Select(id) => {
                let list = self.rows.widget();
                match id
                    .as_ref()
                    .and_then(|id| self.rows.iter().position(|r| &r.id == id))
                {
                    Some(i) => {
                        self.selected = id;
                        if let Some(row) = list.row_at_index(i as i32) {
                            list.select_row(Some(&row));
                        }
                    }
                    None => {
                        self.selected = None;
                        list.unselect_all();
                    }
                }
            }
            SourcesMsg::Remove => {
                if let Some(source) = self.selected.clone() {
                    self.link.send(Command::RemoveItem {
                        scene: self.scene.clone(),
                        source,
                    });
                }
            }
            SourcesMsg::Move { up } => {
                if let Some(source) = self.selected.clone() {
                    self.link.send(Command::MoveItem {
                        scene: self.scene.clone(),
                        source,
                        up,
                    });
                }
            }
            SourcesMsg::Add => {
                let Some(parent) = root.root().and_downcast::<gtk::Window>() else {
                    return;
                };
                let add = AddSource::builder()
                    .launch(AddSourceInit {
                        link: self.link.clone(),
                        parent,
                    })
                    .forward(sender.input_sender(), |out| match out {
                        AddSourceOut::OpenProperties(id) => SourcesMsg::Properties(id),
                        AddSourceOut::Closed => SourcesMsg::AddClosed,
                    });
                self.add = Some(add);
            }
            SourcesMsg::AddClosed => self.add = None,
            SourcesMsg::Properties(id) => {
                let Some(parent) = root.root().and_downcast::<gtk::Window>() else {
                    return;
                };
                let props = Properties::builder()
                    .launch(PropertiesInit {
                        link: self.link.clone(),
                        source: id,
                        parent,
                    })
                    .forward(sender.input_sender(), |_| SourcesMsg::PropertiesClosed);
                self.properties = Some(props);
            }
            SourcesMsg::PropertiesClosed => self.properties = None,
        }
    }
}

impl Sources {
    fn sync(&mut self, s: &Snapshot) {
        let Some(sc) = s.program_scene() else {
            return;
        };
        self.scene = sc.id.clone();
        // De arriba abajo en el apilado: el último elemento se muestra primero.
        let items: Vec<_> = sc
            .items
            .iter()
            .rev()
            .filter_map(|i| s.source(&i.source).map(|src| (i, src)))
            .collect();
        let keys: Vec<String> = items
            .iter()
            .map(|(_, src)| format!("{}\n{}\n{}", src.id, src.name, subtitle(src)))
            .collect();
        {
            let mut rows = self.rows.guard();
            if keys != self.keys {
                rows.clear();
                for (_, src) in &items {
                    rows.push_back(RowInit {
                        link: self.link.clone(),
                        scene: sc.id.clone(),
                        source: (*src).clone(),
                    });
                }
                self.keys = keys;
            }
            for (i, (item, _)) in items.iter().enumerate() {
                if let Some(row) = rows.get_mut(i) {
                    row.visible = item.visible;
                }
            }
        }
        // Mantiene la selección si la fuente sigue en la escena.
        let list = self.rows.widget();
        match self
            .selected
            .as_ref()
            .and_then(|id| self.rows.iter().position(|r| &r.id == id))
        {
            Some(i) => {
                if let Some(row) = list.row_at_index(i as i32)
                    && !row.is_selected()
                {
                    list.select_row(Some(&row));
                }
            }
            None => {
                self.selected = None;
                list.unselect_all();
            }
        }
    }
}

fn subtitle(src: &Source) -> String {
    let mut parts = vec![
        labels::source_kind(&src.kind).to_string(),
        labels::source_detail(&src.kind),
    ];
    if src.activity != Activity::Always {
        parts.push(labels::activity(src.activity).to_lowercase());
    }
    if let Some(status) = &src.status {
        parts.push(status.clone());
    }
    parts.join(" · ")
}

pub struct RowInit {
    link: Rc<CoreLink>,
    scene: Id,
    source: Source,
}

#[derive(Debug)]
pub enum RowMsg {
    SetVisible(bool),
}

#[derive(Debug)]
pub enum RowOut {
    Properties(Id),
}

pub struct SourceRow {
    link: Rc<CoreLink>,
    scene: Id,
    id: Id,
    name: String,
    icon: &'static str,
    subtitle: String,
    visible: bool,
}

#[relm4::factory(pub)]
impl FactoryComponent for SourceRow {
    type Init = RowInit;
    type Input = RowMsg;
    type Output = RowOut;
    type CommandOutput = ();
    type ParentWidget = gtk::ListBox;

    view! {
        gtk::Box {
            set_spacing: 6,

            gtk::Image {
                set_icon_name: Some(self.icon),
            },
            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_hexpand: true,
                #[watch]
                set_opacity: if self.visible { 1.0 } else { 0.5 },

                gtk::Label {
                    set_label: &self.name,
                    set_xalign: 0.0,
                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                },
                gtk::Label {
                    set_label: &self.subtitle,
                    set_xalign: 0.0,
                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                },
            },
            gtk::ToggleButton {
                set_tooltip_text: Some("Visible"),
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                #[watch]
                #[block_signal(toggled)]
                set_active: self.visible,
                #[watch]
                set_icon_name: if self.visible {
                    "view-reveal-symbolic"
                } else {
                    "view-conceal-symbolic"
                },
                connect_toggled[sender] => move |b| {
                    let _ = sender.input_sender().send(RowMsg::SetVisible(b.is_active()));
                } @toggled,
            },
            gtk::Button {
                set_icon_name: "emblem-system-symbolic",
                set_tooltip_text: Some("Propiedades"),
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                connect_clicked[sender, id = self.id.clone()] => move |_| {
                    let _ = sender.output(RowOut::Properties(id.clone()));
                },
            },
        }
    }

    fn init_model(init: RowInit, _: &DynamicIndex, _: FactorySender<Self>) -> Self {
        let src = init.source;
        SourceRow {
            link: init.link,
            scene: init.scene,
            icon: labels::source_icon(&src.kind),
            subtitle: subtitle(&src),
            id: src.id,
            name: src.name,
            visible: true,
        }
    }

    fn update(&mut self, msg: RowMsg, _: FactorySender<Self>) {
        match msg {
            RowMsg::SetVisible(visible) if visible != self.visible => {
                self.visible = visible;
                self.link.send(Command::SetItemVisible {
                    scene: self.scene.clone(),
                    source: self.id.clone(),
                    visible,
                });
            }
            RowMsg::SetVisible(_) => {}
        }
    }
}
