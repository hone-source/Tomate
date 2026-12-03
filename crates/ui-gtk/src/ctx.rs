//! Contexto compartido de la UI: envía órdenes al núcleo y reparte cada instantánea nueva a los
//! paneles, que se sincronizan con ella (regla 4). El núcleo corre en su propio hilo: responde a
//! cada orden al momento con la instantánea ya actualizada, y lo que cambia por su cuenta (estado
//! del motor, resultados del portal o del almacén de secretos) llega por un canal que se atiende en
//! el bucle de GTK.
//!
//! Los frames de la vista previa llegan aparte, desde el hilo lector del núcleo, a una plaza única:
//! si GTK va lento se sustituyen en vez de acumularse, y el bucle de GTK solo se despierta cuando
//! la plaza estaba vacía.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gtk::glib;
use tomate_core::app::{Config, CoreHandle};
use tomate_core::client::{Command, CoreEvent, Snapshot};
use tomate_core::preview::{PreviewImage, PreviewSink};

/// Recibe cada instantánea; devuelve `false` para darse de baja (diálogos ya cerrados).
type Listener = Box<dyn Fn(&Snapshot) -> bool>;
/// Recibe cada frame de la vista previa en el hilo de GTK.
type PreviewListener = Box<dyn Fn(PreviewImage)>;

pub struct Ctx {
    core: RefCell<Option<CoreHandle>>,
    snapshot: RefCell<Arc<Snapshot>>,
    listeners: RefCell<Vec<Listener>>,
    syncing: Cell<bool>,
    toasts: adw::ToastOverlay,
    preview: RefCell<Option<PreviewListener>>,
}

impl Ctx {
    /// Arranca el núcleo, que lanza el motor. Falla si la configuración no se puede leer.
    pub fn new(toasts: adw::ToastOverlay) -> Result<Rc<Ctx>, String> {
        let (tx, rx) = async_channel::unbounded();
        let sink = Box::new(move |ev: CoreEvent| {
            let _ = tx.send_blocking(ev);
        });
        let slot: Arc<Mutex<Option<PreviewImage>>> = Arc::default();
        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        let preview: PreviewSink = Arc::new({
            let slot = slot.clone();
            move |img| {
                let was_empty = slot.lock().unwrap().replace(img).is_none();
                if was_empty {
                    // Si ya hay un aviso pendiente, recogerá este frame.
                    let _ = wake_tx.try_send(());
                }
            }
        });
        let (core, first) = CoreHandle::start(Config::from_env(), sink, preview)?;
        let ctx = Rc::new(Ctx {
            core: RefCell::new(Some(core)),
            snapshot: RefCell::new(first),
            listeners: RefCell::default(),
            syncing: Cell::new(false),
            toasts,
            preview: RefCell::default(),
        });
        let weak = Rc::downgrade(&ctx);
        glib::spawn_future_local(async move {
            while wake_rx.recv().await.is_ok() {
                let Some(ctx) = weak.upgrade() else {
                    break;
                };
                let img = slot.lock().unwrap().take();
                if let (Some(img), Some(f)) = (img, ctx.preview.borrow().as_ref()) {
                    f(img);
                }
            }
        });
        let weak = Rc::downgrade(&ctx);
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                let Some(ctx) = weak.upgrade() else {
                    break;
                };
                match ev {
                    CoreEvent::Snapshot(s) => ctx.update(s, false),
                    CoreEvent::Notice(text) => ctx.toast(&text),
                }
            }
        });
        Ok(ctx)
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.borrow().clone()
    }

    /// Los paneles se están actualizando desde una instantánea: las señales que emiten los
    /// widgets en ese momento no son del usuario.
    pub fn is_syncing(&self) -> bool {
        self.syncing.get()
    }

    /// Envía una orden y devuelve si se aplicó. Se ignora durante una sincronización. Siempre
    /// publica la instantánea después, para que un control rechazado vuelva a su valor.
    pub fn send(&self, cmd: Command) -> bool {
        if self.syncing.get() {
            return false;
        }
        let reply = match self.core.borrow().as_ref() {
            Some(core) => core.request(cmd),
            None => Err("el núcleo está cerrado".into()),
        };
        match reply {
            Ok(reply) => {
                let ok = reply.result.is_ok();
                match reply.result {
                    Ok(Some(msg)) | Err(msg) => self.toast(&msg),
                    Ok(None) => {}
                }
                self.update(reply.snapshot, true);
                ok
            }
            Err(e) => {
                self.toast(&e);
                self.update(self.snapshot(), true);
                false
            }
        }
    }

    pub fn toast(&self, text: &str) {
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .timeout(5)
            .build();
        self.toasts.add_toast(toast);
    }

    /// Registra quién recibe los frames de la vista previa (solo hay una).
    pub fn on_preview(&self, f: impl Fn(PreviewImage) + 'static) {
        *self.preview.borrow_mut() = Some(Box::new(f));
    }

    /// Registra un panel y lo sincroniza ya con la instantánea actual.
    pub fn listen(&self, f: impl Fn(&Snapshot) -> bool + 'static) {
        let snap = self.snapshot();
        let was = self.syncing.replace(true);
        let keep = f(&snap);
        self.syncing.set(was);
        if keep {
            self.listeners.borrow_mut().push(Box::new(f));
        }
    }

    /// Cierra el núcleo: guarda y para el motor, el browser-host y las sesiones del portal.
    pub fn shutdown(&self) {
        if let Some(core) = self.core.borrow_mut().take() {
            core.shutdown();
        }
    }

    /// Adopta una instantánea más nueva que la actual (las que llegan tarde se descartan) y la
    /// reparte. Con `force`, la reparte aunque sea la misma, para devolver los controles a su
    /// valor tras una orden rechazada.
    fn update(&self, snap: Arc<Snapshot>, force: bool) {
        let newer = snap.rev > self.snapshot.borrow().rev;
        if newer {
            *self.snapshot.borrow_mut() = snap;
        }
        if newer || force {
            self.publish();
        }
    }

    fn publish(&self) {
        let snap = self.snapshot();
        let was = self.syncing.replace(true);
        let mut listeners = std::mem::take(&mut *self.listeners.borrow_mut());
        listeners.retain(|f| f(&snap));
        // Conserva los que se hayan registrado mientras tanto.
        let mut current = self.listeners.borrow_mut();
        listeners.append(&mut current);
        *current = listeners;
        drop(current);
        self.syncing.set(was);
    }
}
