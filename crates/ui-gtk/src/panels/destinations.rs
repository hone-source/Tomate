//! Destinos (multistreaming): estado de cada salida e interruptor propio. Cada destino es una
//! salida independiente (regla 12) y los de perfil idéntico comparten codificación (regla 13).

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use tomate_core::client::{Command, DestState, Destination, Id, Snapshot};

use crate::ctx::Ctx;
use crate::labels;
use crate::settings;
use crate::widgets::{dock, footer, pill, set_class};

const STATE_CLASSES: [&str; 5] = ["stopped", "connecting", "live", "reconnecting", "failed"];

struct Row {
    id: Id,
    row: adw::ActionRow,
    state: gtk::Label,
    switch: gtk::Switch,
}

pub fn build(ctx: &Rc<Ctx>) -> gtk::Box {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_show_separators(true);
    let rows: Rc<RefCell<Vec<Row>>> = Rc::default();

    let bar = footer();
    let manage = gtk::Button::builder()
        .label("Gestionar destinos…")
        .tooltip_text("URL, perfil y stream key de cada destino")
        .build();
    manage.add_css_class("flat");
    manage.connect_clicked({
        let ctx = ctx.clone();
        move |b| settings::present(&ctx, b, Some("destinos"))
    });
    bar.append(&manage);

    let panel = dock("Destinos", &list, Some(&bar));
    panel.set_hexpand(true);
    panel.set_size_request(400, -1);

    let ctx2 = ctx.clone();
    ctx.listen(move |s| {
        let same = {
            let rows = rows.borrow();
            rows.len() == s.destinations.len()
                && rows.iter().zip(&s.destinations).all(|(r, d)| r.id == d.id)
        };
        if !same {
            list.remove_all();
            let mut new = Vec::new();
            for d in &s.destinations {
                let row = build_row(&ctx2, d);
                list.append(&row.row);
                new.push(row);
            }
            *rows.borrow_mut() = new;
        }
        for (r, d) in rows.borrow().iter().zip(&s.destinations) {
            r.row.set_title(&d.name);
            r.row.set_subtitle(&subtitle(s, d));
            r.state.set_label(labels::dest_state(&d.state));
            set_class(&r.state, &STATE_CLASSES, labels::dest_state_css(&d.state));
            r.switch.set_active(d.enabled);
        }
        true
    });
    panel
}

fn build_row(ctx: &Rc<Ctx>, d: &Destination) -> Row {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .subtitle_lines(0)
        .build();
    row.add_prefix(&gtk::Image::from_icon_name("network-transmit-symbolic"));
    let state = pill("");
    row.add_suffix(&state);
    let switch = gtk::Switch::builder()
        .valign(gtk::Align::Center)
        .tooltip_text("Transmitir a este destino")
        .build();
    switch.connect_active_notify({
        let (ctx, id) = (ctx.clone(), d.id.clone());
        move |sw| {
            ctx.send(Command::SetDestinationEnabled {
                id: id.clone(),
                enabled: sw.is_active(),
            });
        }
    });
    row.add_suffix(&switch);
    Row {
        id: d.id.clone(),
        row,
        state,
        switch,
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
