//! Propiedades de una fuente: nombre, modo de actividad y lo propio de cada tipo. Los cambios se
//! aplican al pulsar «Aplicar».

use std::rc::Rc;

use adw::prelude::*;
use tomate_core::client::{Activity, Command, SourceKind};

use crate::ctx::Ctx;
use crate::labels;

pub fn present(ctx: &Rc<Ctx>, id: &str, parent: &impl IsA<gtk::Widget>) {
    let snap = ctx.snapshot();
    let Some(src) = snap.source(id).cloned() else {
        return;
    };

    let page = adw::PreferencesPage::new();
    let general = adw::PreferencesGroup::builder()
        .description(format!(
            "{} · las fuentes son globales: los cambios afectan a todas las escenas que la usan",
            labels::source_kind(&src.kind)
        ))
        .build();
    let name = adw::EntryRow::builder()
        .title("Nombre")
        .text(&src.name)
        .build();
    let labels: Vec<&str> = Activity::ALL.iter().map(|a| labels::activity(*a)).collect();
    let activity = adw::ComboRow::builder()
        .title("Actividad")
        .subtitle("«En espera» por ahora equivale a «Siempre activa»")
        .model(&gtk::StringList::new(&labels))
        .selected(
            Activity::ALL
                .iter()
                .position(|a| *a == src.activity)
                .unwrap_or(0) as u32,
        )
        .build();
    general.add(&name);
    general.add(&activity);
    if let Some(status) = &src.status {
        general.add(
            &adw::ActionRow::builder()
                .title("Estado")
                .subtitle(status)
                .use_markup(false)
                .build(),
        );
    }
    page.add(&general);

    let specific = adw::PreferencesGroup::new();
    let read_kind: Box<dyn Fn() -> SourceKind> = match &src.kind {
        SourceKind::Screen => {
            specific.set_description(Some(
                "Siempre activa: así el portal no vuelve a pedir permiso",
            ));
            let row = adw::ActionRow::builder()
                .title("Pantalla")
                .subtitle("Elegida en el diálogo del portal de captura")
                .build();
            let choose = gtk::Button::builder()
                .label("Elegir otra…")
                .valign(gtk::Align::Center)
                .build();
            choose.connect_clicked({
                let (ctx, id) = (ctx.clone(), src.id.clone());
                move |_| {
                    ctx.send(Command::ChooseScreen(id.clone()));
                }
            });
            row.add_suffix(&choose);
            specific.add(&row);
            Box::new(|| SourceKind::Screen)
        }
        SourceKind::Microphone => {
            specific.add(
                &adw::ActionRow::builder()
                    .title("Dispositivo")
                    .subtitle("Entrada predeterminada de PipeWire")
                    .build(),
            );
            Box::new(|| SourceKind::Microphone)
        }
        SourceKind::AppAudio(current) => {
            specific.set_title("Audio de aplicación");
            specific.set_description(Some(
                "Captura todos los streams de la aplicación mientras suena, sin cambiar lo que \
                 oyes. Para elegir otra, ponla a sonar",
            ));
            // La aplicación actual y las que suenan ahora, sin repetir.
            let mut apps = vec![current.clone()];
            for a in &snap.audio_apps {
                if !apps.contains(a) {
                    apps.push(a.clone());
                }
            }
            let labels: Vec<String> = apps
                .iter()
                .map(|a| match &a.binary {
                    Some(b) if !b.eq_ignore_ascii_case(&a.name) => format!("{} ({b})", a.name),
                    _ => a.name.clone(),
                })
                .collect();
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let row = adw::ComboRow::builder()
                .title("Aplicación")
                .model(&gtk::StringList::new(&labels))
                .selected(0)
                .build();
            specific.add(&row);
            Box::new(move || SourceKind::AppAudio(apps[row.selected() as usize].clone()))
        }
        SourceKind::Browser { url, width, height } => {
            specific.set_title("Navegador");
            specific.set_description(Some(
                "Fuera de pantalla sigue activa a frecuencia reducida para no perder alertas",
            ));
            let url_row = adw::EntryRow::builder().title("URL").text(url).build();
            let spin = |title: &str, min: f64, max: f64, value: u32| {
                let row = adw::SpinRow::with_range(min, max, 10.0);
                row.set_title(title);
                row.set_value(f64::from(value));
                row
            };
            let w = spin("Ancho", 16.0, 3840.0, *width);
            let h = spin("Alto", 16.0, 2160.0, *height);
            let reload = adw::ButtonRow::builder()
                .title("Recargar la página")
                .start_icon_name("view-refresh-symbolic")
                .build();
            reload.connect_activated({
                let (ctx, id) = (ctx.clone(), src.id.clone());
                move |_| {
                    ctx.send(Command::ReloadBrowser(id.clone()));
                }
            });
            specific.add(&url_row);
            specific.add(&w);
            specific.add(&h);
            specific.add(&reload);
            Box::new(move || SourceKind::Browser {
                url: url_row.text().to_string(),
                width: w.value() as u32,
                height: h.value() as u32,
            })
        }
    };
    page.add(&specific);

    let dialog = adw::Dialog::builder()
        .title(format!("Propiedades de «{}»", src.name))
        .content_width(480)
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let cancel = gtk::Button::with_label("Cancelar");
    let apply = gtk::Button::with_label("Aplicar");
    apply.add_css_class("suggested-action");
    header.pack_start(&cancel);
    header.pack_end(&apply);
    cancel.connect_clicked({
        let dialog = dialog.clone();
        move |_| {
            dialog.close();
        }
    });
    apply.connect_clicked({
        let (ctx, dialog, id) = (ctx.clone(), dialog.clone(), src.id.clone());
        move |_| {
            let ok = ctx.send(Command::UpdateSource {
                id: id.clone(),
                name: name.text().to_string(),
                activity: Activity::ALL[activity.selected() as usize],
                kind: read_kind(),
            });
            if ok {
                dialog.close();
            }
        }
    });

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&page));
    dialog.set_child(Some(&view));
    dialog.present(Some(parent));
}
