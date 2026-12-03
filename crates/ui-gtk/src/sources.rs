//! Fuentes de la escena en programa. Las fuentes son globales: una misma fuente puede estar en
//! varias escenas (regla 14) y el menú «+» permite añadir una que ya existe.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

use tomate_core::client::{Activity, Command, Id, Snapshot, Source, SourceKind};

use crate::ctx::Ctx;
use crate::properties;
use crate::widgets::{dim_caption, dock, footer, icon_button};

struct Row {
    id: Id,
    /// Lo que obliga a reconstruir la fila si cambia.
    key: String,
    eye: gtk::ToggleButton,
    text: gtk::Box,
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Box {
    let list = gtk::ListBox::new();
    list.add_css_class("navigation-sidebar");
    let rows: Rc<RefCell<Vec<Row>>> = Rc::default();
    let scene: Rc<RefCell<Id>> = Rc::default();
    let selected: Rc<RefCell<Option<Id>>> = Rc::default();

    let bar = footer();
    let add = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Añadir fuente")
        .build();
    add.add_css_class("flat");
    let remove = icon_button("list-remove-symbolic", "Quitar de la escena");
    let up = icon_button("go-up-symbolic", "Subir");
    let down = icon_button("go-down-symbolic", "Bajar");
    for b in [&remove, &up, &down] {
        b.set_sensitive(false);
    }
    bar.append(&add);
    bar.append(&remove);
    bar.append(&up);
    bar.append(&down);

    list.connect_row_selected({
        let (ctx, rows, selected) = (ctx.clone(), rows.clone(), selected.clone());
        let (remove, up, down) = (remove.clone(), up.clone(), down.clone());
        move |_, row| {
            if ctx.is_syncing() {
                return;
            }
            let id = row.and_then(|r| rows.borrow().get(r.index() as usize).map(|x| x.id.clone()));
            for b in [&remove, &up, &down] {
                b.set_sensitive(id.is_some());
            }
            *selected.borrow_mut() = id;
        }
    });

    let popover = gtk::Popover::new();
    add.set_popover(Some(&popover));
    add.set_create_popup_func({
        let (ctx, scene, popover) = (ctx.clone(), scene.clone(), popover.clone());
        move |_| fill_add_menu(&ctx, &popover, &scene.borrow())
    });

    let item_cmd = {
        let (ctx, scene, selected) = (ctx.clone(), scene.clone(), selected.clone());
        move |make: &dyn Fn(Id, Id) -> Command| {
            let Some(source) = selected.borrow().clone() else {
                return;
            };
            // El préstamo tiene que acabar antes de enviar: la respuesta republica la
            // instantánea y el panel vuelve a escribir `scene`.
            let scene = scene.borrow().clone();
            ctx.send(make(scene, source));
        }
    };
    remove.connect_clicked({
        let f = item_cmd.clone();
        move |_| f(&|scene, source| Command::RemoveItem { scene, source })
    });
    up.connect_clicked({
        let f = item_cmd.clone();
        move |_| {
            f(&|scene, source| Command::MoveItem {
                scene,
                source,
                up: true,
            })
        }
    });
    down.connect_clicked(move |_| {
        item_cmd(&|scene, source| Command::MoveItem {
            scene,
            source,
            up: false,
        })
    });

    let panel = dock("Fuentes de la escena", &list, Some(&bar));
    panel.set_size_request(290, -1);

    let ctx2 = ctx.clone();
    ctx.listen(move |s| {
        let Some(sc) = s.program_scene() else {
            return true;
        };
        *scene.borrow_mut() = sc.id.clone();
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
        let same = {
            let rows = rows.borrow();
            rows.len() == keys.len() && rows.iter().zip(&keys).all(|(r, k)| &r.key == k)
        };
        if !same {
            list.remove_all();
            let mut new_rows = Vec::new();
            for ((_, src), key) in items.iter().zip(keys) {
                let (widget, row) = build_row(&ctx2, &sc.id, src, key);
                list.append(&widget);
                new_rows.push(row);
            }
            *rows.borrow_mut() = new_rows;
        }
        let sel = selected.borrow().clone();
        let mut found = false;
        for (i, ((item, _), row)) in items.iter().zip(rows.borrow().iter()).enumerate() {
            row.eye.set_active(item.visible);
            row.eye.set_icon_name(if item.visible {
                "view-reveal-symbolic"
            } else {
                "view-conceal-symbolic"
            });
            row.text.set_opacity(if item.visible { 1.0 } else { 0.5 });
            if sel.as_ref() == Some(&row.id) {
                found = true;
                if let Some(r) = list.row_at_index(i as i32) {
                    list.select_row(Some(&r));
                }
            }
        }
        if !found {
            list.unselect_all();
            *selected.borrow_mut() = None;
        }
        for b in [&remove, &up, &down] {
            b.set_sensitive(found);
        }
        true
    });
    panel
}

fn subtitle(src: &Source) -> String {
    let mut parts = vec![src.kind.label().to_string(), src.kind.detail()];
    if src.activity != Activity::Always {
        parts.push(src.activity.label().to_lowercase());
    }
    if let Some(status) = &src.status {
        parts.push(status.clone());
    }
    parts.join(" · ")
}

fn build_row(ctx: &Rc<Ctx>, scene: &str, src: &Source, key: String) -> (gtk::Box, Row) {
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row_box.append(&gtk::Image::from_icon_name(src.kind.icon()));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    let name = gtk::Label::builder()
        .label(&src.name)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    text.append(&name);
    text.append(&dim_caption(&subtitle(src)));
    row_box.append(&text);

    let eye = gtk::ToggleButton::builder()
        .tooltip_text("Visible")
        .valign(gtk::Align::Center)
        .build();
    eye.add_css_class("flat");
    eye.connect_toggled({
        let (ctx, scene, source) = (ctx.clone(), scene.to_string(), src.id.clone());
        move |b| {
            ctx.send(Command::SetItemVisible {
                scene: scene.clone(),
                source: source.clone(),
                visible: b.is_active(),
            });
        }
    });
    row_box.append(&eye);

    let props = icon_button("emblem-system-symbolic", "Propiedades");
    props.connect_clicked({
        let (ctx, id) = (ctx.clone(), src.id.clone());
        move |b| properties::present(&ctx, &id, b)
    });
    row_box.append(&props);

    let row = Row {
        id: src.id.clone(),
        key,
        eye,
        text,
    };
    (row_box, row)
}

/// Rellena el menú «+»: tipos de fuente nueva y fuentes existentes que no están en la escena.
fn fill_add_menu(ctx: &Rc<Ctx>, popover: &gtk::Popover, scene: &str) {
    let snap = ctx.snapshot();
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
    menu.append(&heading("Fuente nueva"));
    let kinds = [
        SourceKind::Screen,
        SourceKind::Microphone,
        SourceKind::Browser {
            url: "https://example.com/widget".into(),
            width: 800,
            height: 600,
        },
    ];
    for kind in kinds {
        let button = menu_button(kind.icon(), kind.label());
        let (ctx, popover, scene) = (ctx.clone(), popover.clone(), scene.to_string());
        button.connect_clicked(move |_| {
            popover.popdown();
            let is_browser = matches!(kind, SourceKind::Browser { .. });
            let before = ctx.snapshot().sources.len();
            if !ctx.send(Command::AddSource {
                scene: scene.clone(),
                kind: kind.clone(),
            }) {
                return;
            }
            // La pantalla aparece cuando se elige en el portal; la URL de una fuente web se pide
            // justo después de crearla.
            let snap = ctx.snapshot();
            if is_browser
                && snap.sources.len() > before
                && let (Some(new), Some(parent)) = (snap.sources.last(), popover.parent())
            {
                properties::present(&ctx, &new.id, &parent);
            }
        });
        menu.append(&button);
    }
    let app_audio = menu_button("audio-speakers-symbolic", "Audio de aplicación");
    app_audio.connect_clicked({
        let (ctx, popover, scene) = (ctx.clone(), popover.clone(), scene.to_string());
        move |_| fill_app_menu(&ctx, &popover, &scene)
    });
    menu.append(&app_audio);
    // Lo que el motor aún no sabe capturar.
    let camera = menu_button("camera-web-symbolic", "Cámara");
    camera.set_sensitive(false);
    camera.set_tooltip_text(Some("Todavía no disponible: el motor aún no lo captura"));
    menu.append(&camera);

    let existing = existing_elsewhere(&snap, scene);
    if !existing.is_empty() {
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        menu.append(&heading("Fuente existente"));
        for (id, icon, name) in existing {
            let button = menu_button(icon, &name);
            let (ctx, popover, scene) = (ctx.clone(), popover.clone(), scene.to_string());
            button.connect_clicked(move |_| {
                popover.popdown();
                ctx.send(Command::AddExisting {
                    scene: scene.clone(),
                    source: id.clone(),
                });
            });
            menu.append(&button);
        }
    }
    popover.set_child(Some(&menu));
}

/// Segundo paso del menú «+»: las aplicaciones que reproducen audio ahora, según el motor.
fn fill_app_menu(ctx: &Rc<Ctx>, popover: &gtk::Popover, scene: &str) {
    let snap = ctx.snapshot();
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let back = menu_button("go-previous-symbolic", "Volver");
    back.connect_clicked({
        let (ctx, popover, scene) = (ctx.clone(), popover.clone(), scene.to_string());
        move |_| fill_add_menu(&ctx, &popover, &scene)
    });
    menu.append(&back);
    menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    menu.append(&heading("Audio de aplicación"));
    if snap.audio_apps.is_empty() {
        let text = gtk::Label::builder()
            .label(
                "Ninguna aplicación está emitiendo audio. Reprodúcelo en ella y vuelve a abrir \
                 este menú.",
            )
            .wrap(true)
            .max_width_chars(32)
            .xalign(0.0)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        text.add_css_class("dim-label");
        menu.append(&text);
    }
    for app in &snap.audio_apps {
        let button = menu_button("audio-speakers-symbolic", &app.name);
        if let Some(binary) = &app.binary {
            button.set_tooltip_text(Some(binary));
        }
        let (ctx, popover, scene, app) =
            (ctx.clone(), popover.clone(), scene.to_string(), app.clone());
        button.connect_clicked(move |_| {
            popover.popdown();
            ctx.send(Command::AddSource {
                scene: scene.clone(),
                kind: SourceKind::AppAudio(app.clone()),
            });
        });
        menu.append(&button);
    }
    popover.set_child(Some(&menu));
}

fn existing_elsewhere(s: &Snapshot, scene: &str) -> Vec<(Id, &'static str, String)> {
    let here: Vec<&Id> = s
        .scenes
        .iter()
        .find(|sc| sc.id == scene)
        .map(|sc| sc.items.iter().map(|i| &i.source).collect())
        .unwrap_or_default();
    s.sources
        .iter()
        .filter(|src| !here.contains(&&src.id))
        .map(|src| (src.id.clone(), src.kind.icon(), src.name.clone()))
        .collect()
}

fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .margin_start(8)
        .margin_top(4)
        .build();
    l.add_css_class("caption-heading");
    l.add_css_class("dim-label");
    l
}

fn menu_button(icon: &str, label: &str) -> gtk::Button {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(&gtk::Label::new(Some(label)));
    let b = gtk::Button::builder().child(&content).build();
    b.add_css_class("flat");
    b
}
