//! El núcleo en marcha: única fuente de verdad del estado. Corre en un hilo propio
//! dentro del proceso de la app y atiende una sola cola de entrada: órdenes de la UI, eventos del
//! motor y del browser-host, y resultados de los trabajos que pueden bloquear (portal, almacén de
//! secretos). Nunca espera a nada de eso: así una orden de la UI se responde al momento.
//!
//! Tras cada cambio del documento deriva el spec del motor, lo valida (regla 8), lo envía si
//! cambió, programa el guardado y publica una instantánea con revisión nueva.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tomate_protocol::engine::{
    self as proto, AudioApp, Capabilities, EngineToCore, ObjectRef, ObjectState, Secret,
};

use crate::client::{
    Command, CoreEvent, Id, Levels, ProcessState, Reply, Snapshot, TwitchConnection,
};
use crate::model::Document;
use crate::model::persist::{self, OnDisk};
use crate::processes::browser::{BrowserEvent, BrowserHost};
use crate::processes::child::ChildEvent;
use crate::processes::engine::{EngineHost, HostEvent};
use crate::processes::preview::PreviewSink;
use crate::services::portal::{CaptureKind, ScreenCapture};
use crate::services::secrets::SecretStore;
use crate::services::twitch::{self, TwitchEvent, TwitchService};
use crate::spec::SpecModel;

use self::snapshot::empty_snapshot;

mod children;
mod commands;
mod destinations;
mod screens;
mod snapshot;
mod twitch_account;

/// Espera desde el último cambio hasta escribir los archivos (un deslizador manda muchas órdenes).
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// Lo máximo que la UI espera la respuesta a una orden.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Recibe lo que el núcleo publica por su cuenta. Se llama desde el hilo del núcleo.
pub type Sink = Box<dyn Fn(CoreEvent) + Send>;

/// Rutas y argumentos de los procesos hijos y directorio de configuración.
pub struct Config {
    pub config_dir: PathBuf,
    pub engine: PathBuf,
    pub browser_host: PathBuf,
    pub browser_args: Vec<String>,
    /// Client ID de la aplicación de Twitch; sin él no se puede conectar la cuenta.
    pub twitch_client_id: Option<String>,
}

impl Config {
    /// Valores por defecto, con las variables `TOMATE_CONFIG_DIR`, `TOMATE_ENGINE`,
    /// `TOMATE_BROWSER_HOST`, `TOMATE_BROWSER_SANDBOX` y `TOMATE_TWITCH_CLIENT_ID`.
    pub fn from_env() -> Config {
        Config {
            config_dir: persist::default_dir(),
            engine: EngineHost::default_engine_path(),
            browser_host: BrowserHost::default_path(),
            browser_args: BrowserHost::default_args(),
            twitch_client_id: twitch::client_id_from_env(),
        }
    }
}

/// Mango del núcleo para la UI.
pub struct CoreHandle {
    tx: mpsc::Sender<Input>,
    thread: Option<JoinHandle<()>>,
}

impl CoreHandle {
    /// Carga la configuración, lanza el motor y arranca el hilo del núcleo. Devuelve también la
    /// primera instantánea. Falla si la configuración existe y no se puede leer (no se sobrescribe).
    /// Los frames de la vista previa van a `preview` desde un hilo propio, sin pasar por el hilo
    /// del núcleo.
    pub fn start(
        config: Config,
        sink: Sink,
        preview: PreviewSink,
    ) -> Result<(CoreHandle, Arc<Snapshot>), String> {
        let (doc, on_disk) = persist::load(&config.config_dir)?;
        let (tx, rx) = mpsc::channel();
        let mut core = Core::new(config, doc, on_disk, tx.clone(), sink, preview);
        let first = core.refresh();
        let thread = thread::Builder::new()
            .name("núcleo".into())
            .spawn(move || core.run(rx))
            .map_err(|e| format!("lanzar el núcleo: {e}"))?;
        Ok((
            CoreHandle {
                tx,
                thread: Some(thread),
            },
            first,
        ))
    }

    /// Envía una orden y espera su respuesta, que el núcleo da sin bloquearse.
    pub fn request(&self, cmd: Command) -> Result<Reply, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Input::Request(cmd, tx))
            .map_err(|_| "el núcleo no está en marcha".to_string())?;
        rx.recv_timeout(REQUEST_TIMEOUT)
            .map_err(|_| "el núcleo no responde".to_string())
    }

    /// Guarda, cierra el browser-host, el motor y las sesiones del portal, y espera al hilo.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.tx.send(Input::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CoreHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Input {
    Request(Command, mpsc::Sender<Reply>),
    Engine(HostEvent),
    /// Evento del browser-host de la generación indicada (los de uno ya cerrado se ignoran).
    Browser(u64, BrowserEvent),
    Screen {
        target: ScreenTarget,
        result: Result<ScreenCapture, String>,
    },
    KeyLoaded {
        destination: Id,
        attempt: u64,
        result: Result<Option<Secret>, String>,
    },
    KeyStored {
        destination: Id,
        reference: String,
        result: Result<(), String>,
    },
    Twitch(TwitchEvent),
    Notice(String),
    Shutdown,
}

enum ScreenTarget {
    /// Fuente nueva: se crea en la escena si el usuario elige una pantalla o una ventana.
    New {
        scene: Id,
        name: String,
        kind: CaptureKind,
    },
    /// Fuente que ya existe: al arrancar, con su token, o con «Elegir otra…» (`chosen`).
    Existing { source: Id, chosen: bool },
}

struct Core {
    config: Config,
    input: mpsc::Sender<Input>,
    sink: Sink,

    doc: Document,
    /// Lo que hay en disco y cuándo toca volver a escribir.
    saved: OnDisk,
    save_at: Option<Instant>,

    model: SpecModel,
    host: EngineHost,
    browser: Option<BrowserHost>,
    browser_gen: u64,
    /// Cierre en curso de un browser-host anterior.
    browser_closing: Option<JoinHandle<()>>,
    secrets: SecretStore,
    twitch: TwitchService,
    /// Conexión de la cuenta de Twitch en curso y su número de intento (los avisos de intentos
    /// anteriores se ignoran). Estado de ejecución: no se persiste.
    twitch_connection: TwitchConnection,
    twitch_attempt: u64,

    /// Sesiones del portal de las pantallas y las ventanas.
    screens: HashMap<Id, ScreenCapture>,
    /// Pantallas y ventanas con el diálogo del portal abierto.
    screens_pending: HashSet<Id>,
    screen_errors: HashMap<Id, String>,
    /// Ventanas recién elegidas que se encajan a su tamaño real en cuanto el motor lo da.
    fit_pending: HashSet<Id>,
    parent_window: Option<String>,

    /// Último estado que reportó el motor para cada objeto.
    statuses: HashMap<ObjectRef, ObjectState>,
    /// Destinos leyendo su key para habilitarse, con el número de intento.
    starting: HashMap<Id, u64>,
    start_seq: u64,
    live_since: Option<Instant>,
    engine_state: ProcessState,
    browser_state: ProcessState,
    capabilities: Option<Capabilities>,
    /// Aplicaciones que reproducen audio, según el motor. Estado de ejecución: no se persiste.
    audio_apps: Vec<AudioApp>,

    last: Arc<Snapshot>,
}

impl Core {
    fn new(
        config: Config,
        doc: Document,
        saved: OnDisk,
        input: mpsc::Sender<Input>,
        sink: Sink,
        preview: PreviewSink,
    ) -> Core {
        let (host, events) = EngineHost::spawn(config.engine.clone(), Some(preview));
        forward(events, input.clone(), Input::Engine);
        let twitch = TwitchService::spawn(config.twitch_client_id.clone(), {
            let input = input.clone();
            move |ev| {
                let _ = input.send(Input::Twitch(ev));
            }
        });
        let mut core = Core {
            config,
            input,
            sink,
            doc: doc.clone(),
            saved,
            save_at: None,
            model: SpecModel::new(),
            host,
            browser: None,
            browser_gen: 0,
            browser_closing: None,
            secrets: SecretStore::spawn(),
            twitch,
            twitch_connection: TwitchConnection::Idle,
            twitch_attempt: 0,
            screens: HashMap::new(),
            screens_pending: HashSet::new(),
            screen_errors: HashMap::new(),
            fit_pending: HashSet::new(),
            parent_window: None,
            statuses: HashMap::new(),
            starting: HashMap::new(),
            start_seq: 0,
            live_since: None,
            engine_state: ProcessState::Starting,
            browser_state: ProcessState::Stopped,
            capabilities: None,
            audio_apps: Vec::new(),
            last: Arc::new(empty_snapshot(&doc)),
        };
        // Si la migración o la reparación cambiaron algo, o falta algún archivo, `commit` programa
        // el guardado.
        if let Err(e) = core.commit(doc) {
            // Solo puede fallar la regla 8, imposible sin destinos habilitados.
            eprintln!("[tomate-core] spec inicial: {e}");
        }
        // Las pantallas y las ventanas vuelven con su token, sin diálogo si el permiso sigue
        // concedido.
        let screens: Vec<(Id, CaptureKind, Option<String>)> = core
            .doc
            .collection
            .sources
            .iter()
            .filter_map(|s| {
                let kind = s.kind.capture()?;
                Some((
                    s.id.clone(),
                    kind,
                    s.kind.restore_token().map(str::to_string),
                ))
            })
            .collect();
        for (id, kind, token) in screens {
            let target = ScreenTarget::Existing {
                source: id,
                chosen: false,
            };
            core.open_screen(target, kind, token);
        }
        core
    }

    fn run(mut self, rx: mpsc::Receiver<Input>) {
        loop {
            let wait = self.save_at.map_or(Duration::from_secs(3600), |t| {
                t.saturating_duration_since(Instant::now())
            });
            match rx.recv_timeout(wait) {
                Ok(Input::Request(cmd, reply)) => {
                    let result = self.command(cmd).map_err(capitalize);
                    let snapshot = self.refresh();
                    let _ = reply.send(Reply { result, snapshot });
                }
                Ok(Input::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                // Telemetría de paso: ni cambia el estado ni genera instantánea.
                Ok(Input::Engine(ChildEvent::Message(EngineToCore::Levels(l)))) => {
                    (self.sink)(CoreEvent::Levels(Arc::new(levels(l))));
                }
                Ok(input) => {
                    self.handle(input);
                    let before = self.last.rev;
                    let snap = self.refresh();
                    if snap.rev != before {
                        (self.sink)(CoreEvent::Snapshot(snap));
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if self.save_at.is_some_and(|t| t <= Instant::now()) {
                self.save();
            }
        }
        self.close();
    }

    fn notice(&self, text: impl Into<String>) {
        (self.sink)(CoreEvent::Notice(capitalize(text.into())));
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Engine(ev) => self.engine_event(ev),
            Input::Browser(generation, ev) if generation == self.browser_gen => match ev {
                ChildEvent::Started { .. } => self.browser_state = ProcessState::Running,
                ChildEvent::Exited { reason } => {
                    self.browser_state = ProcessState::Restarting { reason }
                }
                ChildEvent::Message(m) => eprintln!("[browser-host] {m:?}"),
            },
            Input::Browser(..) => {}
            Input::Screen { target, result } => self.screen_opened(target, result),
            Input::KeyLoaded {
                destination,
                attempt,
                result,
            } => self.key_loaded(destination, attempt, result),
            Input::KeyStored {
                destination,
                reference,
                result,
            } => self.key_stored(destination, reference, result),
            Input::Twitch(ev) => self.twitch_event(ev),
            Input::Notice(text) => self.notice(text),
            Input::Request(..) | Input::Shutdown => unreachable!("se atienden en `run`"),
        }
    }

    fn close(mut self) {
        if !self.saved.matches(&self.doc) {
            self.save();
        }
        if let Some(b) = self.browser.take() {
            b.shutdown();
        }
        if let Some(t) = self.browser_closing.take() {
            let _ = t.join();
        }
        self.host.shutdown();
        for (_, cap) in self.screens.drain() {
            cap.close();
        }
    }
}

fn levels(l: proto::Levels) -> Levels {
    Levels {
        program: l.program,
        sources: l.sources.into_iter().map(|(id, lv)| (id.0, lv)).collect(),
    }
}

/// Reenvía los eventos de un supervisor a la cola del núcleo.
fn forward<T: Send + 'static>(
    events: mpsc::Receiver<T>,
    input: mpsc::Sender<Input>,
    wrap: impl Fn(T) -> Input + Send + 'static,
) {
    thread::spawn(move || {
        for ev in events {
            if input.send(wrap(ev)).is_err() {
                break;
            }
        }
    });
}

/// Los errores de los módulos internos van en minúscula; los avisos de la UI, en mayúscula.
fn capitalize(s: String) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) if f.is_lowercase() => f.to_uppercase().chain(c).collect(),
        _ => s,
    }
}
