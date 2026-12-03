//! Canales del browser-host: control con el núcleo (handshake, latidos, entrega del enlace de
//! medios) y enlace de medios con el motor (vistas deseadas de ida; frames, audio y estado de
//! vuelta). Ningún callback de CEF se bloquea en el socket: dejan el mensaje en [`Outbox`] y un
//! hilo propio lo envía.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use tomate_protocol::browser::{
    BrowserToCore, BrowserToEngine, CoreToBrowser, EngineToBrowser, Frame, ViewSpec,
};
use tomate_protocol::engine::Id;
use tomate_protocol::wire::{self, Receiver, Sender};
use tomate_protocol::{HEARTBEAT_INTERVAL_MS, PROTOCOL_VERSION};

/// Registro en stderr. Las URLs se registran solo con [`origin`]: pueden llevar tokens.
pub fn log(msg: impl AsRef<str>) {
    eprintln!("[tomate-browser-host] {}", msg.as_ref());
}

/// Esquema y anfitrión de una URL, sin ruta ni query.
pub fn origin(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            // Sin credenciales de usuario en el registro.
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("{scheme}://{host}")
        }
        None => "(URL sin esquema)".into(),
    }
}

pub fn mono_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// Órdenes para el hilo UI de CEF, que las recoge en su tick.
pub enum Command {
    Views(Vec<ViewSpec>),
    Reload(Id),
    Quit,
}

pub struct Shared {
    pub commands: Mutex<VecDeque<Command>>,
    /// Último tick del hilo UI (ns monotónicos); 0 mientras CEF arranca.
    pub ui_tick_ns: AtomicU64,
    started_ns: u64,
    pub outbox: Outbox,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub fn shared() -> &'static Shared {
    SHARED.get_or_init(|| Shared {
        commands: Mutex::new(VecDeque::new()),
        ui_tick_ns: AtomicU64::new(0),
        started_ns: mono_ns(),
        outbox: Outbox::default(),
    })
}

pub fn push_command(c: Command) {
    shared().commands.lock().unwrap().push_back(c);
}

// ───────────────────────── Salida hacia el motor ─────────────────────────

#[derive(Default)]
struct Out {
    /// Enlace actual con su generación.
    link: Option<(u64, Arc<Sender>)>,
    /// Último frame pendiente de cada vista: uno nuevo sustituye al anterior (se cuenta como
    /// descartado). Nunca se acumula vídeo.
    frames: HashMap<Id, (Frame, OwnedFd)>,
    /// Audio y estados, en orden y sin pérdidas mientras haya enlace.
    queue: VecDeque<BrowserToEngine>,
}

#[derive(Default)]
pub struct Outbox {
    st: Mutex<Out>,
    cv: Condvar,
    next_gen: AtomicU64,
    pub frames_sent: AtomicU64,
    pub frames_dropped: AtomicU64,
}

impl Outbox {
    /// Deja un frame para enviar. Sin enlace se descarta (el descriptor se cierra).
    pub fn frame(&self, frame: Frame, fd: OwnedFd) {
        let mut st = self.st.lock().unwrap();
        if st.link.is_none() {
            return;
        }
        if st.frames.insert(frame.view.clone(), (frame, fd)).is_some() {
            self.frames_dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.cv.notify_one();
    }

    /// Deja un mensaje sin descriptor (audio, estado). Sin enlace se descarta: al llegar un enlace
    /// nuevo el motor declara sus vistas y se le reenvía el estado de cada una.
    pub fn message(&self, msg: BrowserToEngine) {
        let mut st = self.st.lock().unwrap();
        if st.link.is_none() {
            return;
        }
        st.queue.push_back(msg);
        self.cv.notify_one();
    }

    fn attach(&self, tx: Arc<Sender>) -> u64 {
        let generation = self.next_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let mut st = self.st.lock().unwrap();
        st.link = Some((generation, tx));
        st.frames.clear();
        st.queue.clear();
        self.cv.notify_one();
        generation
    }

    fn detach(&self, generation: u64) {
        let mut st = self.st.lock().unwrap();
        if st.link.as_ref().is_some_and(|(g, _)| *g == generation) {
            st.link = None;
            st.frames.clear();
            st.queue.clear();
        }
    }

    fn run_sender(&self) {
        loop {
            let (generation, tx, queue, frames) = {
                let mut st = self.st.lock().unwrap();
                while st.link.is_none() || (st.frames.is_empty() && st.queue.is_empty()) {
                    st = self.cv.wait(st).unwrap();
                }
                let (g, tx) = st.link.clone().unwrap();
                let queue: Vec<_> = st.queue.drain(..).collect();
                let frames: Vec<_> = st.frames.drain().map(|(_, f)| f).collect();
                (g, tx, queue, frames)
            };
            let mut result = Ok(());
            for msg in &queue {
                result = result.and_then(|_| tx.send(msg));
            }
            for (frame, fd) in frames {
                if result.is_err() {
                    break;
                }
                result = tx.send_with_fds(&BrowserToEngine::Frame(frame), &[fd.as_fd()]);
                if result.is_ok() {
                    self.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
            }
            if let Err(e) = result {
                log(format!("enlace con el motor cerrado al enviar: {e}"));
                self.detach(generation);
            }
        }
    }
}

// ───────────────────────── Control con el núcleo ─────────────────────────

/// Handshake con versión exacta sobre el canal de control (sección 7).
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

/// Arranca el lector del canal de control, los latidos y el emisor hacia el motor.
pub fn start(tx: Arc<Sender>, mut rx: Receiver) {
    thread::Builder::new()
        .name("emisor-motor".into())
        .spawn(|| shared().outbox.run_sender())
        .expect("lanzar el emisor");

    // El latido refleja la salud del hilo UI de CEF: si deja de hacer ticks, el núcleo deja de
    // recibir latidos y reinicia el proceso. Mientras CEF arranca se late sin condición.
    let beat_tx = tx.clone();
    thread::Builder::new()
        .name("latidos".into())
        .spawn(move || {
            let sh = shared();
            loop {
                thread::sleep(Duration::from_millis(HEARTBEAT_INTERVAL_MS));
                let now = mono_ns();
                let tick = sh.ui_tick_ns.load(Ordering::Relaxed);
                let alive = if tick == 0 {
                    now.saturating_sub(sh.started_ns) < 20_000_000_000
                } else {
                    now.saturating_sub(tick) < 2_000_000_000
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
                        Some(fd) => connect_engine(fd),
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
            push_command(Command::Quit);
        })
        .expect("lanzar el lector de control");
}

// ───────────────────────── Enlace de medios con el motor ─────────────────────────

fn connect_engine(fd: OwnedFd) {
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
    let generation = shared().outbox.attach(Arc::new(tx));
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
                    Ok(Some((EngineToBrowser::Views(v), _))) => push_command(Command::Views(v)),
                    Ok(Some((EngineToBrowser::Reload { view }, _))) => {
                        push_command(Command::Reload(view))
                    }
                    Ok(None) => break,
                    Err(e) => {
                        log(format!("enlace con el motor: {e}"));
                        break;
                    }
                }
            }
            shared().outbox.detach(generation);
            log(format!(
                "enlace con el motor cerrado (generación {generation})"
            ));
        })
        .expect("lanzar el lector del motor");
}
