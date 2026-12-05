//! Almacén de secretos del sistema con oo7 (regla 9, spike 3): Secret Service fuera de Flatpak y
//! portal Secret con archivo cifrado dentro. Los TOML solo guardan una referencia opaca; el ítem
//! del llavero se busca por el atributo [`ATTRIBUTE`] con esa referencia. Los valores nunca se
//! registran.
//!
//! Las operaciones corren en un hilo propio, porque pueden bloquear (desbloqueo del llavero,
//! portal) y el núcleo no debe esperar. El llavero se abre una vez y se reutiliza.

use std::collections::HashMap;
use std::sync::mpsc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use oo7::Keyring;
use tomate_protocol::engine::Secret;

/// Atributo del ítem que guarda la referencia.
pub const ATTRIBUTE: &str = "tomate-key-ref";

/// Resultado de una operación: el secreto en las búsquedas, nada en el resto.
pub type Done = Box<dyn FnOnce(Result<Option<Secret>, String>) + Send>;

enum Op {
    Store {
        reference: String,
        label: String,
        value: Secret,
    },
    Lookup {
        reference: String,
    },
    Delete {
        reference: String,
    },
}

pub struct SecretStore {
    tx: mpsc::Sender<(Op, Done)>,
}

impl SecretStore {
    pub fn spawn() -> SecretStore {
        let (tx, rx) = mpsc::channel::<(Op, Done)>();
        thread::Builder::new()
            .name("secretos".into())
            .spawn(move || {
                let mut keyring: Option<Keyring> = None;
                for (op, done) in rx {
                    done(oo7::zbus::block_on(run(&mut keyring, op)));
                }
            })
            .expect("lanzar el hilo de secretos");
        SecretStore { tx }
    }

    /// Referencia nueva y opaca para un destino.
    pub fn new_reference(destination: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("{destination}-{nanos:x}")
    }

    pub fn store(&self, reference: String, label: String, value: Secret, done: Done) {
        self.send(
            Op::Store {
                reference,
                label,
                value,
            },
            done,
        );
    }

    /// Devuelve `Ok(None)` si no hay ningún ítem con esa referencia.
    pub fn lookup(&self, reference: String, done: Done) {
        self.send(Op::Lookup { reference }, done);
    }

    pub fn delete(&self, reference: String, done: Done) {
        self.send(Op::Delete { reference }, done);
    }

    fn send(&self, op: Op, done: Done) {
        if let Err(mpsc::SendError((_, done))) = self.tx.send((op, done)) {
            done(Err("el almacén de secretos no está disponible".into()));
        }
    }
}

async fn run(keyring: &mut Option<Keyring>, op: Op) -> Result<Option<Secret>, String> {
    if keyring.is_none() {
        let k = Keyring::new()
            .await
            .map_err(|e| format!("abrir el almacén de secretos: {e}"))?;
        *keyring = Some(k);
    }
    let k = keyring.as_ref().unwrap();
    let result = match op {
        Op::Store {
            reference,
            label,
            value,
        } => k
            .create_item(
                &label,
                &attributes(&reference),
                value.expose().to_string(),
                true,
            )
            .await
            .map(|_| None)
            .map_err(|e| format!("guardar la stream key: {e}")),
        Op::Lookup { reference } => lookup(k, &reference).await,
        Op::Delete { reference } => k
            .delete(&attributes(&reference))
            .await
            .map(|_| None)
            .map_err(|e| format!("borrar la stream key: {e}")),
    };
    // Si el llavero se cerró o se bloqueó por fuera, se reabre en la siguiente operación.
    if result.is_err() {
        *keyring = None;
    }
    result
}

async fn lookup(k: &Keyring, reference: &str) -> Result<Option<Secret>, String> {
    let items = k
        .search_items(&attributes(reference))
        .await
        .map_err(|e| format!("buscar la stream key: {e}"))?;
    let Some(item) = items.first() else {
        return Ok(None);
    };
    if item.is_locked().await.unwrap_or(false) {
        item.unlock()
            .await
            .map_err(|e| format!("desbloquear el llavero: {e}"))?;
    }
    let secret = item
        .secret()
        .await
        .map_err(|e| format!("leer la stream key: {e}"))?;
    let text = String::from_utf8(secret.as_bytes().to_vec())
        .map_err(|_| "la stream key guardada no es texto".to_string())?;
    Ok(Some(Secret::new(text)))
}

fn attributes(reference: &str) -> HashMap<&str, &str> {
    HashMap::from([(ATTRIBUTE, reference)])
}
