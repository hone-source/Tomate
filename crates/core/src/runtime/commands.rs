//! Órdenes de la UI: cada una se aplica a una copia del documento, que solo se confirma si el
//! spec resultante es válido (regla 8).

use std::collections::HashMap;
use std::thread;
use std::time::Instant;

use tomate_protocol::engine as proto;

use super::{Core, SAVE_DELAY, ScreenTarget};
use crate::client::{Command, Id, SourceKind};
use crate::model::persist;
use crate::model::{Document, Outcome, SourceKindDoc, media_path};
use crate::services::portal::CaptureKind;
use crate::spec::{Immutable, SpecError};

impl Core {
    pub(super) fn command(&mut self, cmd: Command) -> Outcome {
        match cmd {
            Command::SetParentWindow(w) => {
                self.parent_window = w;
                Ok(None)
            }
            Command::SetProgram(id) => self.edit(|d| d.set_program(&id)),
            Command::SetPreview(on) => {
                if self.model.set_preview(on) {
                    self.host.apply(self.model.spec().clone());
                }
                Ok(None)
            }
            Command::AddScene { name } => self.edit(|d| d.add_scene(&name)),
            Command::RemoveScene(id) => self.edit(|d| d.remove_scene(&id)).map(|_| None),
            Command::RenameScene { id, name } => self.edit(|d| d.rename_scene(&id, &name)),
            Command::MoveScene { id, up } => self.edit(|d| d.move_scene(&id, up)),
            Command::AddSource { scene, kind, name } => {
                if !self.doc.collection.scenes.iter().any(|s| s.id == scene) {
                    return Err("Escena desconocida".into());
                }
                // Se valida antes de abrir el portal, para no pedir una pantalla en balde.
                let name = self.doc.source_name(None, &name)?;
                let kind = match kind {
                    SourceKind::Screen | SourceKind::Window => {
                        let kind = if kind == SourceKind::Window {
                            CaptureKind::Window
                        } else {
                            CaptureKind::Screen
                        };
                        self.open_screen(ScreenTarget::New { scene, name, kind }, kind, None);
                        return Ok(None);
                    }
                    SourceKind::Microphone => SourceKindDoc::Microphone,
                    SourceKind::AppAudio(app) => {
                        if app.name.trim().is_empty() {
                            return Err("Falta la aplicación".into());
                        }
                        SourceKindDoc::AppAudio {
                            binary: app.binary,
                            name: app.name,
                        }
                    }
                    SourceKind::Browser { url, width, height } => {
                        SourceKindDoc::Browser { url, width, height }
                    }
                    SourceKind::MediaFile { path, looping } => SourceKindDoc::MediaFile {
                        path: media_path(&path)?,
                        looping,
                    },
                    SourceKind::Image { path } => SourceKindDoc::Image {
                        path: media_path(&path)?,
                    },
                };
                let fit = matches!(
                    kind,
                    SourceKindDoc::MediaFile { .. } | SourceKindDoc::Image { .. }
                );
                let id = self.edit(|d| d.add_source(&scene, kind, &name))?;
                // Un vídeo o una imagen entran a lienzo completo y se encajan cuando el motor da su
                // tamaño.
                if fit {
                    self.fit_pending.insert(id);
                }
                Ok(None)
            }
            Command::AddExisting { scene, source } => {
                self.edit(|d| d.add_existing(&scene, &source))
            }
            Command::RemoveItem { scene, source } => {
                self.edit(|d| d.remove_item(&scene, &source)).map(|_| None)
            }
            Command::SetItemVisible {
                scene,
                source,
                visible,
            } => self.edit(|d| d.set_item_visible(&scene, &source, visible)),
            Command::MoveItem { scene, source, up } => {
                self.edit(|d| d.move_item(&scene, &source, up))
            }
            Command::SetItemRect {
                scene,
                source,
                rect,
            } => self.edit(|d| d.set_item_rect(&scene, &source, rect)),
            Command::UpdateSource {
                id,
                name,
                activity,
                kind,
            } => {
                // Otro archivo se vuelve a encajar a su tamaño, como una ventana elegida de nuevo.
                let refit = match (&kind, self.doc.source(&id).map(|s| &s.kind)) {
                    (
                        SourceKind::MediaFile { path, .. },
                        Some(SourceKindDoc::MediaFile { path: old, .. }),
                    )
                    | (SourceKind::Image { path }, Some(SourceKindDoc::Image { path: old })) => {
                        path.trim() != old
                    }
                    _ => false,
                };
                let out = self.edit(|d| d.update_source(&id, &name, activity, &kind))?;
                if refit {
                    self.fit_pending.insert(id);
                }
                Ok(out)
            }
            Command::ChooseScreen(id) => {
                let Some(kind) = self.doc.source(&id).and_then(|s| s.kind.capture()) else {
                    return Err("No es una fuente de pantalla ni de ventana".into());
                };
                if self.screens_pending.contains(&id) {
                    return Ok(None);
                }
                let target = ScreenTarget::Existing {
                    source: id,
                    chosen: true,
                };
                self.open_screen(target, kind, None);
                Ok(None)
            }
            Command::ReloadBrowser(id) => {
                if !self.doc.source(&id).is_some_and(|s| s.kind.is_browser()) {
                    return Err("No es una fuente web".into());
                }
                if self.host.reload_browser(proto::Id(id)) {
                    Ok(None)
                } else {
                    Err("El motor no está en marcha".into())
                }
            }
            Command::SetVolume { source, db } => self.edit(|d| d.set_volume(&source, db)),
            Command::SetMuted { source, muted } => self.edit(|d| d.set_muted(&source, muted)),
            Command::SetCanvas(c) => self.edit(|d| d.set_canvas(c)),
            Command::SetChatChannel(c) => self.edit(|d| d.set_chat_channel(c)),
            Command::ConnectTwitch => self.connect_twitch(),
            Command::CancelTwitch => {
                self.cancel_twitch();
                Ok(None)
            }
            Command::ForgetTwitch => self.edit(|d| {
                d.settings.twitch_account = None;
                Ok(None)
            }),
            Command::UpdateProfile(p) => self.edit(|d| d.update_profile(p)),
            Command::AddDestination => self.edit(|d| d.add_destination()),
            Command::RemoveDestination(id) => self.remove_destination(&id),
            Command::UpdateDestination {
                id,
                name,
                url,
                profile,
            } => self.edit(|d| d.update_destination(&id, &name, &url, &profile)),
            Command::SetStreamKey { destination, key } => self.set_key(destination, key),
            Command::SetDestinationEnabled { id, enabled } => {
                if enabled {
                    self.enable(&id)
                } else {
                    self.disable(&id);
                    Ok(None)
                }
            }
            Command::StartAll => self.start_all(),
            Command::StopAll => {
                let ids: Vec<Id> = self
                    .doc
                    .profiles
                    .destinations
                    .iter()
                    .map(|d| d.id.clone())
                    .collect();
                for id in ids {
                    self.disable(&id);
                }
                Ok(None)
            }
        }
    }

    /// Aplica `f` a una copia del documento y la confirma solo si el spec resultante es válido.
    pub(super) fn edit<T>(
        &mut self,
        f: impl FnOnce(&mut Document) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut doc = self.doc.clone();
        let out = f(&mut doc)?;
        self.commit(doc)?;
        Ok(out)
    }

    pub(super) fn commit(&mut self, doc: Document) -> Result<(), String> {
        let spec = doc.engine_spec(&self.node_ids());
        let changed = self.model.replace(spec);
        if changed.map_err(|e| self.spec_error(e))? {
            self.host.apply(self.model.spec().clone());
        }
        self.doc = doc;
        self.after_change();
        Ok(())
    }

    /// Pone el estado de ejecución al día con el documento: sesiones del portal de fuentes
    /// quitadas, browser-host, destinos que ya no existen y guardado.
    pub(super) fn after_change(&mut self) {
        let gone: Vec<Id> = self
            .screens
            .keys()
            .filter(|id| !self.doc.source(id).is_some_and(|s| s.kind.is_capture()))
            .cloned()
            .collect();
        for id in gone {
            self.host.forget_remote(&proto::Id(id.clone()));
            let cap = self.screens.remove(&id).unwrap();
            thread::spawn(move || cap.close());
        }
        let doc = &self.doc;
        self.screen_errors.retain(|id, _| doc.source(id).is_some());
        self.fit_pending.retain(|id| doc.source(id).is_some());
        self.starting.retain(|id, _| doc.destination(id).is_some());
        self.update_browser_host();
        if !self.saved.matches(&self.doc) {
            self.save_at
                .get_or_insert_with(|| Instant::now() + SAVE_DELAY);
        }
    }

    /// Mensaje de un rechazo de la regla 8, con los nombres que ve el usuario.
    pub(super) fn spec_error(&self, e: SpecError) -> String {
        match e {
            SpecError::ImmutableWhileLive(Immutable::Profile(id)) => {
                let name = self
                    .doc
                    .profiles
                    .profiles
                    .iter()
                    .find(|p| p.id == id.0)
                    .map_or(id.0, |p| p.name.clone());
                format!(
                    "No se puede cambiar el perfil «{name}» mientras lo usa un destino que \
                     transmite. Detén ese destino para cambiarlo"
                )
            }
            SpecError::ImmutableWhileLive(Immutable::Destination(id)) => {
                let name = self.doc.destination(&id.0).map_or(id.0, |d| d.name.clone());
                format!(
                    "No se puede cambiar el servidor ni el perfil de «{name}» mientras \
                     transmite. Detén el destino para cambiarlo"
                )
            }
            other => other.to_string(),
        }
    }

    pub(super) fn save(&mut self) {
        self.save_at = None;
        if let Err(e) = persist::save(&self.config.config_dir, &self.doc, &mut self.saved) {
            self.notice(format!("No se pudo guardar la configuración: {e}"));
        }
    }

    pub(super) fn node_ids(&self) -> HashMap<Id, u32> {
        self.screens
            .iter()
            .map(|(id, c)| (id.clone(), c.node_id))
            .collect()
    }
}
