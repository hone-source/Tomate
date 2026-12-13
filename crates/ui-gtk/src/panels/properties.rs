//! Propiedades de una fuente: nombre, modo de actividad, la marca «Pista VOD» de las que tienen
//! audio y lo propio de cada tipo. Los cambios se aplican al pulsar «Aplicar». Ventana modal con
//! una cuadrícula de etiquetas y controles.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use relm4::prelude::*;
use tomate_core::client::{Activity, Command, Id, SourceKind};

use crate::core_link::CoreLink;
use crate::labels;
use crate::widgets::{choose_image, choose_video, field, form, note};

pub struct PropertiesInit {
    pub link: Rc<CoreLink>,
    pub source: Id,
    pub parent: gtk::Window,
}

#[derive(Debug)]
pub enum PropertiesMsg {
    Apply,
    Cancel,
}

#[derive(Debug)]
pub enum PropertiesOut {
    Closed,
}

pub struct Properties {
    link: Rc<CoreLink>,
    id: Id,
    name: gtk::Entry,
    activity: gtk::DropDown,
    /// Marca «Pista VOD» (solo fuentes con audio) y si la fuente entraba en la VOD al abrir.
    vod: Option<(gtk::CheckButton, bool)>,
    /// Lee de los controles la parte propia del tipo de fuente.
    read_kind: Box<dyn Fn() -> SourceKind>,
}

impl Component for Properties {
    type CommandOutput = ();
    type Input = PropertiesMsg;
    type Output = PropertiesOut;
    type Init = PropertiesInit;
    type Root = gtk::Window;
    type Widgets = ();

    fn init_root() -> Self::Root {
        gtk::Window::builder()
            .modal(true)
            .default_width(460)
            .resizable(false)
            .build()
    }

    fn init(
        init: PropertiesInit,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let PropertiesInit {
            link,
            source,
            parent,
        } = init;
        root.set_transient_for(Some(&parent));
        root.connect_close_request({
            let sender = sender.clone();
            move |_| {
                let _ = sender.output(PropertiesOut::Closed);
                glib::Propagation::Proceed
            }
        });
        let snap = link.snapshot();
        let Some(src) = snap.source(&source).cloned() else {
            // La fuente ya no existe: no hay nada que mostrar.
            let _ = sender.output(PropertiesOut::Closed);
            let model = Properties {
                link,
                id: source,
                name: gtk::Entry::new(),
                activity: gtk::DropDown::from_strings(&[]),
                vod: None,
                read_kind: Box::new(|| SourceKind::Microphone),
            };
            return ComponentParts { model, widgets: () };
        };
        root.set_title(Some(&format!("Propiedades de «{}»", src.name)));

        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.add_css_class("dialog-content");
        content.append(&note(&format!(
            "{} · las fuentes son globales: los cambios afectan a todas las escenas que la usan",
            labels::source_kind(&src.kind)
        )));
        let general = form();
        let name = gtk::Entry::builder().text(&src.name).hexpand(true).build();
        field(&general, 0, "Nombre", &name);
        let activity_labels: Vec<&str> =
            Activity::ALL.iter().map(|a| labels::activity(*a)).collect();
        let activity = gtk::DropDown::from_strings(&activity_labels);
        activity.set_selected(
            Activity::ALL
                .iter()
                .position(|a| *a == src.activity)
                .unwrap_or(0) as u32,
        );
        activity.set_tooltip_text(Some("«En espera» por ahora equivale a «Siempre activa»"));
        field(&general, 1, "Actividad", &activity);
        if let Some(status) = &src.status {
            let label = gtk::Label::builder()
                .label(status)
                .xalign(0.0)
                .wrap(true)
                .build();
            field(&general, 2, "Estado", &label);
        }
        // Marcada, la fuente queda fuera de la VOD: la casilla muestra lo contrario de `in_vod`.
        let vod = src.kind.has_audio().then(|| {
            let check = gtk::CheckButton::builder()
                .label("Pista VOD")
                .active(!src.in_vod)
                .build();
            let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
            column.append(&check);
            column.append(&note(
                "Marcada, se oye en el directo pero no queda en la VOD de Twitch (para la música). \
                 Solo cuenta en los destinos con la «Pista VOD de Twitch»",
            ));
            field(&general, 3, "", &column);
            (check, src.in_vod)
        });
        content.append(&general);

        let specific = form();
        let mut description = None;
        let read_kind: Box<dyn Fn() -> SourceKind> = match &src.kind {
            SourceKind::Screen | SourceKind::Window => {
                description = Some("Siempre activa: así el portal no vuelve a pedir permiso");
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.append(
                    &gtk::Label::builder()
                        .label("Elegida en el diálogo del portal de captura")
                        .xalign(0.0)
                        .hexpand(true)
                        .build(),
                );
                let choose = gtk::Button::with_label("Elegir otra…");
                choose.connect_clicked({
                    let (link, id) = (link.clone(), src.id.clone());
                    move |_| {
                        link.send(Command::ChooseScreen(id.clone()));
                    }
                });
                row.append(&choose);
                field(&specific, 0, labels::source_kind(&src.kind), &row);
                let kind = src.kind.clone();
                Box::new(move || kind.clone())
            }
            SourceKind::Microphone => {
                let label = gtk::Label::builder()
                    .label("Entrada predeterminada de PipeWire")
                    .xalign(0.0)
                    .build();
                field(&specific, 0, "Dispositivo", &label);
                Box::new(|| SourceKind::Microphone)
            }
            SourceKind::AppAudio(current) => {
                description = Some(
                    "Captura todos los streams de la aplicación mientras suena, sin cambiar lo que \
                     oyes. Para elegir otra, ponla a sonar",
                );
                // La aplicación actual y las que suenan ahora, sin repetir.
                let mut apps = vec![current.clone()];
                for a in &snap.audio_apps {
                    if !apps.contains(a) {
                        apps.push(a.clone());
                    }
                }
                let names: Vec<String> = apps
                    .iter()
                    .map(|a| match &a.binary {
                        Some(b) if !b.eq_ignore_ascii_case(&a.name) => format!("{} ({b})", a.name),
                        _ => a.name.clone(),
                    })
                    .collect();
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                let app = gtk::DropDown::from_strings(&names);
                field(&specific, 0, "Aplicación", &app);
                Box::new(move || SourceKind::AppAudio(apps[app.selected() as usize].clone()))
            }
            SourceKind::Browser { url, width, height } => {
                description = Some(
                    "Fuera de pantalla sigue activa a frecuencia reducida para no perder alertas",
                );
                let url_entry = gtk::Entry::builder().text(url).hexpand(true).build();
                let spin = |max: f64, value: u32| {
                    let s = gtk::SpinButton::with_range(16.0, max, 10.0);
                    s.set_value(f64::from(value));
                    s.set_halign(gtk::Align::Start);
                    s
                };
                let w = spin(3840.0, *width);
                let h = spin(2160.0, *height);
                let reload = gtk::Button::builder()
                    .label("Recargar la página")
                    .halign(gtk::Align::Start)
                    .build();
                reload.connect_clicked({
                    let (link, id) = (link.clone(), src.id.clone());
                    move |_| {
                        link.send(Command::ReloadBrowser(id.clone()));
                    }
                });
                field(&specific, 0, "URL", &url_entry);
                field(&specific, 1, "Ancho", &w);
                field(&specific, 2, "Alto", &h);
                field(&specific, 3, "", &reload);
                Box::new(move || SourceKind::Browser {
                    url: url_entry.text().to_string(),
                    width: w.value() as u32,
                    height: h.value() as u32,
                })
            }
            SourceKind::MediaFile { path, looping } => {
                description = Some(
                    "«Solo si es visible» vuelve a empezar el vídeo cada vez que entra en programa",
                );
                let (row, path) = file_picker(&root, path, false);
                field(&specific, 0, "Archivo", &row);
                let repeat = gtk::CheckButton::builder()
                    .label("Repetir en bucle")
                    .active(*looping)
                    .build();
                field(&specific, 1, "", &repeat);
                Box::new(move || SourceKind::MediaFile {
                    path: path.borrow().clone(),
                    looping: repeat.is_active(),
                })
            }
            SourceKind::Image { path } => {
                description = Some("Un GIF animado se repite sin fin");
                let (row, path) = file_picker(&root, path, true);
                field(&specific, 0, "Archivo", &row);
                Box::new(move || SourceKind::Image {
                    path: path.borrow().clone(),
                })
            }
        };
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        if let Some(text) = description {
            content.append(&note(text));
        }
        content.append(&specific);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        buttons.set_margin_top(6);
        let cancel = gtk::Button::with_label("Cancelar");
        let apply = gtk::Button::with_label("Aplicar");
        apply.add_css_class("suggested-action");
        cancel.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(PropertiesMsg::Cancel)
        });
        apply.connect_clicked({
            let sender = sender.clone();
            move |_| sender.input(PropertiesMsg::Apply)
        });
        buttons.append(&cancel);
        buttons.append(&apply);
        content.append(&buttons);
        root.set_child(Some(&content));
        root.set_default_widget(Some(&apply));
        root.present();

        let model = Properties {
            link,
            id: src.id,
            name,
            activity,
            vod,
            read_kind,
        };
        ComponentParts { model, widgets: () }
    }

    fn update(&mut self, msg: PropertiesMsg, _: ComponentSender<Self>, root: &Self::Root) {
        match msg {
            PropertiesMsg::Apply => {
                let ok = self.link.send(Command::UpdateSource {
                    id: self.id.clone(),
                    name: self.name.text().to_string(),
                    activity: Activity::ALL[self.activity.selected() as usize],
                    kind: (self.read_kind)(),
                });
                if !ok {
                    return;
                }
                if let Some((check, was_in_vod)) = &self.vod {
                    let in_vod = !check.is_active();
                    if in_vod != *was_in_vod {
                        self.link.send(Command::SetInVod {
                            source: self.id.clone(),
                            in_vod,
                        });
                    }
                }
                root.close();
            }
            PropertiesMsg::Cancel => root.close(),
        }
    }
}

/// Nombre del archivo y «Elegir otro…», que abre el diálogo de imágenes o el de vídeos. Devuelve la
/// fila y la ruta, que cambia al elegir otro archivo.
fn file_picker(root: &gtk::Window, path: &str, image: bool) -> (gtk::Box, Rc<RefCell<String>>) {
    let path = Rc::new(RefCell::new(path.to_string()));
    let file = gtk::Label::builder()
        .label(labels::file_name(&path.borrow()))
        .tooltip_text(path.borrow().as_str())
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();
    let choose = gtk::Button::with_label("Elegir otro…");
    choose.connect_clicked({
        let (root, path, file) = (root.clone(), path.clone(), file.clone());
        move |_| {
            let (path, file) = (path.clone(), file.clone());
            let chosen = move |chosen: String| {
                file.set_label(&labels::file_name(&chosen));
                file.set_tooltip_text(Some(&chosen));
                *path.borrow_mut() = chosen;
            };
            if image {
                choose_image(&root, chosen);
            } else {
                choose_video(&root, chosen);
            }
        }
    });
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.append(&file);
    row.append(&choose);
    (row, path)
}
