//! Ajustes: lienzo, perfiles de codificación y destinos. Los cambios se aplican al momento.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use tomate_core::client::{Canvas, Command, Profile};
use tomate_protocol::engine::Secret;

use crate::ctx::Ctx;
use crate::labels;

const RESOLUTIONS: [(u32, u32); 3] = [(1280, 720), (1920, 1080), (2560, 1440)];
const FPS: [u32; 3] = [24, 30, 60];
const PROFILE_RESOLUTIONS: [(u32, u32); 3] = [(854, 480), (1280, 720), (1920, 1080)];

pub fn present(ctx: &Rc<Ctx>, parent: &impl IsA<gtk::Widget>, page: Option<&str>) {
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Ajustes");
    dialog.add(&canvas_page(ctx));
    dialog.add(&profiles_page(ctx));
    let destinations = adw::PreferencesPage::builder()
        .title("Destinos")
        .icon_name("network-transmit-symbolic")
        .name("destinos")
        .build();
    fill_destinations(ctx, &destinations, &Rc::default());
    dialog.add(&destinations);
    if let Some(page) = page {
        dialog.set_visible_page_name(page);
    }
    dialog.present(Some(parent));
}

fn resolution_labels(list: &[(u32, u32)]) -> gtk::StringList {
    let labels: Vec<String> = list.iter().map(|(w, h)| format!("{w}×{h}")).collect();
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    gtk::StringList::new(&refs)
}

fn canvas_page(ctx: &Rc<Ctx>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Lienzo")
        .icon_name("video-display-symbolic")
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Lienzo")
        .description("Resolución y fotogramas por segundo de la composición")
        .build();
    let lock = adw::ActionRow::builder()
        .title("Hay destinos transmitiendo")
        .subtitle("La resolución y los fps no se pueden cambiar en vivo")
        .build();
    lock.add_prefix(&gtk::Image::from_icon_name("changes-prevent-symbolic"));
    let res = adw::ComboRow::builder()
        .title("Resolución")
        .model(&resolution_labels(&RESOLUTIONS))
        .build();
    let fps_labels: Vec<String> = FPS.iter().map(u32::to_string).collect();
    let fps_refs: Vec<&str> = fps_labels.iter().map(String::as_str).collect();
    let fps = adw::ComboRow::builder()
        .title("Fotogramas por segundo")
        .model(&gtk::StringList::new(&fps_refs))
        .build();
    group.add(&lock);
    group.add(&res);
    group.add(&fps);
    page.add(&group);

    let send = {
        let (ctx, res, fps) = (ctx.clone(), res.clone(), fps.clone());
        move || {
            let (width, height) = RESOLUTIONS[res.selected() as usize];
            ctx.send(Command::SetCanvas(Canvas {
                width,
                height,
                fps: FPS[fps.selected() as usize],
            }));
        }
    };
    res.connect_selected_notify({
        let send = send.clone();
        move |_| send()
    });
    fps.connect_selected_notify(move |_| send());

    let (res_w, fps_w, lock_w) = (res.downgrade(), fps.downgrade(), lock.downgrade());
    ctx.listen(move |s| {
        let (Some(res), Some(fps), Some(lock)) =
            (res_w.upgrade(), fps_w.upgrade(), lock_w.upgrade())
        else {
            return false;
        };
        let live = s.is_live();
        lock.set_visible(live);
        res.set_sensitive(!live);
        fps.set_sensitive(!live);
        if let Some(i) = RESOLUTIONS
            .iter()
            .position(|r| *r == (s.canvas.width, s.canvas.height))
        {
            res.set_selected(i as u32);
        }
        if let Some(i) = FPS.iter().position(|f| *f == s.canvas.fps) {
            fps.set_selected(i as u32);
        }
        true
    });
    page
}

fn profiles_page(ctx: &Rc<Ctx>) -> adw::PreferencesPage {
    let snap = ctx.snapshot();
    let page = adw::PreferencesPage::builder()
        .title("Codificación")
        .icon_name("emblem-system-symbolic")
        .build();
    let detected = adw::PreferencesGroup::builder()
        .title("Motor")
        .description("Lo que informó el motor al arrancar")
        .build();
    let path = adw::ActionRow::builder()
        .title("Ruta de vídeo")
        .subtitle(labels::video_path(&snap))
        .use_markup(false)
        .build();
    detected.add(&path);
    if let Some(c) = &snap.capabilities {
        let encoders = if c.video_encoders.is_empty() {
            "ninguno".to_string()
        } else {
            c.video_encoders.join(", ")
        };
        detected.add(
            &adw::ActionRow::builder()
                .title("Encoders de vídeo")
                .subtitle(encoders)
                .use_markup(false)
                .build(),
        );
        detected.add(
            &adw::ActionRow::builder()
                .title("Transparencia de las fuentes web")
                .subtitle(if c.web_alpha {
                    "Se mezcla el alfa por píxel"
                } else {
                    "No: falta el vacompositor parcheado (tools/gst-va); se verán opacas"
                })
                .build(),
        );
    }
    page.add(&detected);

    for p in &snap.profiles {
        let group = adw::PreferencesGroup::builder()
            .title(format!("Perfil {}", p.name))
            .description("Los destinos con el mismo perfil comparten una sola codificación")
            .build();
        group.add(
            &adw::ActionRow::builder()
                .title("Códecs")
                .subtitle(format!("Vídeo H.264 · audio AAC a {} kbps", p.audio_kbps))
                .build(),
        );
        let res = adw::ComboRow::builder()
            .title("Resolución")
            .model(&resolution_labels(&PROFILE_RESOLUTIONS))
            .selected(
                PROFILE_RESOLUTIONS
                    .iter()
                    .position(|r| *r == (p.width, p.height))
                    .unwrap_or(1) as u32,
            )
            .build();
        let bitrate = adw::SpinRow::with_range(500.0, 12000.0, 250.0);
        bitrate.set_title("Bitrate de vídeo (kbps)");
        bitrate.set_value(f64::from(p.bitrate_kbps));
        let keyframes = adw::SpinRow::with_range(1.0, 10.0, 1.0);
        keyframes.set_title("Keyframe cada (s)");
        keyframes.set_value(f64::from(p.keyframe_s));
        // Como en OBS: el perfil de un destino que transmite no se toca (regla 8).
        let lock = adw::ActionRow::builder()
            .title("Lo usa un destino que transmite")
            .subtitle("Detén ese destino para cambiar el perfil")
            .build();
        lock.add_prefix(&gtk::Image::from_icon_name("changes-prevent-symbolic"));
        group.add(&lock);
        group.add(&res);
        group.add(&bitrate);
        group.add(&keyframes);
        page.add(&group);

        let (id, w) = (
            p.id.clone(),
            (
                group.downgrade(),
                lock.downgrade(),
                res.downgrade(),
                bitrate.downgrade(),
                keyframes.downgrade(),
            ),
        );
        ctx.listen(move |s| {
            let (Some(group), Some(lock), Some(res), Some(bitrate), Some(keyframes)) = (
                w.0.upgrade(),
                w.1.upgrade(),
                w.2.upgrade(),
                w.3.upgrade(),
                w.4.upgrade(),
            ) else {
                return false;
            };
            let Some(p) = s.profile(&id) else {
                return true;
            };
            let locked = s.destinations.iter().any(|d| d.enabled && d.profile == id);
            lock.set_visible(locked);
            res.set_sensitive(!locked);
            bitrate.set_sensitive(!locked);
            keyframes.set_sensitive(!locked);
            group.set_title(&format!("Perfil {}", p.name));
            if let Some(i) = PROFILE_RESOLUTIONS
                .iter()
                .position(|r| *r == (p.width, p.height))
            {
                res.set_selected(i as u32);
            }
            bitrate.set_value(f64::from(p.bitrate_kbps));
            keyframes.set_value(f64::from(p.keyframe_s));
            true
        });

        // Cada cambio parte del perfil actual del núcleo, no del que había al abrir.
        let update = {
            let (ctx, id) = (ctx.clone(), p.id.clone());
            let (res, bitrate, keyframes) =
                (res.downgrade(), bitrate.downgrade(), keyframes.downgrade());
            move || {
                let (Some(res), Some(bitrate), Some(keyframes)) =
                    (res.upgrade(), bitrate.upgrade(), keyframes.upgrade())
                else {
                    return;
                };
                let Some(current) = ctx.snapshot().profile(&id).cloned() else {
                    return;
                };
                let (width, height) = PROFILE_RESOLUTIONS[res.selected() as usize];
                ctx.send(Command::UpdateProfile(Profile {
                    width,
                    height,
                    bitrate_kbps: bitrate.value() as u32,
                    keyframe_s: keyframes.value() as u32,
                    ..current
                }));
            }
        };
        res.connect_selected_notify({
            let f = update.clone();
            move |_| f()
        });
        bitrate.connect_value_notify({
            let f = update.clone();
            move |_| f()
        });
        keyframes.connect_value_notify(move |_| update());
    }
    page
}

/// (Re)construye la página de destinos; se llama de nuevo al añadir o quitar uno.
fn fill_destinations(
    ctx: &Rc<Ctx>,
    page: &adw::PreferencesPage,
    groups: &Rc<RefCell<Vec<adw::PreferencesGroup>>>,
) {
    for g in groups.borrow_mut().drain(..) {
        page.remove(&g);
    }
    let snap = ctx.snapshot();
    let mut new = Vec::new();
    for d in &snap.destinations {
        let group = adw::PreferencesGroup::builder().title(&d.name).build();
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Quitar destino")
            .valign(gtk::Align::Center)
            .build();
        delete.add_css_class("flat");
        group.set_header_suffix(Some(&delete));

        let name = adw::EntryRow::builder()
            .title("Nombre")
            .text(&d.name)
            .show_apply_button(true)
            .build();
        let url = adw::EntryRow::builder()
            .title("Servidor (URL sin la stream key)")
            .text(&d.url)
            .show_apply_button(true)
            .build();
        let names: Vec<&str> = snap.profiles.iter().map(|p| p.name.as_str()).collect();
        let profile = adw::ComboRow::builder()
            .title("Perfil de codificación")
            .model(&gtk::StringList::new(&names))
            .selected(
                snap.profiles
                    .iter()
                    .position(|p| p.id == d.profile)
                    .unwrap_or(0) as u32,
            )
            .build();
        let key = adw::PasswordEntryRow::builder()
            .title(key_title(d.has_key))
            .show_apply_button(true)
            .build();
        group.add(&name);
        group.add(&url);
        group.add(&profile);
        group.add(&key);

        // Como en OBS: servidor y perfil de un destino que transmite no se tocan (regla 8).
        let (id, w) = (
            d.id.clone(),
            (
                group.downgrade(),
                url.downgrade(),
                profile.downgrade(),
                delete.downgrade(),
            ),
        );
        ctx.listen(move |s| {
            let (Some(group), Some(url), Some(profile), Some(delete)) =
                (w.0.upgrade(), w.1.upgrade(), w.2.upgrade(), w.3.upgrade())
            else {
                return false;
            };
            let Some(d) = s.destination(&id) else {
                return true;
            };
            url.set_sensitive(!d.enabled);
            profile.set_sensitive(!d.enabled);
            delete.set_sensitive(!d.enabled);
            group.set_description(Some(if d.enabled {
                "Transmitiendo: detén el destino para cambiar el servidor o el perfil"
            } else {
                "La stream key se guarda en el almacén de secretos del sistema y no se vuelve a mostrar"
            }));
            true
        });

        // Nombre, URL y perfil van juntos en una orden; se leen de los tres campos.
        let update = {
            let (ctx, id, group) = (ctx.clone(), d.id.clone(), group.downgrade());
            let (name, url, profile) = (name.downgrade(), url.downgrade(), profile.downgrade());
            move || {
                let (Some(name), Some(url), Some(profile), Some(group)) = (
                    name.upgrade(),
                    url.upgrade(),
                    profile.upgrade(),
                    group.upgrade(),
                ) else {
                    return;
                };
                let snap = ctx.snapshot();
                let Some(p) = snap.profiles.get(profile.selected() as usize) else {
                    return;
                };
                if ctx.send(Command::UpdateDestination {
                    id: id.clone(),
                    name: name.text().to_string(),
                    url: url.text().trim().to_string(),
                    profile: p.id.clone(),
                }) && let Some(d) = ctx.snapshot().destination(&id)
                {
                    group.set_title(&d.name);
                }
            }
        };
        name.connect_apply({
            let f = update.clone();
            move |_| f()
        });
        url.connect_apply({
            let f = update.clone();
            move |_| f()
        });
        profile.connect_selected_notify(move |_| update());

        key.connect_apply({
            let (ctx, id) = (ctx.clone(), d.id.clone());
            move |row| {
                // Un solo sentido: el campo se vacía y la key no vuelve a la UI (regla 9).
                let value = row.text().to_string();
                row.set_text("");
                if ctx.send(Command::SetStreamKey {
                    destination: id.clone(),
                    key: Secret::new(value),
                }) {
                    row.set_title(key_title(true));
                }
            }
        });

        delete.connect_clicked({
            let (ctx, id) = (ctx.clone(), d.id.clone());
            let (page, groups) = (page.downgrade(), groups.clone());
            move |_| {
                if ctx.send(Command::RemoveDestination(id.clone()))
                    && let Some(page) = page.upgrade()
                {
                    fill_destinations(&ctx, &page, &groups);
                }
            }
        });
        page.add(&group);
        new.push(group);
    }

    let add_group = adw::PreferencesGroup::new();
    let add = adw::ButtonRow::builder()
        .title("Añadir destino")
        .start_icon_name("list-add-symbolic")
        .build();
    add.connect_activated({
        let (ctx, page, groups) = (ctx.clone(), page.downgrade(), groups.clone());
        move |_| {
            if ctx.send(Command::AddDestination)
                && let Some(page) = page.upgrade()
            {
                fill_destinations(&ctx, &page, &groups);
            }
        }
    });
    add_group.add(&add);
    page.add(&add_group);
    new.push(add_group);
    *groups.borrow_mut() = new;
}

fn key_title(has_key: bool) -> &'static str {
    if has_key {
        "Stream key guardada (escribe otra para sustituirla)"
    } else {
        "Stream key"
    }
}
