//! Panel de escenas. Sin modo estudio: elegir una escena la pone en programa. Por ahora el cambio
//! es siempre un corte: el motor aún no hace transiciones.

use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Command, Id, Snapshot};

use crate::core_link::CoreLink;

#[derive(Debug)]
pub enum ScenesMsg {
    Snapshot(Arc<Snapshot>),
    Selected(Option<usize>),
    Add,
    Remove,
}

pub struct Scenes {
    link: Rc<CoreLink>,
    rows: FactoryVecDeque<SceneRow>,
    /// (id, nombre) de las filas actuales: si cambia, se reconstruyen.
    keys: Vec<(Id, String)>,
    removable: bool,
}

#[relm4::component(pub)]
impl SimpleComponent for Scenes {
    type Init = Rc<CoreLink>;
    type Input = ScenesMsg;
    type Output = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_size_request: (200, -1),
            add_css_class: "dock",

            gtk::Label {
                set_label: "Escenas",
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
                        let _ = sender.input_sender().send(ScenesMsg::Selected(row.map(|r| r.index() as usize)));
                    },
                },
            },
            gtk::Box {
                add_css_class: "dock-footer",

                gtk::Button {
                    set_icon_name: "list-add-symbolic",
                    set_tooltip_text: Some("Añadir escena"),
                    add_css_class: "flat",
                    connect_clicked => ScenesMsg::Add,
                },
                gtk::Button {
                    set_icon_name: "list-remove-symbolic",
                    set_tooltip_text: Some("Quitar la escena en programa"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.removable,
                    connect_clicked => ScenesMsg::Remove,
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
        link.subscribe(sender.input_sender(), ScenesMsg::Snapshot);
        let model = Scenes {
            link,
            rows,
            keys: Vec::new(),
            removable: false,
        };
        let list = model.rows.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: ScenesMsg, _: ComponentSender<Self>) {
        match msg {
            ScenesMsg::Snapshot(s) => self.sync(&s),
            // Seleccionar la fila desde la instantánea también llega aquí: la escena ya está en
            // programa y no se envía nada.
            ScenesMsg::Selected(Some(i)) => {
                let s = self.link.snapshot();
                if let Some(sc) = s.scenes.get(i)
                    && sc.id != s.program
                {
                    self.link.send(Command::SetProgram(sc.id.clone()));
                }
            }
            ScenesMsg::Selected(None) => {}
            ScenesMsg::Add => {
                self.link.send(Command::AddScene);
            }
            ScenesMsg::Remove => {
                let program = self.link.snapshot().program.clone();
                self.link.send(Command::RemoveScene(program));
            }
        }
    }
}

impl Scenes {
    fn sync(&mut self, s: &Snapshot) {
        let keys: Vec<(Id, String)> = s
            .scenes
            .iter()
            .map(|sc| (sc.id.clone(), sc.name.clone()))
            .collect();
        let live = s.is_live();
        {
            let mut rows = self.rows.guard();
            if keys != self.keys {
                rows.clear();
                for (_, name) in &keys {
                    rows.push_back(name.clone());
                }
                self.keys = keys;
            }
            for (i, sc) in s.scenes.iter().enumerate() {
                if let Some(row) = rows.get_mut(i) {
                    row.program = sc.id == s.program;
                    row.live = live;
                }
            }
        }
        let list = self.rows.widget();
        if let Some(i) = s.scenes.iter().position(|sc| sc.id == s.program)
            && let Some(row) = list.row_at_index(i as i32)
            && !row.is_selected()
        {
            list.select_row(Some(&row));
        }
        self.removable = s.scenes.len() > 1;
    }
}

pub struct SceneRow {
    name: String,
    program: bool,
    live: bool,
}

#[relm4::factory(pub)]
impl FactoryComponent for SceneRow {
    type Init = String;
    type Input = ();
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = gtk::ListBox;

    view! {
        gtk::Box {
            set_spacing: 6,

            gtk::Label {
                set_label: &self.name,
                set_xalign: 0.0,
                set_hexpand: true,
                set_ellipsize: gtk::pango::EllipsizeMode::End,
            },
            gtk::Label {
                set_valign: gtk::Align::Center,
                #[watch]
                set_visible: self.program,
                #[watch]
                set_label: if self.live { "en vivo" } else { "programa" },
                #[watch]
                set_css_classes: &["pill", if self.live { "on-air" } else { "program" }],
            },
        }
    }

    fn init_model(name: String, _: &DynamicIndex, _: FactorySender<Self>) -> Self {
        SceneRow {
            name,
            program: false,
            live: false,
        }
    }
}
