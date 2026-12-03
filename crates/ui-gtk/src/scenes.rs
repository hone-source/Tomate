//! Panel de escenas. Sin modo estudio: elegir una escena la pone en programa. Por ahora el cambio
//! es siempre un corte: el motor aún no hace transiciones.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;

use tomate_core::client::{Command, Id};

use crate::ctx::Ctx;
use crate::widgets::{dock, footer, icon_button, pill, set_class};

pub fn build(ctx: &Rc<Ctx>) -> gtk::Box {
    let list = gtk::ListBox::new();
    list.add_css_class("navigation-sidebar");
    // (id, nombre) de las filas actuales y su etiqueta «programa».
    let rows: Rc<RefCell<Vec<(Id, String, gtk::Label)>>> = Rc::default();

    list.connect_row_selected({
        let (ctx, rows) = (ctx.clone(), rows.clone());
        move |_, row| {
            if ctx.is_syncing() {
                return;
            }
            let id = row.and_then(|r| rows.borrow().get(r.index() as usize).map(|x| x.0.clone()));
            if let Some(id) = id {
                ctx.send(Command::SetProgram(id));
            }
        }
    });

    let bar = footer();
    let add = icon_button("list-add-symbolic", "Añadir escena");
    let remove = icon_button("list-remove-symbolic", "Quitar la escena en programa");
    bar.append(&add);
    bar.append(&remove);
    add.connect_clicked({
        let ctx = ctx.clone();
        move |_| {
            ctx.send(Command::AddScene);
        }
    });
    remove.connect_clicked({
        let ctx = ctx.clone();
        move |_| {
            let program = ctx.snapshot().program.clone();
            ctx.send(Command::RemoveScene(program));
        }
    });

    let panel = dock("Escenas", &list, Some(&bar));
    panel.set_size_request(230, -1);

    ctx.listen(move |s| {
        let key: Vec<(&str, &str)> = s
            .scenes
            .iter()
            .map(|sc| (sc.id.as_str(), sc.name.as_str()))
            .collect();
        let same = {
            let rows = rows.borrow();
            rows.len() == key.len() && rows.iter().zip(&key).all(|(r, k)| r.0 == k.0 && r.1 == k.1)
        };
        if !same {
            list.remove_all();
            let mut new_rows = Vec::new();
            for sc in &s.scenes {
                let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let name = gtk::Label::builder()
                    .label(&sc.name)
                    .xalign(0.0)
                    .hexpand(true)
                    .build();
                let tag = pill("programa");
                row_box.append(&name);
                row_box.append(&tag);
                list.append(&row_box);
                new_rows.push((sc.id.clone(), sc.name.clone(), tag));
            }
            *rows.borrow_mut() = new_rows;
        }
        let live = s.is_live();
        for (i, (id, _, tag)) in rows.borrow().iter().enumerate() {
            let on = *id == s.program;
            tag.set_visible(on);
            tag.set_label(if live { "en vivo" } else { "programa" });
            set_class(
                tag,
                &["program", "on-air"],
                if live { "on-air" } else { "program" },
            );
            if on && let Some(row) = list.row_at_index(i as i32) {
                list.select_row(Some(&row));
            }
        }
        remove.set_sensitive(s.scenes.len() > 1);
        true
    });
    panel
}
