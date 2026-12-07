//! Panel de escenas. Sin modo estudio: elegir una escena la pone en programa. Por ahora el cambio
//! es siempre un corte: el motor aún no hace transiciones. El «+» pide el nombre de la escena en
//! un diálogo antes de crearla; el mismo diálogo sirve para renombrar la escena en programa, que
//! también se puede subir o bajar en la lista.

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
    /// Abre el diálogo para renombrar la escena en programa.
    Rename,
    DialogClosed,
    Remove,
    /// Sube (hacia el principio de la lista) o baja la escena en programa.
    Move {
        up: bool,
    },
}

pub struct Scenes {
    link: Rc<CoreLink>,
    rows: FactoryVecDeque<SceneRow>,
    /// (id, nombre) de las filas actuales: si cambia, se reconstruyen.
    keys: Vec<(Id, String)>,
    removable: bool,
    /// La escena en programa puede subir o bajar.
    can_up: bool,
    can_down: bool,
    dialog: Option<Controller<SceneName>>,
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
                gtk::Button {
                    set_icon_name: "document-edit-symbolic",
                    set_tooltip_text: Some("Renombrar la escena en programa"),
                    add_css_class: "flat",
                    connect_clicked => ScenesMsg::Rename,
                },
                gtk::Button {
                    set_icon_name: "go-up-symbolic",
                    set_tooltip_text: Some("Subir"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.can_up,
                    connect_clicked => ScenesMsg::Move { up: true },
                },
                gtk::Button {
                    set_icon_name: "go-down-symbolic",
                    set_tooltip_text: Some("Bajar"),
                    add_css_class: "flat",
                    #[watch]
                    set_sensitive: model.can_down,
                    connect_clicked => ScenesMsg::Move { up: false },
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
            can_up: false,
            can_down: false,
            dialog: None,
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
            ScenesMsg::Add => self.open_dialog(SceneNameMode::New, &sender, root),
            ScenesMsg::Rename => {
                let s = self.link.snapshot();
                if let Some(sc) = s.scenes.iter().find(|sc| sc.id == s.program) {
                    let mode = SceneNameMode::Rename {
                        id: sc.id.clone(),
                        name: sc.name.clone(),
                    };
                    self.open_dialog(mode, &sender, root);
                }
            }
            ScenesMsg::DialogClosed => self.dialog = None,
            ScenesMsg::Remove => {
                let program = self.link.snapshot().program.clone();
                self.link.send(Command::RemoveScene(program));
            }
            ScenesMsg::Move { up } => {
                let id = self.link.snapshot().program.clone();
                self.link.send(Command::MoveScene { id, up });
            }
        }
    }
}

impl Scenes {
    /// Abre el diálogo del nombre, salvo que ya haya uno abierto: entonces lo trae al frente.
    fn open_dialog(
        &mut self,
        mode: SceneNameMode,
        sender: &ComponentSender<Self>,
        root: &gtk::Box,
    ) {
        if let Some(dialog) = &self.dialog {
            dialog.widget().present();
            return;
        }
        let Some(parent) = root.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = SceneName::builder()
            .launch(SceneNameInit {
                link: self.link.clone(),
                parent,
                mode,
            })
            .forward(sender.input_sender(), |_| ScenesMsg::DialogClosed);
        self.dialog = Some(dialog);
    }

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
        let program = s.scenes.iter().position(|sc| sc.id == s.program);
        if let Some(i) = program
            && let Some(row) = list.row_at_index(i as i32)
            && !row.is_selected()
        {
            list.select_row(Some(&row));
        }
        self.removable = s.scenes.len() > 1;
        self.can_up = program.is_some_and(|i| i > 0);
        self.can_down = program.is_some_and(|i| i + 1 < s.scenes.len());
    }
}

pub struct SceneNameInit {
    pub link: Rc<CoreLink>,
    pub parent: gtk::Window,
    pub mode: SceneNameMode,
}

/// Qué hace el diálogo del nombre: crear una escena o renombrar una existente.
#[derive(Debug)]
pub enum SceneNameMode {
    New,
    Rename { id: Id, name: String },
}

#[derive(Debug)]
pub enum SceneNameMsg {
    Accept,
    Cancel,
}

#[derive(Debug)]
pub enum SceneNameOut {
    Closed,
}

/// Diálogo modal que pide el nombre de una escena, nueva o existente. El cambio solo se aplica al
/// pulsar el botón principal; si el núcleo rechaza el nombre, el aviso sale como toast y el
/// diálogo sigue abierto.
pub struct SceneName {
    link: Rc<CoreLink>,
    mode: SceneNameMode,
    name: gtk::Entry,
}

impl Component for SceneName {
    type CommandOutput = ();
    type Input = SceneNameMsg;
    type Output = SceneNameOut;
    type Init = SceneNameInit;
    type Root = gtk::Window;
    type Widgets = ();

    fn init_root() -> Self::Root {
        gtk::Window::builder()
            .modal(true)
            .default_width(360)
            .resizable(false)
            .build()
    }

    fn init(
        init: SceneNameInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let SceneNameInit { link, parent, mode } = init;
        root.set_transient_for(Some(&parent));
        root.connect_close_request({
            let sender = sender.clone();
            move |_| {
                let _ = sender.output(SceneNameOut::Closed);
                glib::Propagation::Proceed
            }
        });
        let (title, current, accept_label) = match &mode {
            SceneNameMode::New => ("Escena nueva".to_string(), "", "Añadir"),
            SceneNameMode::Rename { name, .. } => {
                (format!("Renombrar «{name}»"), name.as_str(), "Renombrar")
            }
        };
        root.set_title(Some(&title));

        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.add_css_class("dialog-content");
        let grid = form();
        let name = gtk::Entry::builder()
            .text(current)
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
        let accept = gtk::Button::with_label(accept_label);
        accept.add_css_class("suggested-action");
        accept.set_sensitive(!current.trim().is_empty());
        name.connect_changed({
            let accept = accept.clone();
            move |e| accept.set_sensitive(!e.text().trim().is_empty())
        });
        cancel.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(SceneNameMsg::Cancel)
        });
        accept.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(SceneNameMsg::Accept)
        });
        buttons.append(&cancel);
        buttons.append(&accept);
        content.append(&buttons);
        root.set_child(Some(&content));
        root.set_default_widget(Some(&accept));
        root.present();
        // Al renombrar, el nombre actual queda seleccionado: escribir lo reemplaza.
        name.grab_focus();

        let model = SceneName { link, mode, name };
        ComponentParts { model, widgets: () }
    }

    fn update(&mut self, msg: SceneNameMsg, _: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            SceneNameMsg::Accept => {
                let name = self.name.text().trim().to_string();
                if name.is_empty() {
                    return;
                }
                let cmd = match &self.mode {
                    SceneNameMode::New => Command::AddScene { name },
                    SceneNameMode::Rename { id, .. } => Command::RenameScene {
                        id: id.clone(),
                        name,
                    },
                };
                if self.link.send(cmd) {
                    root.close();
                }
            }
            SceneNameMsg::Cancel => root.close(),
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
                set_label: if self.live { "en vivo" } else { "en espera" },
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
