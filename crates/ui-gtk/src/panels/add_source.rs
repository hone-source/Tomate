//! Ventana del botón «+» del panel de fuentes: tipos de fuente nueva, las aplicaciones que suenan
//! (para una fuente de audio de aplicación) y las fuentes existentes que no están en la escena en
//! programa (regla 14). El archivo de una fuente de vídeo o de imagen se elige en el diálogo de
//! archivos del sistema. Una fuente nueva se nombra en un segundo paso, después de elegirla; una existente se
//! añade sin más, porque es global y renombrarla cambiaría todas sus escenas.

use std::rc::Rc;
use std::sync::Arc;

use gtk::glib;
use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{AudioApp, Command, Id, Snapshot, SourceKind};

use crate::core_link::CoreLink;
use crate::labels;
use crate::widgets::{choose_image, choose_video, field, form, note};

pub struct AddSourceInit {
    pub link: Rc<CoreLink>,
    pub parent: gtk::Window,
}

/// Listas de la ventana.
const NEW: usize = 0;
const APPS: usize = 1;
const EXISTING: usize = 2;

/// Páginas de la ventana.
const SOURCES: &str = "sources";
const APP_LIST: &str = "apps";
const NAME: &str = "name";

#[derive(Debug)]
pub enum AddSourceMsg {
    Snapshot(Arc<Snapshot>),
    /// Se pulsó la fila `row` de la lista `list`.
    Picked {
        list: usize,
        row: usize,
    },
    /// Vídeo o imagen elegidos en el diálogo de archivos.
    FileChosen(SourceKind),
    Add,
    /// Vuelve a la página anterior.
    Back,
    Cancel,
}

#[derive(Debug)]
pub enum AddSourceOut {
    /// La fuente web recién creada: se abren sus propiedades para pedir la URL.
    OpenProperties(Id),
    Closed,
}

pub struct AddSource {
    link: Rc<CoreLink>,
    stack: gtk::Stack,
    app_list: gtk::ListBox,
    /// Tipos de la lista de fuentes nuevas. Las tres filas siguientes piden un archivo de vídeo o
    /// una imagen y llevan al audio de aplicación.
    kinds: Vec<SourceKind>,
    existing: Vec<Id>,
    /// Aplicaciones de la lista de audio; se rehace cuando cambian.
    apps: Option<Vec<AudioApp>>,
    /// Aviso de que ninguna aplicación suena; sustituye a la lista vacía.
    no_apps: gtk::Label,
    /// Página del nombre: la fuente elegida y su nombre.
    chosen: (gtk::Image, gtk::Label, gtk::Label),
    name: gtk::Entry,
    add: gtk::Button,
    /// Fuente nueva elegida, a la espera del nombre.
    pending: Option<SourceKind>,
    /// Página a la que vuelve «Volver» desde la del nombre.
    back_to: &'static str,
}

impl Component for AddSource {
    type CommandOutput = ();
    type Input = AddSourceMsg;
    type Output = AddSourceOut;
    type Init = AddSourceInit;
    type Root = gtk::Window;
    type Widgets = ();

    fn init_root() -> Self::Root {
        gtk::Window::builder()
            .modal(true)
            .title("Añadir fuente")
            .default_width(380)
            .resizable(false)
            .build()
    }

    fn init(
        init: AddSourceInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let AddSourceInit { link, parent } = init;
        root.set_transient_for(Some(&parent));
        root.connect_close_request({
            let sender = sender.clone();
            move |_| {
                let _ = sender.output(AddSourceOut::Closed);
                glib::Propagation::Proceed
            }
        });
        let escape = gtk::ShortcutController::new();
        escape.add_shortcut(gtk::Shortcut::new(
            Some(gtk::KeyvalTrigger::new(
                gtk::gdk::Key::Escape,
                gtk::gdk::ModifierType::empty(),
            )),
            Some(gtk::NamedAction::new("window.close")),
        ));
        root.add_controller(escape);

        let snap = link.snapshot();
        let [new_list, app_list, existing_list] = [NEW, APPS, EXISTING].map(|i| list(i, &sender));

        // Página de fuentes: tipos nuevos y fuentes de otras escenas.
        let sources = gtk::Box::new(gtk::Orientation::Vertical, 6);
        sources.append(&heading("Fuente nueva"));
        let kinds = vec![
            SourceKind::Screen,
            SourceKind::Window,
            SourceKind::Microphone,
            SourceKind::Browser {
                url: "https://x.com/Unperson01".into(),
                width: 800,
                height: 600,
            },
        ];
        for kind in &kinds {
            new_list.append(&row(
                labels::source_icon(kind),
                labels::source_kind(kind),
                Some(description(kind)),
            ));
        }
        let files = [
            SourceKind::MediaFile {
                path: String::new(),
                looping: true,
            },
            SourceKind::Image {
                path: String::new(),
            },
        ];
        for file in &files {
            new_list.append(&row(
                labels::source_icon(file),
                labels::source_kind(file),
                Some(description(file)),
            ));
        }
        let app_audio = row(
            "audio-speakers-symbolic",
            "Audio de aplicación",
            Some("El sonido de una aplicación concreta"),
        );
        if let Some(content) = app_audio.child().and_downcast::<gtk::Box>() {
            content.append(&gtk::Image::from_icon_name("go-next-symbolic"));
        }
        new_list.append(&app_audio);
        sources.append(&new_list);
        let existing = existing_elsewhere(&snap, &snap.program);
        if !existing.is_empty() {
            sources.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            sources.append(&heading("Fuente existente"));
            for (_, icon, name, detail) in &existing {
                existing_list.append(&row(icon, name, Some(detail)));
            }
            sources.append(&scrolled(&existing_list, 240));
        }

        // Página de audio de aplicación: las que suenan ahora, según el motor.
        let apps = gtk::Box::new(gtk::Orientation::Vertical, 6);
        apps.append(&top_bar("Audio de aplicación", &sender));
        let no_apps =
            note("Ninguna aplicación está emitiendo audio. Reprodúcelo en ella y aparecerá aquí.");
        apps.append(&no_apps);
        apps.append(&scrolled(&app_list, 300));

        // Página del nombre: la fuente elegida y el campo para nombrarla.
        let naming = gtk::Box::new(gtk::Orientation::Vertical, 8);
        naming.append(&top_bar("Nombre de la fuente", &sender));
        let chosen = (
            gtk::Image::new(),
            gtk::Label::builder().xalign(0.0).build(),
            gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build(),
        );
        chosen.2.add_css_class("caption");
        chosen.2.add_css_class("dim-label");
        let summary = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        summary.set_margin_start(6);
        summary.append(&chosen.0);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
        text.append(&chosen.1);
        text.append(&chosen.2);
        summary.append(&text);
        naming.append(&summary);
        let name = gtk::Entry::builder()
            .hexpand(true)
            .activates_default(true)
            .build();
        let name_form = form();
        field(&name_form, 0, "Nombre", &name);
        naming.append(&name_form);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .vhomogeneous(false)
            .interpolate_size(true)
            .build();
        stack.add_named(&sources, Some(SOURCES));
        stack.add_named(&apps, Some(APP_LIST));
        stack.add_named(&naming, Some(NAME));

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        buttons.set_margin_top(6);
        let cancel = gtk::Button::with_label("Cancelar");
        let add = gtk::Button::with_label("Añadir");
        add.add_css_class("suggested-action");
        add.set_visible(false);
        cancel.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(AddSourceMsg::Cancel)
        });
        add.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(AddSourceMsg::Add)
        });
        buttons.append(&cancel);
        buttons.append(&add);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.add_css_class("dialog-content");
        content.append(&stack);
        content.append(&buttons);
        root.set_child(Some(&content));
        root.set_default_widget(Some(&add));
        root.present();

        let model = AddSource {
            link: link.clone(),
            stack,
            app_list,
            kinds,
            existing: existing.into_iter().map(|(id, ..)| id).collect(),
            apps: None,
            no_apps,
            chosen,
            name,
            add,
            pending: None,
            back_to: SOURCES,
        };
        link.subscribe(sender.input_sender(), AddSourceMsg::Snapshot);
        ComponentParts { model, widgets: () }
    }

    fn update(&mut self, msg: AddSourceMsg, sender: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            AddSourceMsg::Snapshot(s) => self.sync_apps(&s.audio_apps),
            AddSourceMsg::Picked { list, row } => match list {
                NEW => match row.checked_sub(self.kinds.len()) {
                    None => self.ask_name(self.kinds[row].clone(), SOURCES),
                    // «Archivo de vídeo» e «Imagen»: el nombre se pide cuando se elige el archivo.
                    // Un vídeo se repite en bucle por defecto: uno de fondo es el caso más común.
                    Some(0) => {
                        let sender = sender.clone();
                        choose_video(root, move |path| {
                            let kind = SourceKind::MediaFile {
                                path,
                                looping: true,
                            };
                            sender.input(AddSourceMsg::FileChosen(kind));
                        });
                    }
                    Some(1) => {
                        let sender = sender.clone();
                        choose_image(root, move |path| {
                            sender.input(AddSourceMsg::FileChosen(SourceKind::Image { path }));
                        });
                    }
                    // «Audio de aplicación ›».
                    Some(_) => self.show(APP_LIST),
                },
                APPS => {
                    if let Some(app) = self.apps.as_ref().and_then(|a| a.get(row)).cloned() {
                        self.ask_name(SourceKind::AppAudio(app), APP_LIST);
                    }
                }
                _ => {
                    if let Some(source) = self.existing.get(row).cloned() {
                        let scene = self.link.snapshot().program.clone();
                        if self.link.send(Command::AddExisting { scene, source }) {
                            root.close();
                        }
                    }
                }
            },
            AddSourceMsg::FileChosen(kind) => self.ask_name(kind, SOURCES),
            AddSourceMsg::Add => self.add(&sender, root),
            AddSourceMsg::Back => {
                let page = if self.stack.visible_child_name().as_deref() == Some(NAME) {
                    self.pending = None;
                    self.back_to
                } else {
                    SOURCES
                };
                self.show(page);
            }
            AddSourceMsg::Cancel => root.close(),
        }
    }
}

impl AddSource {
    fn show(&self, page: &str) {
        self.stack.set_visible_child_name(page);
        self.add.set_visible(page == NAME);
    }

    /// Segundo paso de una fuente nueva: pide el nombre, con uno propuesto por el núcleo.
    fn ask_name(&mut self, kind: SourceKind, back_to: &'static str) {
        let (icon, title, detail) = &self.chosen;
        icon.set_icon_name(Some(labels::source_icon(&kind)));
        title.set_label(labels::source_kind(&kind));
        detail.set_label(&match &kind {
            SourceKind::AppAudio(app) => app.name.clone(),
            SourceKind::MediaFile { path, .. } | SourceKind::Image { path } => {
                labels::file_name(path)
            }
            _ => description(&kind).to_string(),
        });
        self.name
            .set_text(&self.link.snapshot().suggest_source_name(&kind));
        self.pending = Some(kind);
        self.back_to = back_to;
        self.show(NAME);
        self.name.grab_focus();
        self.name.select_region(0, -1);
    }

    fn add(&mut self, sender: &ComponentSender<Self>, root: &gtk::Window) {
        let Some(kind) = self.pending.clone() else {
            return;
        };
        let snap = self.link.snapshot();
        let before = snap.sources.len();
        let is_browser = matches!(kind, SourceKind::Browser { .. });
        if !self.link.send(Command::AddSource {
            scene: snap.program.clone(),
            kind,
            name: self.name.text().to_string(),
        }) {
            // El núcleo ya avisó (nombre vacío o repetido): se puede corregir aquí.
            self.name.grab_focus();
            return;
        }
        // La pantalla o la ventana aparece cuando se elige en el portal; la URL de una fuente web se pide justo
        // después de crearla.
        let snap = self.link.snapshot();
        if is_browser
            && snap.sources.len() > before
            && let Some(new) = snap.sources.last()
        {
            let _ = sender.output(AddSourceOut::OpenProperties(new.id.clone()));
        }
        root.close();
    }

    /// Rehace la lista de aplicaciones si ha cambiado.
    fn sync_apps(&mut self, apps: &[AudioApp]) {
        if self.apps.as_deref() == Some(apps) {
            return;
        }
        self.app_list.remove_all();
        for app in apps {
            let row = row("audio-speakers-symbolic", &app.name, app.binary.as_deref());
            if let Some(binary) = &app.binary {
                row.set_tooltip_text(Some(binary));
            }
            self.app_list.append(&row);
        }
        self.app_list.set_visible(!apps.is_empty());
        self.no_apps.set_visible(apps.is_empty());
        self.apps = Some(apps.to_vec());
    }
}

/// Lista que responde a un clic en una fila.
fn list(index: usize, sender: &ComponentSender<AddSource>) -> gtk::ListBox {
    let l = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    l.add_css_class("dock-list");
    l.connect_row_activated({
        let sender = sender.clone();
        move |_, row| {
            sender.input(AddSourceMsg::Picked {
                list: index,
                row: row.index() as usize,
            });
        }
    });
    l
}

/// Cabecera de una página interior: «Volver» y el título.
fn top_bar(title: &str, sender: &ComponentSender<AddSource>) -> gtk::Box {
    let back = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text("Volver")
        .build();
    back.add_css_class("flat");
    back.connect_clicked({
        let sender = sender.clone();
        move |_| sender.input(AddSourceMsg::Back)
    });
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    top.append(&back);
    top.append(&heading(title));
    top
}

fn description(kind: &SourceKind) -> &'static str {
    match kind {
        SourceKind::Screen => "Una pantalla completa, elegida en el portal",
        SourceKind::Window => "La ventana de una aplicación, elegida en el portal",
        SourceKind::Microphone => "Entrada de audio predeterminada",
        SourceKind::Browser { .. } => "Una página web: alertas y overlays",
        SourceKind::AppAudio(_) => "El sonido de una aplicación concreta",
        SourceKind::MediaFile { .. } => "Un vídeo del disco, en bucle o una sola vez",
        SourceKind::Image { .. } => "Una imagen fija o un GIF animado",
    }
}

/// Fuentes que no están en `scene`: id, icono, nombre y detalle.
fn existing_elsewhere(s: &Snapshot, scene: &str) -> Vec<(Id, &'static str, String, String)> {
    let here: Vec<&Id> = s
        .scenes
        .iter()
        .find(|sc| sc.id == scene)
        .map(|sc| sc.items.iter().map(|i| &i.source).collect())
        .unwrap_or_default();
    s.sources
        .iter()
        .filter(|src| !here.contains(&&src.id))
        .map(|src| {
            (
                src.id.clone(),
                labels::source_icon(&src.kind),
                src.name.clone(),
                format!(
                    "{} · {}",
                    labels::source_kind(&src.kind),
                    labels::source_detail(&src.kind)
                ),
            )
        })
        .collect()
}

fn scrolled(list: &gtk::ListBox, max_height: i32) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(max_height)
        .child(list)
        .build()
}

fn row(icon: &str, title: &str, subtitle: Option<&str>) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&gtk::Image::from_icon_name(icon));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    text.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build(),
    );
    if let Some(subtitle) = subtitle {
        let l = gtk::Label::builder()
            .label(subtitle)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        l.add_css_class("caption");
        l.add_css_class("dim-label");
        text.append(&l);
    }
    content.append(&text);
    gtk::ListBoxRow::builder().child(&content).build()
}

fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(text).xalign(0.0).build();
    l.add_css_class("caption-heading");
    l.add_css_class("dim-label");
    l
}
