//! El núcleo en marcha: única fuente de verdad del estado (sección 3). Corre en un hilo propio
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
    self as proto, AudioApp, Capabilities, DestinationState, EngineToCore, ObjectRef, ObjectState,
    Secret,
};

use crate::browser_host::{BrowserEvent, BrowserHost};
use crate::child::ChildEvent;
use crate::client::{
    Command, CoreEvent, DestState, Destination, Id, ProcessState, Reply, Scene, SceneItem,
    Snapshot, Source, SourceKind,
};
use crate::document::{Document, Outcome, SourceDoc, SourceKindDoc};
use crate::engine_host::{EngineHost, HostEvent};
use crate::persist::{self, OnDisk};
use crate::portal::ScreenCapture;
use crate::preview::PreviewSink;
use crate::secrets::SecretStore;
use crate::spec::{Immutable, SpecError, SpecModel};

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
}

impl Config {
    /// Valores por defecto, con las variables `TOMATE_CONFIG_DIR`, `TOMATE_ENGINE`,
    /// `TOMATE_BROWSER_HOST` y `TOMATE_BROWSER_SANDBOX`.
    pub fn from_env() -> Config {
        Config {
            config_dir: persist::default_dir(),
            engine: EngineHost::default_engine_path(),
            browser_host: BrowserHost::default_path(),
            browser_args: BrowserHost::default_args(),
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
    Notice(String),
    Shutdown,
}

enum ScreenTarget {
    /// Fuente nueva: se crea en la escena si el usuario elige una pantalla.
    New { scene: Id },
    /// Fuente que ya existe (arranque o «Elegir…»).
    Existing { source: Id },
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

    screens: HashMap<Id, ScreenCapture>,
    /// Pantallas con el diálogo del portal abierto.
    screens_pending: HashSet<Id>,
    screen_errors: HashMap<Id, String>,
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
            screens: HashMap::new(),
            screens_pending: HashSet::new(),
            screen_errors: HashMap::new(),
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
        // Las pantallas vuelven con su token, sin diálogo si el permiso sigue concedido.
        let screens: Vec<(Id, Option<String>)> = core
            .doc
            .collection
            .sources
            .iter()
            .filter_map(|s| match &s.kind {
                SourceKindDoc::Screen { restore_token } => {
                    Some((s.id.clone(), restore_token.clone()))
                }
                _ => None,
            })
            .collect();
        for (id, token) in screens {
            core.open_screen(ScreenTarget::Existing { source: id }, token);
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

    // ───────────────────────── Órdenes de la UI ─────────────────────────

    fn command(&mut self, cmd: Command) -> Outcome {
        match cmd {
            Command::SetParentWindow(w) => {
                self.parent_window = w;
                Ok(None)
            }
            Command::SetProgram(id) => self.edit(|d| d.set_program(&id)),
            Command::SetPreview(on) => {
                if self.model.set_preview(on) {
                    self.host.apply(self.model.spec().clone());
                }
                Ok(None)
            }
            Command::AddScene => self.edit(|d| d.add_scene()),
            Command::RemoveScene(id) => self.edit(|d| d.remove_scene(&id)).map(|_| None),
            Command::AddSource { scene, kind } => {
                if !self.doc.collection.scenes.iter().any(|s| s.id == scene) {
                    return Err("Escena desconocida".into());
                }
                let kind = match kind {
                    SourceKind::Screen => {
                        self.open_screen(ScreenTarget::New { scene }, None);
                        return Ok(None);
                    }
                    SourceKind::Microphone => SourceKindDoc::Microphone,
                    SourceKind::AppAudio(app) => {
                        if app.name.trim().is_empty() {
                            return Err("Falta la aplicación".into());
                        }
                        SourceKindDoc::AppAudio {
                            binary: app.binary,
                            name: app.name,
                        }
                    }
                    SourceKind::Browser { url, width, height } => {
                        SourceKindDoc::Browser { url, width, height }
                    }
                };
                self.edit(|d| d.add_source(&scene, kind)).map(|_| None)
            }
            Command::AddExisting { scene, source } => {
                self.edit(|d| d.add_existing(&scene, &source))
            }
            Command::RemoveItem { scene, source } => {
                self.edit(|d| d.remove_item(&scene, &source)).map(|_| None)
            }
            Command::SetItemVisible {
                scene,
                source,
                visible,
            } => self.edit(|d| d.set_item_visible(&scene, &source, visible)),
            Command::MoveItem { scene, source, up } => {
                self.edit(|d| d.move_item(&scene, &source, up))
            }
            Command::UpdateSource {
                id,
                name,
                activity,
                kind,
            } => self.edit(|d| d.update_source(&id, &name, activity, &kind)),
            Command::ChooseScreen(id) => {
                if !self.doc.source(&id).is_some_and(|s| s.kind.is_screen()) {
                    return Err("No es una fuente de pantalla".into());
                }
                if self.screens_pending.contains(&id) {
                    return Ok(None);
                }
                self.open_screen(ScreenTarget::Existing { source: id }, None);
                Ok(None)
            }
            Command::ReloadBrowser(id) => {
                if !self.doc.source(&id).is_some_and(|s| s.kind.is_browser()) {
                    return Err("No es una fuente web".into());
                }
                if self.host.reload_browser(proto::Id(id)) {
                    Ok(None)
                } else {
                    Err("El motor no está en marcha".into())
                }
            }
            Command::SetVolume { source, db } => self.edit(|d| d.set_volume(&source, db)),
            Command::SetMuted { source, muted } => self.edit(|d| d.set_muted(&source, muted)),
            Command::SetCanvas(c) => self.edit(|d| d.set_canvas(c)),
            Command::UpdateProfile(p) => self.edit(|d| d.update_profile(p)),
            Command::AddDestination => self.edit(|d| d.add_destination()),
            Command::RemoveDestination(id) => self.remove_destination(&id),
            Command::UpdateDestination {
                id,
                name,
                url,
                profile,
            } => self.edit(|d| d.update_destination(&id, &name, &url, &profile)),
            Command::SetStreamKey { destination, key } => self.set_key(destination, key),
            Command::SetDestinationEnabled { id, enabled } => {
                if enabled {
                    self.enable(&id)
                } else {
                    self.disable(&id);
                    Ok(None)
                }
            }
            Command::StartAll => self.start_all(),
            Command::StopAll => {
                let ids: Vec<Id> = self
                    .doc
                    .profiles
                    .destinations
                    .iter()
                    .map(|d| d.id.clone())
                    .collect();
                for id in ids {
                    self.disable(&id);
                }
                Ok(None)
            }
        }
    }

    /// Aplica `f` a una copia del documento y la confirma solo si el spec resultante es válido.
    fn edit<T>(&mut self, f: impl FnOnce(&mut Document) -> Result<T, String>) -> Result<T, String> {
        let mut doc = self.doc.clone();
        let out = f(&mut doc)?;
        self.commit(doc)?;
        Ok(out)
    }

    fn commit(&mut self, doc: Document) -> Result<(), String> {
        let spec = doc.engine_spec(&self.node_ids());
        let changed = self.model.replace(spec);
        if changed.map_err(|e| self.spec_error(e))? {
            self.host.apply(self.model.spec().clone());
        }
        self.doc = doc;
        self.after_change();
        Ok(())
    }

    /// Pone el estado de ejecución al día con el documento: sesiones del portal de fuentes
    /// quitadas, browser-host, destinos que ya no existen y guardado.
    fn after_change(&mut self) {
        let gone: Vec<Id> = self
            .screens
            .keys()
            .filter(|id| !self.doc.source(id).is_some_and(|s| s.kind.is_screen()))
            .cloned()
            .collect();
        for id in gone {
            self.host.forget_remote(&proto::Id(id.clone()));
            let cap = self.screens.remove(&id).unwrap();
            thread::spawn(move || cap.close());
        }
        let doc = &self.doc;
        self.screen_errors.retain(|id, _| doc.source(id).is_some());
        self.starting.retain(|id, _| doc.destination(id).is_some());
        self.update_browser_host();
        if !self.saved.matches(&self.doc) {
            self.save_at
                .get_or_insert_with(|| Instant::now() + SAVE_DELAY);
        }
    }

    /// Mensaje de un rechazo de la regla 8, con los nombres que ve el usuario.
    fn spec_error(&self, e: SpecError) -> String {
        match e {
            SpecError::ImmutableWhileLive(Immutable::Profile(id)) => {
                let name = self
                    .doc
                    .profiles
                    .profiles
                    .iter()
                    .find(|p| p.id == id.0)
                    .map_or(id.0, |p| p.name.clone());
                format!(
                    "No se puede cambiar el perfil «{name}» mientras lo usa un destino que \
                     transmite. Detén ese destino para cambiarlo"
                )
            }
            SpecError::ImmutableWhileLive(Immutable::Destination(id)) => {
                let name = self.doc.destination(&id.0).map_or(id.0, |d| d.name.clone());
                format!(
                    "No se puede cambiar el servidor ni el perfil de «{name}» mientras \
                     transmite. Detén el destino para cambiarlo"
                )
            }
            other => other.to_string(),
        }
    }

    fn save(&mut self) {
        self.save_at = None;
        if let Err(e) = persist::save(&self.config.config_dir, &self.doc, &mut self.saved) {
            self.notice(format!("No se pudo guardar la configuración: {e}"));
        }
    }

    fn node_ids(&self) -> HashMap<Id, u32> {
        self.screens
            .iter()
            .map(|(id, c)| (id.clone(), c.node_id))
            .collect()
    }

    // ───────────────────────── Destinos ─────────────────────────

    fn is_enabled(&self, id: &str) -> bool {
        self.model
            .spec()
            .destinations
            .iter()
            .any(|d| d.id.0 == id && d.enabled)
    }

    fn enable(&mut self, id: &str) -> Outcome {
        let d = self.doc.destination(id).ok_or("Destino desconocido")?;
        if self.is_enabled(id) || self.starting.contains_key(id) {
            return Ok(None);
        }
        let url = d.url.trim();
        let valid = ["rtmp://", "rtmps://"]
            .iter()
            .any(|p| url.len() > p.len() && url.starts_with(p));
        if !valid {
            return Err(format!(
                "La URL de «{}» no es válida: tiene que empezar por rtmp:// o rtmps://",
                d.name
            ));
        }
        let Some(reference) = d.key_ref.clone() else {
            return Err(format!(
                "Falta la stream key de «{}». Añádela en Ajustes › Destinos",
                d.name
            ));
        };
        self.start_seq += 1;
        let attempt = self.start_seq;
        self.starting.insert(id.to_string(), attempt);
        self.statuses
            .remove(&ObjectRef::Destination(proto::Id(id.to_string())));
        let (input, destination) = (self.input.clone(), id.to_string());
        self.secrets.lookup(
            reference,
            Box::new(move |result| {
                let _ = input.send(Input::KeyLoaded {
                    destination,
                    attempt,
                    result,
                });
            }),
        );
        Ok(None)
    }

    /// La key ya está en memoria: se entrega al motor y se habilita el destino (regla 9).
    fn key_loaded(&mut self, id: Id, attempt: u64, result: Result<Option<Secret>, String>) {
        if self.starting.get(&id) != Some(&attempt) {
            return;
        }
        self.starting.remove(&id);
        let name = self
            .doc
            .destination(&id)
            .map_or_else(|| id.clone(), |d| d.name.clone());
        match result {
            Ok(Some(key)) => {
                let pid = proto::Id(id);
                self.host.set_key(pid.clone(), key);
                match self.model.set_enabled(&pid, true) {
                    Ok(true) => self.host.apply(self.model.spec().clone()),
                    Ok(false) => {}
                    Err(e) => {
                        self.host.forget_key(&pid);
                        self.notice(e.to_string());
                    }
                }
            }
            Ok(None) => {
                self.notice(format!(
                    "La stream key de «{name}» no está en el almacén de secretos. Vuelve a \
                     introducirla en Ajustes › Destinos"
                ));
                let _ = self.edit(|d| {
                    d.destination_mut(&id)?.key_ref = None;
                    Ok(())
                });
            }
            Err(e) => self.notice(format!("No se pudo iniciar «{name}»: {e}")),
        }
    }

    fn disable(&mut self, id: &str) {
        self.starting.remove(id);
        let pid = proto::Id(id.to_string());
        if let Ok(true) = self.model.set_enabled(&pid, false) {
            self.host.apply(self.model.spec().clone());
        }
        self.host.forget_key(&pid);
    }

    fn start_all(&mut self) -> Outcome {
        let pending: Vec<(Id, String, bool)> = self
            .doc
            .profiles
            .destinations
            .iter()
            .filter(|d| !self.is_enabled(&d.id) && !self.starting.contains_key(&d.id))
            .map(|d| (d.id.clone(), d.name.clone(), d.key_ref.is_some()))
            .collect();
        let live = self.model.is_live() || !self.starting.is_empty();
        if !live && !pending.iter().any(|(_, _, key)| *key) {
            return Err("Ningún destino tiene stream key. Añádela en Ajustes › Destinos".into());
        }
        let mut problems = Vec::new();
        for (id, name, key) in pending {
            if !key {
                problems.push(format!("«{name}» no tiene stream key"));
            } else if let Err(e) = self.enable(&id) {
                problems.push(e);
            }
        }
        Ok((!problems.is_empty()).then(|| format!("No se inicia todo: {}", problems.join("; "))))
    }

    fn remove_destination(&mut self, id: &str) -> Outcome {
        let d = self.doc.destination(id).ok_or("Destino desconocido")?;
        if self.is_enabled(id) || self.starting.contains_key(id) {
            return Err(format!("Detén «{}» antes de quitarlo", d.name));
        }
        let reference = d.key_ref.clone();
        self.edit(|doc| {
            doc.profiles.destinations.retain(|d| d.id != id);
            Ok(())
        })?;
        if let Some(reference) = reference {
            self.delete_key(reference);
        }
        Ok(None)
    }

    /// Borra una key del almacén. Un fallo solo se avisa.
    fn delete_key(&self, reference: String) {
        let input = self.input.clone();
        self.secrets.delete(
            reference,
            Box::new(move |r| {
                if let Err(e) = r {
                    let _ = input.send(Input::Notice(e));
                }
            }),
        );
    }

    fn set_key(&mut self, destination: Id, key: Secret) -> Outcome {
        let value = key.expose().trim();
        if value.is_empty() {
            return Err("La stream key está vacía".into());
        }
        // Una key nunca lleva espacios ni es una URL: así se detecta haber pegado otra cosa.
        if value.contains("://") {
            return Err(
                "Eso parece una URL, no una stream key. La URL del servidor va en su propio campo"
                    .into(),
            );
        }
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("La stream key no puede tener espacios ni saltos de línea".into());
        }
        let d = self
            .doc
            .destination(&destination)
            .ok_or("Destino desconocido")?;
        let reference = d
            .key_ref
            .clone()
            .unwrap_or_else(|| SecretStore::new_reference(&destination));
        let label = format!("Tomate: stream key de «{}»", d.name);
        let input = self.input.clone();
        let r = reference.clone();
        self.secrets.store(
            reference,
            label,
            Secret::new(value.to_string()),
            Box::new(move |result| {
                let _ = input.send(Input::KeyStored {
                    destination,
                    reference: r,
                    result: result.map(|_| ()),
                });
            }),
        );
        Ok(None)
    }

    /// Una key guardada que ningún destino adopta se borra, para no dejarla huérfana en el
    /// llavero. El hilo de secretos atiende en orden, así que una búsqueda ya pedida con la
    /// referencia anterior se hace antes que su borrado.
    fn key_stored(&mut self, id: Id, reference: String, result: Result<(), String>) {
        let Some(d) = self.doc.destination(&id) else {
            // El destino se quitó mientras se guardaba la key.
            if result.is_ok() {
                self.delete_key(reference);
            }
            return;
        };
        let name = d.name.clone();
        // Dos keys guardadas seguidas en un destino sin key llevan referencias distintas: la
        // última sustituye a la anterior.
        let previous = d.key_ref.clone().filter(|r| *r != reference);
        if let Err(e) = result {
            self.notice(format!("No se guardó la stream key de «{name}»: {e}"));
            return;
        }
        let live = self.is_enabled(&id) || self.starting.contains_key(&id);
        // Un destino nuevo con key pasa a `uses_key`; habilitado no puede estar sin key.
        let adopted = reference.clone();
        if let Err(e) = self.edit(|d| {
            d.destination_mut(&id)?.key_ref = Some(adopted);
            Ok(())
        }) {
            self.notice(e);
            self.delete_key(reference);
            return;
        }
        if let Some(previous) = previous {
            self.delete_key(previous);
        }
        self.notice(if live {
            format!(
                "Stream key de «{name}» guardada en el almacén de secretos. Se usará la próxima \
                 vez que inicies este destino"
            )
        } else {
            format!("Stream key de «{name}» guardada en el almacén de secretos")
        });
    }

    // ───────────────────────── Pantallas ─────────────────────────

    /// Abre el portal en un hilo aparte: el usuario puede tardar en elegir.
    fn open_screen(&mut self, target: ScreenTarget, token: Option<String>) {
        if let ScreenTarget::Existing { source } = &target {
            self.screens_pending.insert(source.clone());
            self.screen_errors.remove(source);
        }
        let (input, parent) = (self.input.clone(), self.parent_window.clone());
        thread::Builder::new()
            .name("portal".into())
            .spawn(move || {
                let result = ScreenCapture::open(token.as_deref(), parent.as_deref());
                let _ = input.send(Input::Screen { target, result });
            })
            .expect("lanzar el hilo del portal");
    }

    fn screen_opened(&mut self, target: ScreenTarget, result: Result<ScreenCapture, String>) {
        match (target, result) {
            (ScreenTarget::New { scene }, Ok(cap)) => {
                let token = cap.restore_token.clone();
                let added = {
                    let mut doc = self.doc.clone();
                    doc.add_source(
                        &scene,
                        SourceKindDoc::Screen {
                            restore_token: token,
                        },
                    )
                    .map(|id| (id, doc))
                };
                match added {
                    Ok((id, doc)) => self.install_screen(id, cap, doc),
                    Err(e) => {
                        thread::spawn(move || cap.close());
                        self.notice(format!("No se añadió la pantalla: {e}"));
                    }
                }
            }
            (ScreenTarget::New { .. }, Err(e)) => {
                self.notice(format!("No se añadió la pantalla: {e}"));
            }
            (ScreenTarget::Existing { source }, result) => {
                self.screens_pending.remove(&source);
                let exists = self.doc.source(&source).is_some_and(|s| s.kind.is_screen());
                match result {
                    Ok(cap) if !exists => {
                        thread::spawn(move || cap.close());
                    }
                    Ok(cap) => {
                        let mut doc = self.doc.clone();
                        if let Ok(s) = doc.source_mut(&source) {
                            s.kind = SourceKindDoc::Screen {
                                restore_token: cap.restore_token.clone(),
                            };
                        }
                        self.install_screen(source, cap, doc);
                    }
                    Err(e) if exists => {
                        self.notice(format!("Pantalla «{}»: {e}", self.source_name(&source)));
                        self.screen_errors.insert(source, e);
                    }
                    Err(_) => {}
                }
            }
        }
    }

    /// Entrega el remoto al motor, conserva la sesión y aplica el documento con el node id nuevo.
    /// La sesión anterior de la misma fuente se cierra después.
    fn install_screen(&mut self, id: Id, cap: ScreenCapture, doc: Document) {
        let remote = match cap.remote.try_clone() {
            Ok(fd) => fd,
            Err(e) => {
                thread::spawn(move || cap.close());
                self.notice(format!("Duplicar el remoto de PipeWire: {e}"));
                return;
            }
        };
        self.host.set_remote(proto::Id(id.clone()), remote);
        self.screen_errors.remove(&id);
        let old = self.screens.insert(id, cap);
        if let Err(e) = self.commit(doc) {
            self.notice(e);
        }
        if let Some(old) = old {
            thread::spawn(move || old.close());
        }
    }

    fn source_name(&self, id: &str) -> String {
        self.doc
            .source(id)
            .map_or_else(|| id.to_string(), |s| s.name.clone())
    }

    // ───────────────────────── Procesos hijos ─────────────────────────

    /// Lanza el browser-host si hay alguna fuente web y lo cierra si no queda ninguna.
    fn update_browser_host(&mut self) {
        let wanted = self
            .doc
            .collection
            .sources
            .iter()
            .any(|s| s.kind.is_browser());
        if wanted && self.browser.is_none() {
            // Un cierre anterior tiene que terminar antes de que arranque el nuevo; lo espera el
            // supervisor del nuevo, no el núcleo.
            self.browser_gen += 1;
            let (b, events) = BrowserHost::spawn(
                self.config.browser_host.clone(),
                self.config.browser_args.clone(),
                self.host.media(),
                self.browser_closing.take(),
            );
            let generation = self.browser_gen;
            forward(events, self.input.clone(), move |ev| {
                Input::Browser(generation, ev)
            });
            self.browser = Some(b);
            self.browser_state = ProcessState::Starting;
        } else if !wanted && let Some(b) = self.browser.take() {
            self.browser_gen += 1;
            self.browser_state = ProcessState::Stopped;
            // Si quedaba un cierre anterior, este lo incluye: `close` espera a los dos.
            let previous = self.browser_closing.take();
            self.browser_closing = Some(thread::spawn(move || {
                b.shutdown();
                if let Some(t) = previous {
                    let _ = t.join();
                }
            }));
        }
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
            Input::Notice(text) => self.notice(text),
            Input::Request(..) | Input::Shutdown => unreachable!("se atienden en `run`"),
        }
    }

    fn engine_event(&mut self, ev: HostEvent) {
        match ev {
            ChildEvent::Started { .. } => self.engine_state = ProcessState::Running,
            ChildEvent::Exited { reason } => {
                self.engine_state = ProcessState::Restarting { reason };
                self.statuses.clear();
                self.audio_apps.clear();
            }
            ChildEvent::Message(EngineToCore::Capabilities(c)) => self.capabilities = Some(c),
            ChildEvent::Message(EngineToCore::AudioApps(apps)) => self.audio_apps = apps,
            ChildEvent::Message(EngineToCore::Status(s)) => {
                if s.state == ObjectState::Removed {
                    self.statuses.remove(&s.object);
                } else {
                    self.statuses.insert(s.object, s.state);
                }
            }
            ChildEvent::Message(EngineToCore::Error(e)) => {
                eprintln!("[motor] error {:?}: {}", e.object, e.message);
                if !e.recoverable {
                    self.notice(e.message);
                }
            }
            ChildEvent::Message(_) => {}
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

    // ───────────────────────── Instantánea ─────────────────────────

    /// Actualiza `live_since` y la instantánea; sube la revisión solo si algo cambió.
    fn refresh(&mut self) -> Arc<Snapshot> {
        let live = self.model.is_live() || !self.starting.is_empty();
        if !live {
            self.live_since = None;
        } else if self.live_since.is_none() {
            self.live_since = Some(Instant::now());
        }
        let mut s = self.build_snapshot();
        s.rev = self.last.rev;
        if s != *self.last {
            s.rev += 1;
            self.last = Arc::new(s);
        }
        self.last.clone()
    }

    fn build_snapshot(&self) -> Snapshot {
        let doc = &self.doc;
        Snapshot {
            rev: 0,
            canvas: doc.settings.canvas,
            program: doc.collection.program.clone(),
            sources: doc
                .collection
                .sources
                .iter()
                .map(|s| self.client_source(s))
                .collect(),
            scenes: doc
                .collection
                .scenes
                .iter()
                .map(|sc| Scene {
                    id: sc.id.clone(),
                    name: sc.name.clone(),
                    items: sc
                        .items
                        .iter()
                        .map(|i| SceneItem {
                            source: i.source.clone(),
                            rect: i.rect,
                            visible: i.visible,
                        })
                        .collect(),
                })
                .collect(),
            profiles: doc.profiles.profiles.clone(),
            destinations: doc
                .profiles
                .destinations
                .iter()
                .map(|d| {
                    let starting = self.starting.contains_key(&d.id);
                    let enabled = starting || self.is_enabled(&d.id);
                    Destination {
                        id: d.id.clone(),
                        name: d.name.clone(),
                        url: d.url.clone(),
                        profile: d.profile.clone(),
                        has_key: d.key_ref.is_some(),
                        enabled,
                        state: if starting {
                            DestState::Starting
                        } else if !enabled {
                            DestState::Stopped
                        } else {
                            self.destination_state(&d.id)
                        },
                    }
                })
                .collect(),
            live_since: self.live_since,
            engine: self.engine_state.clone(),
            browser_host: self.browser_state.clone(),
            capabilities: self.capabilities.clone(),
            audio_apps: self.audio_apps.clone(),
        }
    }

    fn client_source(&self, s: &SourceDoc) -> Source {
        let status = if s.kind.is_screen() && self.screens_pending.contains(&s.id) {
            Some("esperando al portal".to_string())
        } else if s.kind.is_screen() && !self.screens.contains_key(&s.id) {
            Some(match self.screen_errors.get(&s.id) {
                Some(e) => format!("sin pantalla ({e}); elígela en Propiedades"),
                None => "sin pantalla; elígela en Propiedades".into(),
            })
        } else {
            match self
                .statuses
                .get(&ObjectRef::Source(proto::Id(s.id.clone())))
            {
                Some(ObjectState::Waiting { reason }) => Some(reason.clone()),
                Some(ObjectState::Failed { reason }) => Some(format!("fallida: {reason}")),
                Some(ObjectState::Inactive) => Some("inactiva".into()),
                _ => None,
            }
        };
        Source {
            id: s.id.clone(),
            name: s.name.clone(),
            kind: s.kind.to_client(),
            activity: s.activity,
            volume_db: s.volume_db,
            muted: s.muted,
            status,
        }
    }

    fn destination_state(&self, id: &str) -> DestState {
        if self.engine_state != ProcessState::Running {
            return DestState::Waiting {
                reason: "el motor no está en marcha".into(),
            };
        }
        match self
            .statuses
            .get(&ObjectRef::Destination(proto::Id(id.to_string())))
        {
            Some(ObjectState::Destination(d)) => match d {
                DestinationState::Connecting { attempt } => {
                    DestState::Connecting { attempt: *attempt }
                }
                DestinationState::Live => DestState::Live,
                DestinationState::Reconnecting {
                    attempt,
                    retry_in_ms,
                    reason,
                } => DestState::Reconnecting {
                    attempt: *attempt,
                    retry_in_ms: *retry_in_ms,
                    reason: reason.clone(),
                },
                DestinationState::Failed { reason } => DestState::Failed {
                    reason: reason.clone(),
                },
            },
            Some(ObjectState::Waiting { reason }) => DestState::Waiting {
                reason: reason.clone(),
            },
            Some(ObjectState::Failed { reason }) => DestState::Failed {
                reason: reason.clone(),
            },
            _ => DestState::Connecting { attempt: 0 },
        }
    }
}

/// Instantánea vacía de partida (revisión 0); la primera de verdad sale de `refresh`.
fn empty_snapshot(doc: &Document) -> Snapshot {
    Snapshot {
        rev: 0,
        canvas: doc.settings.canvas,
        program: String::new(),
        sources: Vec::new(),
        scenes: Vec::new(),
        profiles: Vec::new(),
        destinations: Vec::new(),
        live_since: None,
        engine: ProcessState::Starting,
        browser_host: ProcessState::Stopped,
        capabilities: None,
        audio_apps: Vec::new(),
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
