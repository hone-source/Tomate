//! Llamadas a la API de Twitch con ureq. Es el único módulo que conoce el cliente HTTP y las URL
//! de Twitch, para poder cambiarlos sin tocar el resto. Bloquea: solo se llama desde el hilo del
//! servicio. Ningún error lleva el token ni la key.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use tomate_protocol::engine::Secret;
use ureq::http::Response;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, Body};

const DEVICE_URL: &str = "https://id.twitch.tv/oauth2/device";
const TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";
const REVOKE_URL: &str = "https://id.twitch.tv/oauth2/revoke";
const USERS_URL: &str = "https://api.twitch.tv/helix/users";
const STREAM_KEY_URL: &str = "https://api.twitch.tv/helix/streams/key";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Lo único que se pide: leer la stream key. La cuenta sale del propio token.
const SCOPES: &str = "channel:read:stream_key";
/// Página donde el usuario introduce el código, si Twitch no da otra.
pub const ACTIVATE_URL: &str = "https://www.twitch.tv/activate";
const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Api {
    agent: Agent,
    client_id: String,
}

/// Código del flujo de dispositivo. `device_code` no sale del hilo del servicio.
#[derive(Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Resultado de un sondeo del token.
pub enum Poll {
    /// El usuario aún no ha introducido el código.
    Pending,
    /// Twitch pide sondear más despacio.
    SlowDown,
    /// No se llegó a Twitch (red caída); se vuelve a intentar en el siguiente sondeo.
    Unreachable,
    Denied,
    Expired,
    Token(Secret),
}

#[derive(Deserialize)]
pub struct User {
    pub id: String,
    pub login: String,
    pub display_name: String,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

#[derive(Deserialize)]
struct StreamKey {
    stream_key: String,
}

#[derive(Deserialize)]
struct Data<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct ApiError {
    #[serde(default)]
    message: String,
}

impl Api {
    /// Cliente con los certificados del sistema y `ring` como proveedor criptográfico.
    pub fn new(client_id: String) -> Api {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(TIMEOUT))
            // Los 400 del sondeo son respuestas normales («authorization_pending»).
            .http_status_as_error(false)
            .user_agent(concat!("Jito/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent();
        Api { agent, client_id }
    }

    pub fn device_code(&self) -> Result<DeviceCode, String> {
        let resp = self
            .agent
            .post(DEVICE_URL)
            .send_form([("client_id", self.client_id.as_str()), ("scopes", SCOPES)])
            .map_err(unreachable)?;
        json(resp)
    }

    pub fn poll(&self, device_code: &str) -> Result<Poll, String> {
        let resp = self.agent.post(TOKEN_URL).send_form([
            ("client_id", self.client_id.as_str()),
            ("scopes", SCOPES),
            ("device_code", device_code),
            ("grant_type", DEVICE_GRANT),
        ]);
        let Ok(mut resp) = resp else {
            return Ok(Poll::Unreachable);
        };
        if resp.status().is_success() {
            let token: Token = resp.body_mut().read_json().map_err(invalid)?;
            return Ok(Poll::Token(Secret::new(token.access_token)));
        }
        let status = resp.status().as_u16();
        let message = error_message(&mut resp);
        Ok(match message.as_str() {
            "authorization_pending" => Poll::Pending,
            "slow_down" => Poll::SlowDown,
            m if m.contains("denied") => Poll::Denied,
            m if m.contains("expired") || m.contains("invalid device code") => Poll::Expired,
            m => return Err(rejected(status, m)),
        })
    }

    pub fn user(&self, token: &Secret) -> Result<User, String> {
        let resp = self
            .agent
            .get(USERS_URL)
            .header("Authorization", format!("Bearer {}", token.expose()))
            .header("Client-Id", &self.client_id)
            .call()
            .map_err(unreachable)?;
        let users: Data<User> = json(resp)?;
        users
            .data
            .into_iter()
            .next()
            .ok_or_else(|| "Twitch no devolvió la cuenta".into())
    }

    pub fn stream_key(&self, token: &Secret, user_id: &str) -> Result<Secret, String> {
        let resp = self
            .agent
            .get(STREAM_KEY_URL)
            .query("broadcaster_id", user_id)
            .header("Authorization", format!("Bearer {}", token.expose()))
            .header("Client-Id", &self.client_id)
            .call()
            .map_err(unreachable)?;
        let keys: Data<StreamKey> = json(resp)?;
        keys.data
            .into_iter()
            .next()
            .map(|k| Secret::new(k.stream_key))
            .ok_or_else(|| "Twitch no devolvió la stream key".into())
    }

    /// Invalida el token: Jito no conserva ninguna sesión OAuth.
    pub fn revoke(&self, token: &Secret) -> Result<(), String> {
        let mut resp = self
            .agent
            .post(REVOKE_URL)
            .send_form([
                ("client_id", self.client_id.as_str()),
                ("token", token.expose()),
            ])
            .map_err(unreachable)?;
        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status().as_u16();
            Err(rejected(status, &error_message(&mut resp)))
        }
    }
}

fn json<T: DeserializeOwned>(mut resp: Response<Body>) -> Result<T, String> {
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        return Err(rejected(status, &error_message(&mut resp)));
    }
    resp.body_mut().read_json().map_err(invalid)
}

/// Mensaje de error que da Twitch en el cuerpo, si lo hay.
fn error_message(resp: &mut Response<Body>) -> String {
    resp.body_mut()
        .read_json::<ApiError>()
        .map(|e| e.message)
        .unwrap_or_default()
}

fn rejected(status: u16, message: &str) -> String {
    if message.is_empty() {
        format!("Twitch respondió con el error {status}")
    } else {
        format!("Twitch respondió con el error {status} ({message})")
    }
}

fn unreachable(e: ureq::Error) -> String {
    format!("no se pudo conectar con Twitch: {e}")
}

fn invalid(e: ureq::Error) -> String {
    format!("respuesta de Twitch no válida: {e}")
}
