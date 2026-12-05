//! Destinos: habilitarlos leyendo antes su stream key del almacén de secretos, detenerlos y
//! guardar o borrar sus keys (regla 9). La key solo viaja de la UI al núcleo y del núcleo al motor.

use tomate_protocol::engine::{self as proto, ObjectRef, Secret};

use super::{Core, Input};
use crate::client::Id;
use crate::model::Outcome;
use crate::services::secrets::SecretStore;

impl Core {
    pub(super) fn is_enabled(&self, id: &str) -> bool {
        self.model
            .spec()
            .destinations
            .iter()
            .any(|d| d.id.0 == id && d.enabled)
    }

    pub(super) fn enable(&mut self, id: &str) -> Outcome {
        let d = self.doc.destination(id).ok_or("Destino desconocido")?;
        if self.is_enabled(id) || self.starting.contains_key(id) {
            return Ok(None);
        }
        let url = d.url.trim();
        let valid = ["rtmp://", "rtmps://"]
            .iter()
            .any(|p| url.len() > p.len() && url.starts_with(p));
        if !valid {
            return Err(format!(
                "La URL de «{}» no es válida: tiene que empezar por rtmp:// o rtmps://",
                d.name
            ));
        }
        let Some(reference) = d.key_ref.clone() else {
            return Err(format!(
                "Falta la stream key de «{}». Añádela en Ajustes › Destinos",
                d.name
            ));
        };
        self.start_seq += 1;
        let attempt = self.start_seq;
        self.starting.insert(id.to_string(), attempt);
        self.statuses
            .remove(&ObjectRef::Destination(proto::Id(id.to_string())));
        let (input, destination) = (self.input.clone(), id.to_string());
        self.secrets.lookup(
            reference,
            Box::new(move |result| {
                let _ = input.send(Input::KeyLoaded {
                    destination,
                    attempt,
                    result,
                });
            }),
        );
        Ok(None)
    }

    /// La key ya está en memoria: se entrega al motor y se habilita el destino (regla 9).
    pub(super) fn key_loaded(
        &mut self,
        id: Id,
        attempt: u64,
        result: Result<Option<Secret>, String>,
    ) {
        if self.starting.get(&id) != Some(&attempt) {
            return;
        }
        self.starting.remove(&id);
        let name = self
            .doc
            .destination(&id)
            .map_or_else(|| id.clone(), |d| d.name.clone());
        match result {
            Ok(Some(key)) => {
                let pid = proto::Id(id);
                self.host.set_key(pid.clone(), key);
                match self.model.set_enabled(&pid, true) {
                    Ok(true) => self.host.apply(self.model.spec().clone()),
                    Ok(false) => {}
                    Err(e) => {
                        self.host.forget_key(&pid);
                        self.notice(e.to_string());
                    }
                }
            }
            Ok(None) => {
                self.notice(format!(
                    "La stream key de «{name}» no está en el almacén de secretos. Vuelve a \
                     introducirla en Ajustes › Destinos"
                ));
                let _ = self.edit(|d| {
                    d.destination_mut(&id)?.key_ref = None;
                    Ok(())
                });
            }
            Err(e) => self.notice(format!("No se pudo iniciar «{name}»: {e}")),
        }
    }

    pub(super) fn disable(&mut self, id: &str) {
        self.starting.remove(id);
        let pid = proto::Id(id.to_string());
        if let Ok(true) = self.model.set_enabled(&pid, false) {
            self.host.apply(self.model.spec().clone());
        }
        self.host.forget_key(&pid);
    }

    pub(super) fn start_all(&mut self) -> Outcome {
        let pending: Vec<(Id, String, bool)> = self
            .doc
            .profiles
            .destinations
            .iter()
            .filter(|d| !self.is_enabled(&d.id) && !self.starting.contains_key(&d.id))
            .map(|d| (d.id.clone(), d.name.clone(), d.key_ref.is_some()))
            .collect();
        let live = self.model.is_live() || !self.starting.is_empty();
        if !live && !pending.iter().any(|(_, _, key)| *key) {
            return Err("Ningún destino tiene stream key. Añádela en Ajustes › Destinos".into());
        }
        let mut problems = Vec::new();
        for (id, name, key) in pending {
            if !key {
                problems.push(format!("«{name}» no tiene stream key"));
            } else if let Err(e) = self.enable(&id) {
                problems.push(e);
            }
        }
        Ok((!problems.is_empty()).then(|| format!("No se inicia todo: {}", problems.join("; "))))
    }

    pub(super) fn remove_destination(&mut self, id: &str) -> Outcome {
        let d = self.doc.destination(id).ok_or("Destino desconocido")?;
        if self.is_enabled(id) || self.starting.contains_key(id) {
            return Err(format!("Detén «{}» antes de quitarlo", d.name));
        }
        let reference = d.key_ref.clone();
        self.edit(|doc| {
            doc.profiles.destinations.retain(|d| d.id != id);
            Ok(())
        })?;
        if let Some(reference) = reference {
            self.delete_key(reference);
        }
        Ok(None)
    }

    /// Borra una key del almacén. Un fallo solo se avisa.
    pub(super) fn delete_key(&self, reference: String) {
        let input = self.input.clone();
        self.secrets.delete(
            reference,
            Box::new(move |r| {
                if let Err(e) = r {
                    let _ = input.send(Input::Notice(e));
                }
            }),
        );
    }

    pub(super) fn set_key(&mut self, destination: Id, key: Secret) -> Outcome {
        let value = key.expose().trim();
        if value.is_empty() {
            return Err("La stream key está vacía".into());
        }
        // Una key nunca lleva espacios ni es una URL: así se detecta haber pegado otra cosa.
        if value.contains("://") {
            return Err(
                "Eso parece una URL, no una stream key. La URL del servidor va en su propio campo"
                    .into(),
            );
        }
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("La stream key no puede tener espacios ni saltos de línea".into());
        }
        let d = self
            .doc
            .destination(&destination)
            .ok_or("Destino desconocido")?;
        let reference = d
            .key_ref
            .clone()
            .unwrap_or_else(|| SecretStore::new_reference(&destination));
        let label = format!("Tomate: stream key de «{}»", d.name);
        let input = self.input.clone();
        let r = reference.clone();
        self.secrets.store(
            reference,
            label,
            Secret::new(value.to_string()),
            Box::new(move |result| {
                let _ = input.send(Input::KeyStored {
                    destination,
                    reference: r,
                    result: result.map(|_| ()),
                });
            }),
        );
        Ok(None)
    }

    /// Una key guardada que ningún destino adopta se borra, para no dejarla huérfana en el
    /// llavero. El hilo de secretos atiende en orden, así que una búsqueda ya pedida con la
    /// referencia anterior se hace antes que su borrado.
    pub(super) fn key_stored(&mut self, id: Id, reference: String, result: Result<(), String>) {
        let Some(d) = self.doc.destination(&id) else {
            // El destino se quitó mientras se guardaba la key.
            if result.is_ok() {
                self.delete_key(reference);
            }
            return;
        };
        let name = d.name.clone();
        // Dos keys guardadas seguidas en un destino sin key llevan referencias distintas: la
        // última sustituye a la anterior.
        let previous = d.key_ref.clone().filter(|r| *r != reference);
        if let Err(e) = result {
            self.notice(format!("No se guardó la stream key de «{name}»: {e}"));
            return;
        }
        let live = self.is_enabled(&id) || self.starting.contains_key(&id);
        // Un destino nuevo con key pasa a `uses_key`; habilitado no puede estar sin key.
        let adopted = reference.clone();
        if let Err(e) = self.edit(|d| {
            d.destination_mut(&id)?.key_ref = Some(adopted);
            Ok(())
        }) {
            self.notice(e);
            self.delete_key(reference);
            return;
        }
        if let Some(previous) = previous {
            self.delete_key(previous);
        }
        self.notice(if live {
            format!(
                "Stream key de «{name}» guardada en el almacén de secretos. Se usará la próxima \
                 vez que inicies este destino"
            )
        } else {
            format!("Stream key de «{name}» guardada en el almacén de secretos")
        });
    }
}
