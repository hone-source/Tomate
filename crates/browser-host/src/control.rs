//! Canal de control con el núcleo (sección 7 de `docs/Arquitectura.md`): handshake con versión
//! exacta, latidos y entrega del enlace de medios con el motor.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tomate_protocol::browser::{BrowserToCore, CoreToBrowser};
use tomate_protocol::wire::{self, Receiver, Sender};
use tomate_protocol::{HEARTBEAT_INTERVAL_MS, PROTOCOL_VERSION};

use crate::clock::mono_ns;
use crate::engine_link;
use crate::log::log;
use crate::ui_thread::{self, Command};

/// Margen para el primer tick del hilo UI mientras CEF arranca.
const STARTUP_GRACE_NS: u64 = 20_000_000_000;
/// Tiempo sin ticks del hilo UI a partir del cual se deja de latir.
const UI_STALL_NS: u64 = 2_000_000_000;

/// Handshake con versión exacta sobre el canal de control.
pub fn handshake(channel: OwnedFd) -> Result<(Arc<Sender>, Receiver), String> {
    let (tx, mut rx) = wire::split(channel).map_err(|e| format!("canal de control: {e}"))?;
    match rx.recv::<CoreToBrowser>() {
        Ok(Some((CoreToBrowser::Hello { version }, _))) if version == PROTOCOL_VERSION => {}
        Ok(Some((CoreToBrowser::Hello { version }, _))) => {
            return Err(format!(
                "versión del núcleo «{version}» distinta de «{PROTOCOL_VERSION}»"
            ));
        }
        Ok(other) => return Err(format!("handshake: se esperaba Hello y llegó {other:?}")),
        Err(e) => return Err(format!("handshake: {e}")),
    }
    tx.send(&BrowserToCore::Hello {
        version: PROTOCOL_VERSION.into(),
    })
    .map_err(|e| format!("handshake: {e}"))?;
    Ok((Arc::new(tx), rx))
}

/// Arranca los latidos y el lector del canal de control.
pub fn start(tx: Arc<Sender>, mut rx: Receiver) {
    // El latido refleja la salud del hilo UI de CEF: si deja de hacer ticks, el núcleo deja de
    // recibir latidos y reinicia el proceso. Mientras CEF arranca se late sin condición.
    let started = mono_ns();
    let beat_tx = tx.clone();
    thread::Builder::new()
        .name("latidos".into())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(HEARTBEAT_INTERVAL_MS));
                let now = mono_ns();
                let alive = match ui_thread::last_tick_ns() {
                    None => now.saturating_sub(started) < STARTUP_GRACE_NS,
                    Some(tick) => now.saturating_sub(tick) < UI_STALL_NS,
                };
                if alive && beat_tx.send(&BrowserToCore::Heartbeat).is_err() {
                    break;
                }
            }
        })
        .expect("lanzar los latidos");

    thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            loop {
                match rx.recv::<CoreToBrowser>() {
                    Ok(Some((CoreToBrowser::EngineLink, fds))) => match fds.into_iter().next() {
                        Some(fd) => engine_link::connect(fd),
                        None => {
                            let _ = tx.send(&BrowserToCore::Error {
                                message: "EngineLink sin descriptor".into(),
                            });
                        }
                    },
                    Ok(Some((CoreToBrowser::Shutdown, _))) => {
                        log("el núcleo pide terminar");
                        break;
                    }
                    Ok(Some((CoreToBrowser::Heartbeat | CoreToBrowser::Hello { .. }, _))) => {}
                    Ok(None) => {
                        log("el núcleo cerró el canal");
                        break;
                    }
                    Err(e) => {
                        log(format!("canal de control: {e}"));
                        break;
                    }
                }
            }
            ui_thread::push(Command::Quit);
        })
        .expect("lanzar el lector de control");
}
