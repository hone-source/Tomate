//! Supervisor de un destino: crea su salida, la vigila y, si falla, espera con retroceso
//! exponencial y variación aleatoria y la vuelve a crear (sección 8). Los encoders de `P` no se
//! detienen, y mientras la salida no está conectada no se le entrega ni se acumula vídeo.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use tomate_protocol::engine::{
    AudioEncoding, DestinationState, Id, ObjectRef, ObjectState, Rev, Secret, VideoEncoding,
};

use crate::ctx::{Ctx, log};
use crate::production::Router;

use self::output::Output;

pub(crate) mod output;

const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
/// Tope por defecto de la espera entre intentos. Provisional: la sección 8 deja el valor por
/// decidir (con 30 s, una caída de 20 s tardó 36 s en recuperarse en el spike 2).
pub(crate) const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(10);
/// Plazo para que el servidor responda al conectar (un segundo más que el `timeout` de
/// `rtmp2sink`).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// En vivo durante este tiempo, la espera vuelve al valor inicial.
const STABLE: Duration = Duration::from_secs(20);

pub(crate) struct DestParams {
    pub id: Id,
    pub rev: Rev,
    pub url: String,
    pub key: Option<Secret>,
    pub venc: VideoEncoding,
    pub aenc: AudioEncoding,
    /// Lleva la pista VOD.
    pub vod: bool,
    pub max_backoff: Duration,
}

pub(crate) struct DestHandle {
    pub rev: Rev,
    pub venc: VideoEncoding,
    pub aenc: AudioEncoding,
    pub vod: bool,
    stop: Arc<AtomicBool>,
}

impl DestHandle {
    /// Pide al supervisor que pare. No espera: un intento de conexión en curso puede tardar
    /// hasta el `timeout` de `rtmp2sink` y el hilo de control no debe bloquearse.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn spawn(
    ctx: Arc<Ctx>,
    router: Arc<Router>,
    base: gst::ClockTime,
    p: DestParams,
) -> DestHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = DestHandle {
        rev: p.rev,
        venc: p.venc.clone(),
        aenc: p.aenc.clone(),
        vod: p.vod,
        stop: stop.clone(),
    };
    let name = format!("destino-{}", p.id);
    thread::Builder::new()
        .name(name)
        .spawn(move || run(ctx, router, base, p, stop))
        .expect("lanzar el hilo del destino");
    handle
}

#[derive(Debug, PartialEq)]
enum ErrClass {
    Recoverable,
    Fatal,
}

/// Clasificación del error de una salida RTMP. Solo hay evidencia medida de los casos
/// recuperables (spike 2: conexión rechazada, cierre por el servidor, atasco). La lista de no
/// recuperables es una HIPÓTESIS sin comprobar con un servidor real.
///
/// Twitch (medido el 2 de diciembre de 2026) no da ningún error de autenticación con una stream
/// key inválida: cierra la conexión al recibir `publish`. Con la key correcta hace lo mismo justo
/// después de una reconexión, mientras conserva la sesión anterior, y lo acepta al cabo de pocos
/// intentos. Por eso ese rechazo es recuperable: no distingue una key mala.
fn classify(err: &gst::glib::Error, debug: Option<&str>) -> (ErrClass, String) {
    let text = format!("{err} {}", debug.unwrap_or("")).to_lowercase();
    let fatal = [
        "badname",
        "authenticat",
        "not authorized",
        "unauthorized",
        "forbidden",
        "invalid stream key",
    ]
    .iter()
    .any(|p| text.contains(p));
    let class = if fatal {
        ErrClass::Fatal
    } else {
        ErrClass::Recoverable
    };
    (class, format!("{err} [{}]", debug.unwrap_or("")))
}

/// Texto para el núcleo y la UI. El rechazo de `publish` se explica con sus dos causas posibles.
fn readable(reason: String) -> String {
    if reason.contains("'publish' cmd failed") {
        "el servidor rechazó la publicación: comprueba la stream key, o espera a que cierre la \
         sesión anterior"
            .into()
    } else {
        reason
    }
}

/// Factor aleatorio en `[1 - span, 1 + span]`, sin dependencias: basta con los nanosegundos del
/// reloj de pared.
fn jitter(span: f64) -> f64 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    1.0 + span * ((n % 1000) as f64 / 1000.0 * 2.0 - 1.0)
}

fn run(
    ctx: Arc<Ctx>,
    router: Arc<Router>,
    base: gst::ClockTime,
    p: DestParams,
    stop: Arc<AtomicBool>,
) {
    let object = ObjectRef::Destination(p.id.clone());
    let report = |state: DestinationState| {
        if !stop.load(Ordering::Relaxed) {
            ctx.status(object.clone(), p.rev, ObjectState::Destination(state));
        }
    };
    let location = match &p.key {
        Some(k) => format!("{}/{}", p.url.trim_end_matches('/'), k.expose()),
        None => p.url.clone(),
    };
    // Los mensajes de error de GStreamer podrían incluir la URL completa.
    let redact = |s: String| match &p.key {
        Some(k) if !k.expose().is_empty() => s.replace(k.expose(), "***"),
        _ => s,
    };
    let name = p.id.to_string();
    let mut backoff = INITIAL_BACKOFF;
    let mut attempt = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let Some((vcaps, acaps, vod_caps)) = router.caps(&p.venc, &p.aenc, p.vod) else {
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        attempt += 1;
        log(format!(
            "«{name}»: conectando a {} (intento {attempt})",
            p.url
        ));
        report(DestinationState::Connecting { attempt });
        let failure: Option<(ErrClass, String)> = match Output::new(
            &name,
            &location,
            &vcaps,
            &acaps,
            vod_caps.as_ref(),
            p.venc.clone(),
            p.aenc.clone(),
            ctx.clock.clone(),
            base,
        ) {
            Err(e) => Some((ErrClass::Recoverable, e)),
            Ok(out) => {
                let bus = out.pipeline.bus().unwrap();
                // Con `async-connect=true` la conexión empieza al pasar a READY, sin esperar al
                // primer buffer; los errores llegan por el bus.
                let failure = if let Err(e) = out.pipeline.set_state(gst::State::Playing) {
                    Some(pop_error(&bus).unwrap_or((
                        ErrClass::Recoverable,
                        format!("la salida no pasó a PLAYING: {e:?}"),
                    )))
                } else if let Err(f) = wait_connected(&out, &bus, &stop) {
                    Some(f)
                } else if stop.load(Ordering::Relaxed) {
                    None
                } else {
                    // Registrada solo tras conectar: durante la caída no se acumula vídeo.
                    router.register(out.clone());
                    let f = supervise(&out, &bus, &stop, |live_for| {
                        if live_for.is_zero() {
                            log(format!("«{name}»: en vivo"));
                            attempt = 0;
                            report(DestinationState::Live);
                        } else if live_for > STABLE {
                            backoff = INITIAL_BACKOFF;
                        }
                    });
                    router.deregister(&out);
                    f
                };
                let dropped = out.dropped.load(Ordering::Relaxed);
                if dropped > 0 {
                    log(format!(
                        "«{name}»: {dropped} frames descartados en esta conexión"
                    ));
                }
                let _ = out.pipeline.set_state(gst::State::Null);
                failure
            }
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let (class, reason) = failure.unwrap_or((ErrClass::Recoverable, "salida terminada".into()));
        let reason = redact(reason);
        log(format!("«{name}»: fallo {class:?}: {reason}"));
        // El registro conserva el texto de GStreamer; el núcleo y la UI reciben uno legible.
        let reason = readable(reason);
        if class == ErrClass::Fatal {
            report(DestinationState::Failed { reason });
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
            }
            break;
        }
        let wait = backoff.mul_f64(jitter(0.25));
        report(DestinationState::Reconnecting {
            attempt,
            retry_in_ms: wait.as_millis() as u64,
            reason,
        });
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
        }
        backoff = (backoff * 2).min(p.max_backoff);
    }
    log(format!("«{name}»: supervisor detenido"));
}

/// Vigila una salida conectada hasta que falla o se pide parar. `on_live` recibe el tiempo que
/// lleva en vivo (cero la primera vez que llega un buffer al sink).
fn supervise(
    out: &Output,
    bus: &gst::Bus,
    stop: &AtomicBool,
    mut on_live: impl FnMut(Duration),
) -> Option<(ErrClass, String)> {
    let mut live_since: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        if let Some(m) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(200),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        ) {
            return Some(failure(&m));
        }
        match live_since {
            None if out.delivered.load(Ordering::Relaxed) > 0 => {
                live_since = Some(Instant::now());
                on_live(Duration::ZERO);
            }
            Some(t) => on_live(t.elapsed()),
            None => {}
        }
        if out.stalled.load(Ordering::Relaxed) {
            return Some((
                ErrClass::Recoverable,
                "destino atascado: cola de vídeo por encima del límite".into(),
            ));
        }
    }
    None
}

/// Espera a que el servidor responda al handshake RTMP. `rtmp2sink` no avisa de la conexión;
/// sus estadísticas sí: `in-bytes-total` pasa de 0 en cuanto el servidor contesta (medido: ≤0,25 s
/// con un servidor local) y sigue en 0 si no hay servidor.
fn wait_connected(
    out: &Output,
    bus: &gst::Bus,
    stop: &AtomicBool,
) -> Result<(), (ErrClass, String)> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    while !stop.load(Ordering::Relaxed) {
        if let Some(m) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(100),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        ) {
            return Err(failure(&m));
        }
        if out.connected() {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err((
                ErrClass::Recoverable,
                format!("el servidor no respondió en {CONNECT_TIMEOUT:?}"),
            ));
        }
    }
    Ok(())
}

fn pop_error(bus: &gst::Bus) -> Option<(ErrClass, String)> {
    bus.pop_filtered(&[gst::MessageType::Error])
        .map(|m| failure(&m))
}

/// Fallo de la salida a partir de un mensaje de error o de fin de flujo del bus.
fn failure(m: &gst::Message) -> (ErrClass, String) {
    match m.view() {
        gst::MessageView::Error(e) => classify(&e.error(), e.debug().as_deref()),
        _ => (ErrClass::Recoverable, "fin de flujo inesperado".into()),
    }
}
