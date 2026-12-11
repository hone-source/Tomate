//! Supervisión genérica de un proceso hijo (reglas 5 y 6): el núcleo crea un socketpair, lanza el
//! hijo con un extremo como entrada estándar, hace el handshake con versión exacta e intercambia
//! latidos. Si el hijo muere o deja de latir, lo mata y lo relanza con espera creciente. Al
//! arrancar llama al gancho `on_start`, que reenvía el estado y publica el enlace bajo el cerrojo
//! de su dueño, y al terminar llama a `on_stop`.
//!
//! Lo que se envía al hijo pasa por un [`Link`]: una cola con un hilo escritor propio, para que ni
//! el núcleo ni el latido esperen nunca a un hijo que no lee.

use std::fmt::Debug;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tomate_protocol::wire::{self, Sender, WireError};
use tomate_protocol::{HEARTBEAT_INTERVAL_MS, HEARTBEAT_TIMEOUT_MS, PROTOCOL_VERSION};

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(10);
/// Un hijo que ha vivido esto se considera estable y la espera de reinicio vuelve al mínimo.
const STABLE_RUN: Duration = Duration::from_secs(30);

type Job = Box<dyn FnOnce(&Sender) -> Result<(), WireError> + Send>;

/// Canal de control hacia un hijo. Enviar solo pone el mensaje en una cola y vuelve al momento: un
/// hilo escritor propio hace la escritura, que se bloquea si el hijo deja de leer. Así ni el núcleo
/// ni el latido del supervisor esperan a un hijo congelado (sección 9): los latidos lo detectan, se
/// le mata y el escritor se libera al cerrarse el socket. La cola no tiene límite, pero solo crece
/// mientras el hijo no lee, y eso dura como mucho el plazo de los latidos.
#[derive(Clone)]
pub struct Link {
    jobs: mpsc::Sender<Job>,
}

impl Link {
    fn spawn(name: &'static str, tx: Sender) -> std::io::Result<Link> {
        let (jobs, rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name(format!("escritor-{name}"))
            .spawn(move || {
                for job in rx {
                    match job(&tx) {
                        Ok(()) => {}
                        // La trama puede haber quedado a medias: el canal ya no sirve. El lector
                        // verá el canal cerrado o dejarán de llegar los latidos.
                        Err(WireError::Io(e)) => {
                            eprintln!("[tomate-core] escribir al {name}: {e}");
                            break;
                        }
                        // Falló al preparar la trama: no se escribió nada y el canal sigue intacto.
                        Err(e) => eprintln!("[tomate-core] mensaje al {name} descartado: {e}"),
                    }
                }
            })?;
        Ok(Link { jobs })
    }

    /// Pone el mensaje en la cola. Falla solo si el escritor ya terminó (canal roto).
    pub fn send<T: Serialize + Send + 'static>(&self, msg: T) -> Result<(), String> {
        self.push(Box::new(move |tx| tx.send(&msg)))
    }

    /// Como [`Link::send`], con descriptores adjuntos. La cola guarda duplicados: el llamante
    /// conserva los suyos y puede cerrarlos al volver.
    pub fn send_with_fds<T: Serialize + Send + 'static>(
        &self,
        msg: T,
        fds: &[BorrowedFd<'_>],
    ) -> Result<(), String> {
        let fds = fds
            .iter()
            .map(|fd| fd.try_clone_to_owned())
            .collect::<std::io::Result<Vec<OwnedFd>>>()
            .map_err(|e| format!("duplicar un descriptor: {e}"))?;
        self.push(Box::new(move |tx| {
            let fds: Vec<BorrowedFd<'_>> = fds.iter().map(|fd| fd.as_fd()).collect();
            tx.send_with_fds(&msg, &fds)
        }))
    }

    fn push(&self, job: Job) -> Result<(), String> {
        self.jobs.send(job).map_err(|_| "canal cerrado".to_string())
    }
}

/// Mensajes de control de un tipo de hijo.
pub trait Protocol: 'static {
    /// Núcleo → hijo.
    type Out: Serialize + Send + 'static;
    /// Hijo → núcleo.
    type In: DeserializeOwned + Debug + Send + 'static;
    /// Nombre del hijo en los registros («motor», «browser-host»).
    const NAME: &'static str;
    fn hello() -> Self::Out;
    fn heartbeat() -> Self::Out;
    fn shutdown() -> Self::Out;
    /// Versión que anuncia el hijo si el mensaje es su `Hello`.
    fn hello_version(msg: &Self::In) -> Option<&str>;
    fn is_heartbeat(msg: &Self::In) -> bool;
}

/// Lo que el supervisor publica hacia el resto del núcleo.
#[derive(Debug)]
pub enum ChildEvent<M> {
    /// Hijo arrancado y con el handshake hecho; ya tiene el estado reenviado.
    Started { pid: u32 },
    /// Mensaje del hijo (sin los latidos).
    Message(M),
    /// El hijo terminó o se le mató; se relanzará salvo que se esté cerrando.
    Exited { reason: String },
}

/// Ganchos del dueño del supervisor.
pub struct Hooks {
    /// Tras el handshake: reenvía el estado por el canal y lo guarda como enlace actual. Un error
    /// se trata como una caída del hijo.
    pub on_start: Box<dyn FnMut(Link) -> Result<(), String> + Send>,
    /// Tras la caída o el cierre: olvida el enlace.
    pub on_stop: Box<dyn FnMut() + Send>,
}

pub struct Supervisor {
    stopping: Arc<AtomicBool>,
    /// Canal actual, para pedir el cierre.
    link: Arc<Mutex<Option<Link>>>,
    shutdown_msg: Box<dyn Fn(&Link) + Send + Sync>,
    thread: Option<JoinHandle<()>>,
}

impl Supervisor {
    /// Con `after`, el primer lanzamiento espera a que termine ese hilo (el cierre de un hijo
    /// anterior del mismo tipo). La espera es del hilo del supervisor, no del llamante.
    pub fn spawn<P: Protocol>(
        binary: PathBuf,
        args: Vec<String>,
        hooks: Hooks,
        after: Option<JoinHandle<()>>,
    ) -> (Supervisor, mpsc::Receiver<ChildEvent<P::In>>) {
        let stopping = Arc::new(AtomicBool::new(false));
        let link = Arc::new(Mutex::new(None));
        let (events, rx) = mpsc::channel();
        let (st, l) = (stopping.clone(), link.clone());
        let thread = thread::Builder::new()
            .name(format!("supervisor-{}", P::NAME))
            .spawn(move || {
                if let Some(t) = after {
                    let _ = t.join();
                }
                supervise::<P>(binary, args, hooks, l, st, events)
            })
            .expect("lanzar el supervisor");
        (
            Supervisor {
                stopping,
                link,
                shutdown_msg: Box::new(|link| {
                    let _ = link.send(P::shutdown());
                }),
                thread: Some(thread),
            },
            rx,
        )
    }

    /// Pide al hijo que termine y espera al supervisor.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Some(link) = self.link.lock().unwrap().as_ref() {
            (self.shutdown_msg)(link);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn supervise<P: Protocol>(
    binary: PathBuf,
    args: Vec<String>,
    mut hooks: Hooks,
    link: Arc<Mutex<Option<Link>>>,
    stopping: Arc<AtomicBool>,
    events: mpsc::Sender<ChildEvent<P::In>>,
) {
    let mut wait = RESTART_MIN;
    while !stopping.load(Ordering::Relaxed) {
        let started = Instant::now();
        let reason = match run_once::<P>(&binary, &args, &mut hooks, &link, &stopping, &events) {
            Ok(r) | Err(r) => r,
        };
        *link.lock().unwrap() = None;
        (hooks.on_stop)();
        let _ = events.send(ChildEvent::Exited {
            reason: reason.clone(),
        });
        if stopping.load(Ordering::Relaxed) {
            break;
        }
        if started.elapsed() > STABLE_RUN {
            wait = RESTART_MIN;
        }
        eprintln!(
            "[tomate-core] {} terminado ({reason}); se relanza en {wait:?}",
            P::NAME
        );
        let until = Instant::now() + wait;
        while Instant::now() < until && !stopping.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
        }
        wait = (wait * 2).min(RESTART_MAX);
    }
}

/// Lanza el hijo y lo atiende hasta que termina. Devuelve el motivo.
fn run_once<P: Protocol>(
    binary: &PathBuf,
    args: &[String],
    hooks: &mut Hooks,
    link: &Mutex<Option<Link>>,
    stopping: &AtomicBool,
    events: &mpsc::Sender<ChildEvent<P::In>>,
) -> Result<String, String> {
    let (mine, theirs) = wire::socketpair().map_err(|e| format!("socketpair: {e}"))?;
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::from(theirs))
        .spawn()
        .map_err(|e| format!("lanzar {}: {e}", binary.display()))?;
    let pid = child.id();
    let result = attend::<P>(&mut child, mine, hooks, link, stopping, events);
    // Si el hijo no terminó por sí mismo, se le mata.
    match child.try_wait() {
        Ok(Some(_)) => {}
        _ => {
            let deadline = Instant::now() + SHUTDOWN_GRACE;
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(50));
            }
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
        }
    }
    let status = child
        .wait()
        .map(|s| s.to_string())
        .unwrap_or_else(|e| e.to_string());
    result.map(|r| format!("{r}; pid {pid}, {status}"))
}

enum Incoming<M> {
    Msg(M),
    Closed(String),
}

fn attend<P: Protocol>(
    child: &mut Child,
    channel: OwnedFd,
    hooks: &mut Hooks,
    link: &Mutex<Option<Link>>,
    stopping: &AtomicBool,
    events: &mpsc::Sender<ChildEvent<P::In>>,
) -> Result<String, String> {
    let (tx, mut rx) = wire::split(channel).map_err(|e| format!("canal: {e}"))?;
    let tx = Link::spawn(P::NAME, tx).map_err(|e| format!("hilo escritor: {e}"))?;
    let (in_tx, in_rx) = mpsc::channel();
    thread::Builder::new()
        .name(format!("ipc-{}", P::NAME))
        .spawn(move || {
            loop {
                match rx.recv::<P::In>() {
                    Ok(Some((msg, _fds))) => {
                        if in_tx.send(Incoming::Msg(msg)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = in_tx.send(Incoming::Closed("canal cerrado".into()));
                        break;
                    }
                    Err(e) => {
                        let _ = in_tx.send(Incoming::Closed(e.to_string()));
                        break;
                    }
                }
            }
        })
        .map_err(|e| format!("hilo lector: {e}"))?;

    // Handshake con versión exacta.
    tx.send(P::hello()).map_err(|e| format!("handshake: {e}"))?;
    match in_rx.recv_timeout(HELLO_TIMEOUT) {
        Ok(Incoming::Msg(m)) => match P::hello_version(&m) {
            Some(v) if v == PROTOCOL_VERSION => {}
            Some(v) => {
                return Err(format!(
                    "versión del {} «{v}» distinta de «{PROTOCOL_VERSION}»",
                    P::NAME
                ));
            }
            None => return Err(format!("se esperaba Hello: {m:?}")),
        },
        Ok(Incoming::Closed(r)) => return Err(format!("handshake: {r}")),
        Err(_) => return Err(format!("el {} no respondió al handshake", P::NAME)),
    }

    (hooks.on_start)(tx.clone())?;
    *link.lock().unwrap() = Some(tx.clone());
    let _ = events.send(ChildEvent::Started { pid: child.id() });

    let interval = Duration::from_millis(HEARTBEAT_INTERVAL_MS);
    let timeout = Duration::from_millis(HEARTBEAT_TIMEOUT_MS);
    let mut last_seen = Instant::now();
    let mut last_beat = Instant::now();
    loop {
        if stopping.load(Ordering::Relaxed) {
            return Ok("cierre pedido por el núcleo".into());
        }
        match in_rx.recv_timeout(Duration::from_millis(200)) {
            // Solo los latidos son señal de vida: salen del hilo vigilado del hijo, mientras que
            // otros mensajes (los niveles de audio del motor, cada 50 ms) salen de hilos propios
            // y ocultarían un hilo de control bloqueado (regla 6).
            Ok(Incoming::Msg(msg)) if P::is_heartbeat(&msg) => last_seen = Instant::now(),
            Ok(Incoming::Msg(msg)) => {
                let _ = events.send(ChildEvent::Message(msg));
            }
            Ok(Incoming::Closed(r)) => return Ok(r),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok("lector terminado".into()),
        }
        let now = Instant::now();
        if now.duration_since(last_beat) >= interval {
            let _ = tx.send(P::heartbeat());
            last_beat = now;
        }
        if now.duration_since(last_seen) > timeout {
            let _ = child.kill();
            return Ok(format!(
                "sin latidos durante {HEARTBEAT_TIMEOUT_MS} ms: {} colgado",
                P::NAME
            ));
        }
    }
}
