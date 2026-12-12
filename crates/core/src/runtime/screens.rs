//! Fuentes de pantalla y de ventana: sesiones del portal de captura, abiertas en un hilo aparte
//! porque el usuario puede tardar en elegir (sección 5).

use std::thread;

use tomate_protocol::engine as proto;

use super::{Core, Input, ScreenTarget};
use crate::client::Id;
use crate::model::{Document, SourceKindDoc};
use crate::services::portal::{CaptureKind, ScreenCapture};

impl Core {
    /// Abre el portal en un hilo aparte: el usuario puede tardar en elegir.
    pub(super) fn open_screen(
        &mut self,
        target: ScreenTarget,
        kind: CaptureKind,
        token: Option<String>,
    ) {
        if let ScreenTarget::Existing { source, .. } = &target {
            self.screens_pending.insert(source.clone());
            self.screen_errors.remove(source);
        }
        let (input, parent) = (self.input.clone(), self.parent_window.clone());
        thread::Builder::new()
            .name("portal".into())
            .spawn(move || {
                let result = ScreenCapture::open(kind, token.as_deref(), parent.as_deref());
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
            (ScreenTarget::New { scene, name, kind }, Ok(cap)) => {
                let source_kind = SourceKindDoc::capture_with(kind, cap.restore_token.clone());
                let fit = source_kind.fits_to_size();
                let added = {
                    let mut doc = self.doc.clone();
                    // Otra fuente pudo tomar el nombre mientras el portal estaba abierto.
                    let name = doc.free_source_name(&name);
                    doc.add_source(&scene, source_kind, &name)
                        .map(|id| (id, doc))
                };
                match added {
                    Ok((id, doc)) => {
                        // Entra a lienzo completo y se encaja cuando el motor da su tamaño.
                        if fit {
                            self.fit_pending.insert(id.clone());
                        }
                        self.install_screen(id, cap, doc);
                    }
                    Err(e) => {
                        thread::spawn(move || cap.close());
                        self.notice(format!("No se añadió la {}: {e}", kind.noun()));
                    }
                }
            }
            (ScreenTarget::New { kind, .. }, Err(e)) => {
                self.notice(format!("No se añadió la {}: {e}", kind.noun()));
            }
            (ScreenTarget::Existing { source, chosen }, result) => {
                self.screens_pending.remove(&source);
                let kind = self.doc.source(&source).and_then(|s| s.kind.capture());
                match (kind, result) {
                    (None, Ok(cap)) => {
                        thread::spawn(move || cap.close());
                    }
                    (Some(kind), Ok(cap)) => {
                        let source_kind =
                            SourceKindDoc::capture_with(kind, cap.restore_token.clone());
                        // Elegida de nuevo, se vuelve a encajar a la nueva si se encaja a su
                        // tamaño (una ventana). Al arrancar, con el token, conserva el rect que
                        // tenía.
                        if chosen && source_kind.fits_to_size() {
                            self.fit_pending.insert(source.clone());
                        }
                        let mut doc = self.doc.clone();
                        if let Ok(s) = doc.source_mut(&source) {
                            s.kind = source_kind;
                        }
                        self.install_screen(source, cap, doc);
                    }
                    (Some(kind), Err(e)) => {
                        let name = self.source_name(&source);
                        self.notice(format!("{} «{name}»: {e}", kind.noun()));
                        self.screen_errors.insert(source, e);
                    }
                    (None, Err(_)) => {}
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

    /// Tamaño real de la imagen de una pantalla o una ventana, según el motor. Una ventana recién
    /// elegida se encaja a él en todas sus escenas; si después cambia de tamaño, el compositor
    /// estira la imagen al rect del elemento (volver a encajarla queda pendiente).
    pub(super) fn source_size(&mut self, source: Id, width: u32, height: u32) {
        if !self.fit_pending.remove(&source) {
            return;
        }
        if let Err(e) = self.edit(|d| d.fit_to_size(&source, width, height)) {
            self.notice(e);
        }
    }

    pub(super) fn source_name(&self, id: &str) -> String {
        self.doc
            .source(id)
            .map_or_else(|| id.to_string(), |s| s.name.clone())
    }
}
