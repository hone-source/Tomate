//! Panel de escenas. Sin modo estudio: elegir una escena la pone en programa. Por ahora el cambio
//! es siempre un corte: el motor aún no hace transiciones. El «+» pide el nombre de la escena en
//! un diálogo antes de crearla.

use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;
use relm4::factory::FactoryVecDeque;
use relm4::prelude::*;
use tomate_core::client::{Command, Id, Snapshot};

use crate::core_link::CoreLink;
use crate::widgets::{field, form};

#[derive(Debug)]
pub enum ScenesMsg {
    Snapshot(Arc<Snapshot>),
    Selected(Option<usize>),
    /// Abre el diálogo que pide el nombre de la escena nueva.
    Add,
    NewSceneClosed,
    Remove,
}

pub struct Scenes {
    link: Rc<CoreLink>,
    rows: FactoryVecDeque<SceneRow>,
    /// (id, nombre) de las filas actuales: si cambia, se reconstruyen.
    keys: Vec<(Id, String)>,
    removable: bool,
    new_scene: Option<Controller<NewScene>>,
}

#[relm4::component(pub)]
impl Component for Scenes {
    type Init = Rc<CoreLink>;
    type Input = ScenesMsg;
    type Output = ();
    type CommandOutput = ();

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
            new_scene: None,
        };
        let list = model.rows.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: ScenesMsg, sender: ComponentSender<Self>, root: &Self::Root) {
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
                if let Some(dialog) = &self.new_scene {
                    dialog.widget().present();
                    return;
                }
                let Some(parent) = root.root().and_downcast::<gtk::Window>() else {
                    return;
                };
                let dialog = NewScene::builder()
                    .launch(NewSceneInit {
                        link: self.link.clone(),
                        parent,
                    })
                    .forward(sender.input_sender(), |_| ScenesMsg::NewSceneClosed);
                self.new_scene = Some(dialog);
            }
            ScenesMsg::NewSceneClosed => self.new_scene = None,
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

pub struct NewSceneInit {
    pub link: Rc<CoreLink>,
    pub parent: gtk::Window,
}

#[derive(Debug)]
pub enum NewSceneMsg {
    Add,
    Cancel,
}

#[derive(Debug)]
pub enum NewSceneOut {
    Closed,
}

/// Diálogo modal que pide el nombre de una escena nueva. La escena solo se crea al pulsar
/// «Añadir»; si el núcleo rechaza el nombre, el aviso sale como toast y el diálogo sigue abierto.
pub struct NewScene {
    link: Rc<CoreLink>,
    name: gtk::Entry,
}

impl Component for NewScene {
    type CommandOutput = ();
    type Input = NewSceneMsg;
    type Output = NewSceneOut;
    type Init = NewSceneInit;
    type Root = gtk::Window;
    type Widgets = ();

    fn init_root() -> Self::Root {
        gtk::Window::builder()
            .modal(true)
            .title("Escena nueva")
            .default_width(360)
            .resizable(false)
            .build()
    }

    fn init(
        init: NewSceneInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let NewSceneInit { link, parent } = init;
        root.set_transient_for(Some(&parent));
        root.connect_close_request({
            let sender = sender.clone();
            move |_| {
                let _ = sender.output(NewSceneOut::Closed);
                glib::Propagation::Proceed
            }
        });

        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.add_css_class("dialog-content");
        let grid = form();
        let name = gtk::Entry::builder()
            .placeholder_text("Nombre de la escena")
            .activates_default(true)
            .hexpand(true)
            .build();
        field(&grid, 0, "Nombre", &name);
        content.append(&grid);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        buttons.set_margin_top(6);
        let cancel = gtk::Button::with_label("Cancelar");
        let add = gtk::Button::with_label("Añadir");
        add.add_css_class("suggested-action");
        add.set_sensitive(false);
        name.connect_changed({
            let add = add.clone();
            move |e| add.set_sensitive(!e.text().trim().is_empty())
        });
        cancel.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(NewSceneMsg::Cancel)
        });
        add.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(NewSceneMsg::Add)
        });
        buttons.append(&cancel);
        buttons.append(&add);
        content.append(&buttons);
        root.set_child(Some(&content));
        root.set_default_widget(Some(&add));
        root.present();
        name.grab_focus();

        let model = NewScene { link, name };
        ComponentParts { model, widgets: () }
    }

    fn update(&mut self, msg: NewSceneMsg, _: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            NewSceneMsg::Add => {
                let name = self.name.text().trim().to_string();
                if name.is_empty() {
                    return;
                }
                if self.link.send(Command::AddScene { name }) {
                    root.close();
                }
            }
            NewSceneMsg::Cancel => root.close(),
        }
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
