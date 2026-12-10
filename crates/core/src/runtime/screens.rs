//! Fuentes de pantalla: sesiones del portal de captura, abiertas en un hilo aparte porque el
//! usuario puede tardar en elegir (sección 5).

use std::thread;

use tomate_protocol::engine as proto;

use super::{Core, Input, ScreenTarget};
use crate::client::Id;
use crate::model::{Document, SourceKindDoc};
use crate::services::portal::ScreenCapture;

impl Core {
    /// Abre el portal en un hilo aparte: el usuario puede tardar en elegir.
    pub(super) fn open_screen(&mut self, target: ScreenTarget, token: Option<String>) {
        if let ScreenTarget::Existing { source } = &target {
            self.screens_pending.insert(source.clone());
            self.screen_errors.remove(source);
        }
        let (input, parent) = (self.input.clone(), self.parent_window.clone());
        thread::Builder::new()
            .name("portal".into())
            .spawn(move || {
                let result = ScreenCapture::open(token.as_deref(), parent.as_deref());
                let _ = input.send(Input::Screen { target, result });
            })
            .expect("lanzar el hilo del portal");
    }

    pub(super) fn screen_opened(
        &mut self,
        target: ScreenTarget,
        result: Result<ScreenCapture, String>,
    ) {
        match (target, result) {
            (ScreenTarget::New { scene, name }, Ok(cap)) => {
                let token = cap.restore_token.clone();
                let added = {
                    let mut doc = self.doc.clone();
                    // Otra fuente pudo tomar el nombre mientras el portal estaba abierto.
                    let name = doc.free_source_name(&name);
                    doc.add_source(
                        &scene,
                        SourceKindDoc::Screen {
                            restore_token: token,
                        },
                        &name,
                    )
                    .map(|id| (id, doc))
                };
                match added {
                    Ok((id, doc)) => self.install_screen(id, cap, doc),
                    Err(e) => {
                        thread::spawn(move || cap.close());
                        self.notice(format!("No se añadió la pantalla: {e}"));
                    }
                }
            }
            (ScreenTarget::New { .. }, Err(e)) => {
                self.notice(format!("No se añadió la pantalla: {e}"));
            }
            (ScreenTarget::Existing { source }, result) => {
                self.screens_pending.remove(&source);
                let exists = self.doc.source(&source).is_some_and(|s| s.kind.is_screen());
                match result {
                    Ok(cap) if !exists => {
                        thread::spawn(move || cap.close());
                    }
                    Ok(cap) => {
                        let mut doc = self.doc.clone();
                        if let Ok(s) = doc.source_mut(&source) {
                            s.kind = SourceKindDoc::Screen {
                                restore_token: cap.restore_token.clone(),
                            };
                        }
                        self.install_screen(source, cap, doc);
                    }
                    Err(e) if exists => {
                        self.notice(format!("Pantalla «{}»: {e}", self.source_name(&source)));
                        self.screen_errors.insert(source, e);
                    }
                    Err(_) => {}
                }
            }
        }
    }

    /// Entrega el remoto al motor, conserva la sesión y aplica el documento con el node id nuevo.
    /// La sesión anterior de la misma fuente se cierra después.
    pub(super) fn install_screen(&mut self, id: Id, cap: ScreenCapture, doc: Document) {
        let remote = match cap.remote.try_clone() {
            Ok(fd) => fd,
            Err(e) => {
                thread::spawn(move || cap.close());
                self.notice(format!("Duplicar el remoto de PipeWire: {e}"));
                return;
            }
        };
        self.host
            .set_remote(proto::Id(id.clone()), remote, cap.node_id);
        self.screen_errors.remove(&id);
        let old = self.screens.insert(id, cap);
        if let Err(e) = self.commit(doc) {
            self.notice(e);
        }
        if let Some(old) = old {
            thread::spawn(move || old.close());
        }
    }

    pub(super) fn source_name(&self, id: &str) -> String {
        self.doc
            .source(id)
            .map_or_else(|| id.to_string(), |s| s.name.clone())
    }
}
