//! Vistas web. Todo lo de este módulo corre en el hilo UI de CEF: un tick periódico recoge las
//! órdenes de los otros hilos, reconcilia las vistas con las que declara el motor y fuerza la
//! cadencia de las visibles. Los `Browser` de CEF no son `Send`, así que viven en un
//! `thread_local`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cef::*;
use tomate_protocol::browser::{BrowserToEngine, FrameMode, ViewSpec, ViewState};
use tomate_protocol::engine::Id;

use crate::clock::mono_ns;
use crate::log::{log, origin};
use crate::outbox::outbox;
use crate::ui_thread::{self, Command};
use crate::{audio, handlers, shm_pool};

/// Periodo del tick del hilo UI.
const TICK_MS: i64 = 4;
/// Frecuencia de una vista fuera de programa: baja, pero sin perder alertas (spike 1).
pub const HIDDEN_FPS: u32 = 1;
/// Tiempo máximo para cerrar las vistas al terminar.
const QUIT_GRACE_NS: u64 = 2_000_000_000;
const STATS_EVERY_NS: u64 = 10_000_000_000;

/// Estado de una vista compartido con los callbacks de CEF (que llegan de varios hilos).
pub struct ViewShared {
    pub id: Id,
    /// Distingue una vista recreada con el mismo id de la anterior.
    pub instance: u64,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub seq: AtomicU64,
    pub last_paint_ns: AtomicU64,
    pub paints: AtomicU64,
    pub invalidates: AtomicU64,
    pub audio_rate: AtomicU32,
    pub audio_channels: AtomicU32,
    /// La última carga de la página principal falló (no se pisa con `Loaded`).
    pub failed: AtomicBool,
    pub state: Mutex<ViewState>,
    /// Pool de memfd de los frames `Shm` ([`shm_pool`]).
    pub shm: Mutex<Option<Arc<shm_pool::Pool>>>,
}

impl ViewShared {
    pub fn set_state(&self, state: ViewState) {
        let mut cur = self.state.lock().unwrap();
        if *cur == state {
            return;
        }
        match &state {
            ViewState::Failed { reason } | ViewState::Crashed { reason } => {
                log(format!("vista «{}»: {state:?} ({reason})", self.id))
            }
            _ => log(format!("vista «{}»: {state:?}", self.id)),
        }
        *cur = state.clone();
        drop(cur);
        outbox().message(BrowserToEngine::ViewState {
            view: self.id.clone(),
            state,
        });
    }
}

struct View {
    spec: ViewSpec,
    shared: Arc<ViewShared>,
    browser: Option<Browser>,
    last_invalidate_ns: u64,
    stats: (u64, u64),
}

#[derive(Default)]
struct Views {
    map: HashMap<Id, View>,
    next_instance: u64,
    /// Navegadores creados y aún no cerrados.
    open: usize,
    quitting: Option<u64>,
    finished: bool,
    last_stats_ns: u64,
}

thread_local! {
    static VIEWS: RefCell<Views> = RefCell::new(Views::default());
}

wrap_task! {
    struct TickTask {}
    impl Task {
        fn execute(&self) {
            tick();
        }
    }
}

/// Programa el primer tick. Se llama una vez, antes de `run_message_loop`.
pub fn start_ticks() {
    post_delayed_task(ThreadId::UI, Some(&mut TickTask::new()), TICK_MS);
}

fn tick() {
    let now = mono_ns();
    ui_thread::mark_tick(now);
    for c in ui_thread::take() {
        match c {
            Command::Views(v) => reconcile(v),
            Command::Reload(id) => reload(&id),
            Command::Quit => begin_quit(),
        }
    }
    keepalive(now);
    stats(now);

    let (quitting, finished) = VIEWS.with_borrow(|v| (v.quitting, v.finished));
    if let Some(since) = quitting
        && !finished
        && now.saturating_sub(since) > QUIT_GRACE_NS
    {
        log("las vistas no se cerraron a tiempo; se termina igualmente");
        finish();
    }
    if !VIEWS.with_borrow(|v| v.finished) {
        post_delayed_task(ThreadId::UI, Some(&mut TickTask::new()), TICK_MS);
    }
}

enum Action {
    Close(Browser),
    Create(ViewSpec, Arc<ViewShared>),
    Update {
        browser: Browser,
        resized: bool,
        hidden: bool,
        fps: u32,
    },
    Navigate(Browser, String),
    Resend(Arc<ViewShared>),
}

fn reconcile(specs: Vec<ViewSpec>) {
    if VIEWS.with_borrow(|v| v.quitting.is_some()) {
        return;
    }
    let mut actions = Vec::new();
    VIEWS.with_borrow_mut(|v| {
        let gone: Vec<Id> = v
            .map
            .keys()
            .filter(|id| !specs.iter().any(|s| &s.id == *id))
            .cloned()
            .collect();
        for id in gone {
            let view = v.map.remove(&id).unwrap();
            log(format!("vista «{id}» retirada"));
            // Si el navegador aún no existe, `created` lo cerrará al no encontrar la vista.
            if let Some(b) = view.browser {
                actions.push(Action::Close(b));
            }
        }
        for s in &specs {
            // Con el mismo modo de entrega la vista se conserva. Si cambia la URL antes de que CEF
            // haya creado el navegador no hay a quién pedirle que navegue: se recrea, y `created`
            // cerrará el navegador de la instancia anterior cuando llegue.
            let keep = v.map.get(&s.id).is_some_and(|w| {
                w.spec.mode == s.mode && (w.browser.is_some() || w.spec.url == s.url)
            });
            if keep {
                let view = v.map.get_mut(&s.id).unwrap();
                let same_page = view.spec.url == s.url;
                let resized = (view.spec.width, view.spec.height) != (s.width, s.height);
                view.shared.width.store(s.width, Ordering::Relaxed);
                view.shared.height.store(s.height, Ordering::Relaxed);
                if let Some(b) = &view.browser {
                    actions.push(Action::Update {
                        browser: b.clone(),
                        resized,
                        hidden: s.hidden,
                        fps: s.fps,
                    });
                    if !same_page {
                        actions.push(Action::Navigate(b.clone(), s.url.clone()));
                    }
                }
                if same_page {
                    actions.push(Action::Resend(view.shared.clone()));
                } else {
                    log(format!("vista «{}»: nueva URL {}", s.id, origin(&s.url)));
                }
                view.spec = s.clone();
                continue;
            }
            // Vista nueva, con otro modo de entrega o con otra URL antes de tener navegador: se crea
            // de cero.
            if let Some(old) = v.map.remove(&s.id)
                && let Some(b) = old.browser
            {
                actions.push(Action::Close(b));
            }
            v.next_instance += 1;
            let shared = Arc::new(ViewShared {
                id: s.id.clone(),
                instance: v.next_instance,
                width: AtomicU32::new(s.width),
                height: AtomicU32::new(s.height),
                seq: AtomicU64::new(0),
                last_paint_ns: AtomicU64::new(0),
                paints: AtomicU64::new(0),
                invalidates: AtomicU64::new(0),
                audio_rate: AtomicU32::new(audio::RATE),
                audio_channels: AtomicU32::new(audio::CHANNELS),
                failed: AtomicBool::new(false),
                state: Mutex::new(ViewState::Loading),
                shm: Mutex::new(None),
            });
            v.map.insert(
                s.id.clone(),
                View {
                    spec: s.clone(),
                    shared: shared.clone(),
                    browser: None,
                    last_invalidate_ns: 0,
                    stats: (0, 0),
                },
            );
            actions.push(Action::Create(s.clone(), shared));
        }
    });

    // Las llamadas a CEF van fuera del préstamo: algunas pueden invocar callbacks en el acto.
    for a in actions {
        match a {
            Action::Close(b) => {
                if let Some(h) = b.host() {
                    h.close_browser(1);
                }
            }
            Action::Create(spec, shared) => create(&spec, shared),
            Action::Update {
                browser,
                resized,
                hidden,
                fps,
            } => {
                if let Some(h) = browser.host() {
                    if resized {
                        h.was_resized();
                    }
                    apply_visibility(&h, hidden, fps);
                }
            }
            Action::Navigate(b, url) => {
                if let Some(f) = b.main_frame() {
                    f.load_url(Some(&CefString::from(url.as_str())));
                }
            }
            Action::Resend(view) => {
                let state = view.state.lock().unwrap().clone();
                outbox().message(BrowserToEngine::ViewState {
                    view: view.id.clone(),
                    state,
                });
            }
        }
    }
}

/// `TOMATE_WEB_HIDDEN=fps` solo baja la frecuencia de una vista oculta; por defecto también se le
/// dice a CEF que está oculta (`was_hidden`). Es una variable de medición (hito 2, medida 3).
fn uses_was_hidden() -> bool {
    std::env::var("TOMATE_WEB_HIDDEN").map_or(true, |v| v != "fps")
}

fn apply_visibility(host: &BrowserHost, hidden: bool, fps: u32) {
    if uses_was_hidden() {
        host.was_hidden(hidden as i32);
    }
    let rate = if hidden { HIDDEN_FPS } else { fps.max(1) };
    host.set_windowless_frame_rate(rate as i32);
}

fn create(spec: &ViewSpec, shared: Arc<ViewShared>) {
    let mut client = handlers::client(shared.clone());
    let window_info = WindowInfo {
        shared_texture_enabled: (spec.mode == FrameMode::DmaBuf) as i32,
        ..WindowInfo::default().set_as_windowless(0)
    };
    let settings = BrowserSettings {
        windowless_frame_rate: if spec.hidden {
            HIDDEN_FPS as i32
        } else {
            spec.fps.max(1) as i32
        },
        ..Default::default()
    };
    let ok = browser_host_create_browser(
        Some(&window_info),
        Some(&mut client),
        Some(&CefString::from(spec.url.as_str())),
        Some(&settings),
        None,
        None,
    );
    log(format!(
        "vista «{}»: {} {}x{} {:?}{}{}",
        spec.id,
        origin(&spec.url),
        spec.width,
        spec.height,
        spec.mode,
        if spec.hidden { ", oculta" } else { "" },
        if ok == 1 {
            ""
        } else {
            " (CEF rechazó crearla)"
        }
    ));
    if ok != 1 {
        // No llegará ningún callback de CEF: se quita la vista para que una nueva declaración la
        // cree de cero y se avisa al motor, que la retira y reintenta con espera creciente.
        VIEWS.with_borrow_mut(|v| {
            if v.map
                .get(&spec.id)
                .is_some_and(|w| w.shared.instance == shared.instance)
            {
                v.map.remove(&spec.id);
            }
        });
        shared.set_state(ViewState::Failed {
            reason: "CEF rechazó crear la vista".into(),
        });
    }
}

/// `on_after_created`: guarda el navegador en su vista, o lo cierra si la vista ya no existe, es de
/// otra instancia o es un popup (que `on_before_popup` ya debería haber cancelado).
pub fn created(shared: &ViewShared, browser: Browser) {
    let popup = browser.is_popup() != 0;
    let keep = VIEWS.with_borrow_mut(|v| {
        v.open += 1;
        match v.map.get_mut(&shared.id) {
            Some(view)
                if !popup && view.shared.instance == shared.instance && v.quitting.is_none() =>
            {
                view.browser = Some(browser.clone());
                Some((view.spec.hidden, view.spec.fps))
            }
            _ => None,
        }
    });
    if popup {
        log(format!("vista «{}»: se cierra un popup", shared.id));
    }
    match keep {
        // El spec pudo cambiar de tamaño, fps o visibilidad mientras CEF creaba el navegador: se
        // aplica el vigente. (Un cambio de URL en ese intervalo recrea la vista, ver `reconcile`.)
        Some((hidden, fps)) => {
            if let Some(h) = browser.host() {
                h.was_resized();
                apply_visibility(&h, hidden, fps);
            }
        }
        None => {
            if let Some(h) = browser.host() {
                h.close_browser(1);
            }
        }
    }
}

/// `on_before_close`.
pub fn closed() {
    let done = VIEWS.with_borrow_mut(|v| {
        v.open = v.open.saturating_sub(1);
        v.quitting.is_some() && v.open == 0 && !v.finished
    });
    if done {
        finish();
    }
}

fn reload(id: &Id) {
    let browser = VIEWS.with_borrow(|v| v.map.get(id).and_then(|w| w.browser.clone()));
    match browser {
        Some(b) => {
            log(format!("vista «{id}»: recarga"));
            b.reload_ignore_cache();
        }
        None => log(format!(
            "recarga de «{id}»: la vista no existe o aún no está creada"
        )),
    }
}

fn begin_quit() {
    let (browsers, open) = VIEWS.with_borrow_mut(|v| {
        if v.quitting.is_none() {
            v.quitting = Some(mono_ns());
        }
        let b: Vec<Browser> = v.map.drain().filter_map(|(_, w)| w.browser).collect();
        (b, v.open)
    });
    for b in browsers {
        if let Some(h) = b.host() {
            h.close_browser(1);
        }
    }
    if open == 0 {
        finish();
    }
}

fn finish() {
    let first = VIEWS.with_borrow_mut(|v| !std::mem::replace(&mut v.finished, true));
    if first {
        quit_message_loop();
    }
}

/// Fuerza un frame en las vistas visibles que no han pintado en casi un intervalo del lienzo: una
/// página estática dejaría un pad mudo en el compositor del motor (≈62 ms por tick, spike 2).
fn keepalive(now: u64) {
    // `TOMATE_WEB_KEEPALIVE=0` la desactiva, solo para medir su efecto (hito 2, medida 2).
    if std::env::var("TOMATE_WEB_KEEPALIVE").is_ok_and(|v| v == "0") {
        return;
    }
    let mut targets = Vec::new();
    VIEWS.with_borrow_mut(|v| {
        for view in v.map.values_mut() {
            if view.spec.hidden {
                continue;
            }
            let Some(b) = &view.browser else { continue };
            let interval = 1_000_000_000 / view.spec.fps.max(1) as u64;
            let last = view
                .shared
                .last_paint_ns
                .load(Ordering::Relaxed)
                .max(view.last_invalidate_ns);
            if now.saturating_sub(last) >= interval * 9 / 10 {
                view.last_invalidate_ns = now;
                view.shared.invalidates.fetch_add(1, Ordering::Relaxed);
                targets.push(b.clone());
            }
        }
    });
    for b in targets {
        if let Some(h) = b.host() {
            h.invalidate(PaintElementType::VIEW);
        }
    }
}

/// Registro periódico de frames pintados, forzados y descartados (para las mediciones).
fn stats(now: u64) {
    let lines = VIEWS.with_borrow_mut(|v| {
        if v.last_stats_ns == 0 {
            v.last_stats_ns = now;
            return Vec::new();
        }
        let dt = now.saturating_sub(v.last_stats_ns);
        if dt < STATS_EVERY_NS {
            return Vec::new();
        }
        v.last_stats_ns = now;
        let secs = dt as f64 / 1e9;
        v.map
            .values_mut()
            .map(|w| {
                let p = w.shared.paints.load(Ordering::Relaxed);
                let i = w.shared.invalidates.load(Ordering::Relaxed);
                let (p0, i0) = std::mem::replace(&mut w.stats, (p, i));
                format!(
                    "estadística «{}»: {:.1} fps pintados, {:.1} forzados/s{}",
                    w.spec.id,
                    (p - p0) as f64 / secs,
                    (i - i0) as f64 / secs,
                    if w.spec.hidden { " (oculta)" } else { "" }
                )
            })
            .collect()
    });
    if !lines.is_empty() {
        let ob = outbox();
        for l in lines {
            log(l);
        }
        log(format!(
            "estadística envío: {} frames enviados, {} descartados y {} sin plaza en total",
            ob.frames_sent.load(Ordering::Relaxed),
            ob.frames_dropped.load(Ordering::Relaxed),
            shm_pool::NO_SLOT.load(Ordering::Relaxed)
        ));
    }
}
