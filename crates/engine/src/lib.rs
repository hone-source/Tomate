//! Motor GStreamer. Ningún tipo de GStreamer aparece en su interfaz pública (regla 1): se maneja
//! solo con los mensajes de `tomate_protocol::engine` por el canal que le entrega el núcleo.

mod apps;
mod browser;
mod ctx;
mod destination;
mod output;
mod preview;
mod probe;
mod production;
mod reconcile;
mod scene;
mod source;

use std::os::fd::OwnedFd;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gstreamer as gst;
use tomate_protocol::engine::{CoreToEngine, EngineToCore};
use tomate_protocol::{HEARTBEAT_INTERVAL_MS, PROTOCOL_VERSION, wire};

use crate::ctx::{Ctx, Event, log};
use crate::reconcile::Engine;

/// Ejecuta el motor sobre su extremo del canal interno hasta que el núcleo lo cierre o pida
/// `Shutdown`.
pub fn run(channel: OwnedFd) -> ExitCode {
    if let Err(e) = gst::init() {
        log(format!("no se pudo iniciar GStreamer: {e}"));
        return ExitCode::from(1);
    }
    let (tx, mut rx) = match wire::split(channel) {
        Ok(p) => p,
        Err(e) => {
            log(format!("canal inválido: {e}"));
            return ExitCode::from(1);
        }
    };
    let tx = Arc::new(tx);

    // Handshake con versión exacta (sección 7).
    let hello = EngineToCore::Hello {
        version: PROTOCOL_VERSION.into(),
    };
    if let Err(e) = tx.send(&hello) {
        log(format!("handshake: {e}"));
        return ExitCode::from(2);
    }
    match rx.recv::<CoreToEngine>() {
        Ok(Some((CoreToEngine::Hello { version }, _))) if version == PROTOCOL_VERSION => {}
        Ok(Some((CoreToEngine::Hello { version }, _))) => {
            log(format!(
                "versión del núcleo «{version}» distinta de la del motor «{PROTOCOL_VERSION}»"
            ));
            return ExitCode::from(2);
        }
        Ok(other) => {
            log(format!("handshake: se esperaba Hello y llegó {other:?}"));
            return ExitCode::from(2);
        }
        Err(e) => {
            log(format!("handshake: {e}"));
            return ExitCode::from(2);
        }
    }

    let caps = probe::probe();
    if caps.video_path.is_some() && !caps.web_alpha {
        log(
            "vacompositor sin alfa por píxel (falta el plugin parcheado, `tools/gst-va`): las \
             fuentes web se verán opacas",
        );
    }
    log(format!(
        "ruta de vídeo {:?}, encoders {:?}{}",
        caps.video_path,
        caps.video_encoders,
        if caps.missing.is_empty() {
            String::new()
        } else {
            format!(", faltan {:?}", caps.missing)
        }
    ));
    let _ = tx.send(&EngineToCore::Capabilities(caps.clone()));

    let (ev_tx, ev_rx) = mpsc::channel();
    let ctx = Ctx::new(tx.clone(), ev_tx.clone());
    thread::Builder::new()
        .name("ipc-lector".into())
        .spawn(move || {
            loop {
                match rx.recv::<CoreToEngine>() {
                    Ok(Some((msg, fds))) => {
                        if ev_tx.send(Event::Core(msg, fds)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = ev_tx.send(Event::CoreClosed(None));
                        break;
                    }
                    Err(e) => {
                        let _ = ev_tx.send(Event::CoreClosed(Some(e.to_string())));
                        break;
                    }
                }
            }
        })
        .expect("lanzar el hilo lector");

    let mut engine = Engine::new(ctx.clone(), caps);
    // El latido sale del hilo de control: si este se cuelga, el núcleo deja de recibirlos y lo
    // reinicia.
    let interval = Duration::from_millis(HEARTBEAT_INTERVAL_MS);
    let mut last_beat = Instant::now();
    loop {
        let now = Instant::now();
        if now.duration_since(last_beat) >= interval {
            ctx.send(&EngineToCore::Heartbeat);
            last_beat = now;
        }
        let mut wait = (last_beat + interval).saturating_duration_since(now);
        if let Some(t) = engine.next_deadline() {
            wait = wait.min(t.saturating_duration_since(now));
        }
        match ev_rx.recv_timeout(wait) {
            Ok(Event::Core(CoreToEngine::Shutdown, _)) => {
                log("el núcleo pide terminar");
                break;
            }
            Ok(Event::CoreClosed(reason)) => {
                log(format!(
                    "el núcleo cerró el canal{}",
                    reason.map(|r| format!(": {r}")).unwrap_or_default()
                ));
                break;
            }
            Ok(ev) => engine.handle(ev),
            Err(mpsc::RecvTimeoutError::Timeout) => engine.tick(),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    engine.shutdown();
    ExitCode::SUCCESS
}
