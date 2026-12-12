//! Enlace de medios con el motor (sección 7 de `docs/Arquitectura.md`). El motor declara las vistas
//! y pide recargas; los frames, el audio y el estado de cada vista vuelven por el
//! [`Outbox`](crate::outbox::Outbox). Cada enlace nuevo sustituye al anterior.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::thread;

use tomate_protocol::PROTOCOL_VERSION;
use tomate_protocol::browser::{BrowserToEngine, EngineToBrowser};
use tomate_protocol::wire;

use crate::log::log;
use crate::outbox::outbox;
use crate::shm_pool;
use crate::ui_thread::{self, Command};

/// Abre el enlace que entrega el núcleo y lanza su lector.
pub fn connect(fd: OwnedFd) {
    let (tx, mut rx) = match wire::split(fd) {
        Ok(p) => p,
        Err(e) => {
            log(format!("enlace con el motor: {e}"));
            return;
        }
    };
    if let Err(e) = tx.send(&BrowserToEngine::Hello {
        version: PROTOCOL_VERSION.into(),
    }) {
        log(format!("enlace con el motor: {e}"));
        return;
    }
    let generation = outbox().attach(Arc::new(tx));
    log(format!("enlace con el motor (generación {generation})"));
    thread::Builder::new()
        .name(format!("lector-motor-{generation}"))
        .spawn(move || {
            let mut greeted = false;
            loop {
                match rx.recv::<EngineToBrowser>() {
                    Ok(Some((EngineToBrowser::Hello { version }, _))) => {
                        if version != PROTOCOL_VERSION {
                            log(format!(
                                "versión del motor «{version}» distinta de «{PROTOCOL_VERSION}»"
                            ));
                            break;
                        }
                        greeted = true;
                    }
                    Ok(Some(_)) if !greeted => {
                        log("el motor no empezó el enlace con Hello");
                        break;
                    }
                    Ok(Some((EngineToBrowser::Views(v), _))) => ui_thread::push(Command::Views(v)),
                    Ok(Some((EngineToBrowser::Reload { view }, _))) => {
                        ui_thread::push(Command::Reload(view))
                    }
                    Ok(Some((EngineToBrowser::FrameDone { slot, .. }, _))) => {
                        shm_pool::release(slot)
                    }
                    Ok(None) => break,
                    Err(e) => {
                        log(format!("enlace con el motor: {e}"));
                        break;
                    }
                }
            }
            outbox().detach(generation);
            log(format!(
                "enlace con el motor cerrado (generación {generation})"
            ));
        })
        .expect("lanzar el lector del motor");
}
