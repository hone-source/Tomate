//! Conexión de la cuenta de Twitch (regla 17): flujo de código de dispositivo con un cliente público,
//! sin puerto de escucha ni secreto de cliente. El usuario autoriza en twitch.tv/activate (la UI la
//! abre en su ventana de Twitch, con la sesión web del chat, o en el navegador del sistema). Con el
//! token, el servicio trae la cuenta y su stream key y lo revoca al momento: no se guarda ninguna
//! sesión OAuth.
//!
//! Todo corre en un hilo propio, porque las llamadas bloquean (regla 15). El token y la key nunca
//! se registran. Las llamadas a la API viven en [`api`], el único módulo que conoce el cliente
//! HTTP.

mod api;

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use tomate_protocol::engine::Secret;

use self::api::{Api, Poll};

/// Client ID de la aplicación de Jito en dev.twitch.tv (cliente público: no es un secreto).
/// `TOMATE_TWITCH_CLIENT_ID` lo sustituye.
const CLIENT_ID: &str = "0o6syejnhxq8vnkp27f30u45uxbm55";

/// Client ID que se usa: el de `TOMATE_TWITCH_CLIENT_ID` o, si no está, [`CLIENT_ID`].
pub fn client_id_from_env() -> Option<String> {
    std::env::var("TOMATE_TWITCH_CLIENT_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| (!CLIENT_ID.is_empty()).then(|| CLIENT_ID.to_string()))
}

/// Aviso del servicio al núcleo, con el intento al que corresponde.
#[derive(Debug)]
pub enum TwitchEvent {
    /// Código que el usuario introduce en `verification_uri`. No es un token: solo vale junto al
    /// código de dispositivo, que no sale de este hilo.
    Pending {
        attempt: u64,
        user_code: String,
        verification_uri: String,
    },
    /// Cuenta conectada; el token ya está revocado.
    Done {
        attempt: u64,
        login: String,
        display_name: String,
        key: Secret,
    },
    Failed {
        attempt: u64,
        reason: String,
    },
}

enum Op {
    Connect(u64),
    Cancel,
}

/// Qué hacer al terminar o interrumpir una conexión.
enum Flow {
    Idle,
    Next(Op),
    Exit,
}

pub struct TwitchService {
    /// Sin Client ID no hay hilo.
    tx: Option<mpsc::Sender<Op>>,
}

impl TwitchService {
    pub fn spawn(
        client_id: Option<String>,
        notify: impl Fn(TwitchEvent) + Send + 'static,
    ) -> TwitchService {
        let Some(client_id) = client_id else {
            return TwitchService { tx: None };
        };
        let (tx, rx) = mpsc::channel::<Op>();
        thread::Builder::new()
            .name("twitch".into())
            .spawn(move || {
                let api = Api::new(client_id);
                let mut next = None;
                loop {
                    let op = match next.take() {
                        Some(op) => op,
                        None => match rx.recv() {
                            Ok(op) => op,
                            Err(_) => break,
                        },
                    };
                    let Op::Connect(attempt) = op else {
                        continue;
                    };
                    match connect(&api, &rx, &notify, attempt) {
                        Flow::Idle => {}
                        Flow::Next(op) => next = Some(op),
                        Flow::Exit => break,
                    }
                }
            })
            .expect("lanzar el hilo de Twitch");
        TwitchService { tx: Some(tx) }
    }

    /// Hay Client ID: se puede conectar una cuenta.
    pub fn available(&self) -> bool {
        self.tx.is_some()
    }

    /// Empieza una conexión; una en curso se abandona.
    pub fn connect(&self, attempt: u64) -> Result<(), String> {
        let tx = self.tx.as_ref().ok_or(
            "Falta el Client ID de la aplicación de Twitch (TOMATE_TWITCH_CLIENT_ID)".to_string(),
        )?;
        tx.send(Op::Connect(attempt))
            .map_err(|_| "El servicio de Twitch no está en marcha".to_string())
    }

    pub fn cancel(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Op::Cancel);
        }
    }
}

/// Una conexión entera: código, espera a que el usuario lo introduzca, cuenta, key y revocación.
/// Una orden que llega mientras se espera la interrumpe.
fn connect(api: &Api, rx: &mpsc::Receiver<Op>, notify: &dyn Fn(TwitchEvent), attempt: u64) -> Flow {
    let fail = |reason: String| {
        notify(TwitchEvent::Failed { attempt, reason });
        Flow::Idle
    };
    let code = match api.device_code() {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    // La UI abre esta página (en su ventana o en el navegador): solo se acepta la de Twitch por
    // HTTPS.
    let verification_uri = if code.verification_uri.starts_with("https://www.twitch.tv/") {
        code.verification_uri.clone()
    } else {
        api::ACTIVATE_URL.to_string()
    };
    notify(TwitchEvent::Pending {
        attempt,
        user_code: code.user_code.clone(),
        verification_uri,
    });
    let deadline = Instant::now() + Duration::from_secs(code.expires_in);
    let mut interval = Duration::from_secs(code.interval.max(1));
    let expired = || fail("el código caducó; vuelve a conectar la cuenta".into());
    let token = loop {
        match rx.recv_timeout(interval) {
            Ok(op) => return Flow::Next(op),
            Err(RecvTimeoutError::Disconnected) => return Flow::Exit,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= deadline {
            return expired();
        }
        match api.poll(&code.device_code) {
            Ok(Poll::Token(token)) => break token,
            Ok(Poll::Pending | Poll::Unreachable) => {}
            Ok(Poll::SlowDown) => interval += Duration::from_secs(5),
            Ok(Poll::Denied) => return fail("se denegó la autorización en Twitch".into()),
            Ok(Poll::Expired) => return expired(),
            Err(e) => return fail(e),
        }
    };
    let result = api
        .user(&token)
        .and_then(|user| api.stream_key(&token, &user.id).map(|key| (user, key)));
    if let Err(e) = api.revoke(&token) {
        eprintln!("[tomate-core] revocar el token de Twitch: {e}");
    }
    match result {
        Ok((user, key)) => notify(TwitchEvent::Done {
            attempt,
            login: user.login,
            display_name: user.display_name,
            key,
        }),
        Err(reason) => notify(TwitchEvent::Failed { attempt, reason }),
    }
    Flow::Idle
}
