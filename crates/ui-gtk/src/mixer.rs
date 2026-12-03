//! Mezclador de audio: una tira por fuente con audio de la escena en programa (incluido el audio
//! de las Browser Sources). Volumen y silencio; los medidores de nivel llegarán cuando el motor
//! publique los niveles como eventos.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use tomate_core::client::{Command, Id};

use crate::ctx::Ctx;
use crate::widgets::{db, dock};

const MIN_DB: f64 = -60.0;
const MAX_DB: f64 = 6.0;

struct Strip {
    id: Id,
    name: String,
    root: gtk::Box,
    volume: gtk::Scale,
    value: gtk::Label,
    mute: gtk::ToggleButton,
    hidden: gtk::Label,
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let empty = gtk::Label::new(Some("La escena no tiene fuentes de audio"));
    empty.add_css_class("dim-label");
    empty.set_margin_top(24);
    column.append(&empty);
    let strips: Rc<RefCell<Vec<Strip>>> = Rc::default();

    let panel = dock("Mezclador de audio", &column, None);
    panel.set_hexpand(true);
    panel.set_size_request(300, -1);

    let ctx2 = ctx.clone();
    ctx.listen(move |s| {
        let items: Vec<_> = s
            .program_scene()
            .map(|sc| {
                sc.items
                    .iter()
                    .filter_map(|i| s.source(&i.source).map(|src| (i, src)))
                    .filter(|(_, src)| src.kind.has_audio())
                    .collect()
            })
            .unwrap_or_default();
        let same = {
            let strips = strips.borrow();
            strips.len() == items.len()
                && strips
                    .iter()
                    .zip(&items)
                    .all(|(st, (_, src))| st.id == src.id && st.name == src.name)
        };
        if !same {
            for st in strips.borrow_mut().drain(..) {
                column.remove(&st.root);
            }
            let mut new = Vec::new();
            for (_, src) in &items {
                let st = build_strip(&ctx2, &src.id, &src.name);
                column.append(&st.root);
                new.push(st);
            }
            *strips.borrow_mut() = new;
        }
        empty.set_visible(items.is_empty());
        for (st, (item, src)) in strips.borrow().iter().zip(&items) {
            if (st.volume.value() - src.volume_db).abs() > 0.01 {
                st.volume.set_value(src.volume_db);
            }
            st.value.set_label(&db(src.volume_db));
            st.mute.set_active(src.muted);
            st.mute.set_icon_name(if src.muted {
                "audio-volume-muted-symbolic"
            } else {
                "audio-volume-high-symbolic"
            });
            st.hidden.set_visible(!item.visible);
            st.root.set_opacity(if item.visible { 1.0 } else { 0.55 });
        }
        true
    });
    panel
}

fn build_strip(ctx: &Rc<Ctx>, id: &str, name: &str) -> Strip {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
    root.add_css_class("mixer-strip");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let hidden = gtk::Label::new(Some("oculta en la escena"));
    hidden.add_css_class("caption");
    hidden.add_css_class("dim-label");
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let value = gtk::Label::new(None);
    value.add_css_class("caption");
    value.add_css_class("numeric");
    top.append(&label);
    top.append(&hidden);
    top.append(&spacer);
    top.append(&value);
    root.append(&top);

    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let mute = gtk::ToggleButton::builder()
        .tooltip_text("Silenciar")
        .valign(gtk::Align::Center)
        .build();
    mute.add_css_class("flat");
    mute.connect_toggled({
        let (ctx, id) = (ctx.clone(), id.to_string());
        move |b| {
            ctx.send(Command::SetMuted {
                source: id.clone(),
                muted: b.is_active(),
            });
        }
    });
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, MIN_DB, MAX_DB, 0.5);
    volume.set_draw_value(false);
    volume.set_hexpand(true);
    volume.add_mark(0.0, gtk::PositionType::Bottom, None);
    volume.set_tooltip_text(Some("Volumen"));
    volume.connect_value_changed({
        let (ctx, id) = (ctx.clone(), id.to_string());
        move |s| {
            ctx.send(Command::SetVolume {
                source: id.clone(),
                db: s.value(),
            });
        }
    });
    bottom.append(&mute);
    bottom.append(&volume);
    root.append(&bottom);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    Strip {
        id: id.to_string(),
        name: name.to_string(),
        root,
        volume,
        value,
        mute,
        hidden,
    }
}
