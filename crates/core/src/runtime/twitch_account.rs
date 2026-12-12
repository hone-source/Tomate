//! Cuenta de Twitch (regla 17): conectar, cancelar y adoptar lo que trae el servicio. Con la
//! cuenta conectada, el canal del chat pasa a ser el suyo y su stream key va al destino de Twitch
//! (que se crea si no hay ninguno) por el mismo camino que una key introducida a mano.

use tomate_protocol::engine::Secret;

use super::Core;
use crate::client::TwitchConnection;
use crate::model::Outcome;
use crate::services::twitch::TwitchEvent;

impl Core {
    pub(super) fn connect_twitch(&mut self) -> Outcome {
        self.twitch_attempt += 1;
        self.twitch.connect(self.twitch_attempt)?;
        self.twitch_connection = TwitchConnection::Requesting;
        Ok(None)
    }

    pub(super) fn cancel_twitch(&mut self) {
        if self.twitch_connection != TwitchConnection::Idle {
            self.twitch.cancel();
            self.twitch_connection = TwitchConnection::Idle;
        }
    }

    pub(super) fn twitch_event(&mut self, ev: TwitchEvent) {
        let attempt = match &ev {
            TwitchEvent::Pending { attempt, .. }
            | TwitchEvent::Done { attempt, .. }
            | TwitchEvent::Failed { attempt, .. } => *attempt,
        };
        // Avisos de una conexión cancelada o sustituida por otra.
        if attempt != self.twitch_attempt || self.twitch_connection == TwitchConnection::Idle {
            return;
        }
        match ev {
            TwitchEvent::Pending {
                user_code,
                verification_uri,
                ..
            } => {
                self.twitch_connection = TwitchConnection::Waiting {
                    user_code,
                    verification_uri,
                };
            }
            TwitchEvent::Done {
                login,
                display_name,
                key,
                ..
            } => {
                self.twitch_connection = TwitchConnection::Idle;
                self.twitch_connected(login, display_name, key);
            }
            TwitchEvent::Failed { reason, .. } => {
                self.twitch_connection = TwitchConnection::Idle;
                self.notice(format!("No se conectó la cuenta de Twitch: {reason}"));
            }
        }
    }

    fn twitch_connected(&mut self, login: String, display_name: String, key: Secret) {
        let account = if display_name.trim().is_empty() {
            login.clone()
        } else {
            display_name
        };
        let edited = self.edit(|d| {
            d.set_chat_channel(Some(login))?;
            d.settings.twitch_account = Some(account.clone());
            Ok(d.twitch_destination_id())
        });
        let destination = match edited {
            Ok(id) => id,
            Err(e) => {
                self.notice(format!("No se guardaron los datos de Twitch: {e}"));
                return;
            }
        };
        self.notice(format!(
            "Cuenta de Twitch «{account}» conectada: el chat muestra su canal"
        ));
        // `key_stored` avisa cuando la key queda guardada.
        if let Err(e) = self.set_key(destination, key) {
            self.notice(format!("No se guardó la stream key de Twitch: {e}"));
        }
    }
}
