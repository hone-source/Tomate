//! Enlace de la UI con el núcleo, que corre en su propio hilo (regla 4). Las órdenes son síncronas:
//! el núcleo responde al momento con la instantánea ya actualizada, así que quien envía puede leerla
//! justo después. Cada instantánea se reparte por mensaje a los componentes suscritos, que se
//! sincronizan con ella. Lo que cambia por su cuenta (estado del motor, resultados del portal o del
//! almacén de secretos) llega como [`CoreEvent`] al componente raíz, que la adopta aquí.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use relm4::Sender;
use tomate_core::client::{Command, CoreEvent, Snapshot};
use tomate_core::{Config, CoreHandle, PreviewSink};

use crate::toasts::ToastMsg;

/// Entrega una instantánea a un componente; devuelve `false` si el componente ya no existe.
type Subscriber = Box<dyn Fn(&Arc<Snapshot>) -> bool>;

pub struct CoreLink {
    core: RefCell<Option<CoreHandle>>,
    snapshot: RefCell<Arc<Snapshot>>,
    subscribers: RefCell<Vec<Subscriber>>,
    toasts: Sender<ToastMsg>,
}

impl CoreLink {
    /// Arranca el núcleo, que lanza el motor. Los eventos del núcleo van a `events` desde su hilo y
    /// los frames de la vista previa a `preview` desde el hilo lector. Falla si la configuración no
    /// se puede leer.
    pub fn start(
        events: Sender<CoreEvent>,
        preview: PreviewSink,
        toasts: Sender<ToastMsg>,
    ) -> Result<Rc<CoreLink>, String> {
        let sink = Box::new(move |ev| {
            let _ = events.send(ev);
        });
        let (core, first) = CoreHandle::start(Config::from_env(), sink, preview)?;
        Ok(Rc::new(CoreLink {
            core: RefCell::new(Some(core)),
            snapshot: RefCell::new(first),
            subscribers: RefCell::default(),
            toasts,
        }))
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.borrow().clone()
    }

    /// Envía una orden y devuelve si se aplicó. Siempre reparte la instantánea después, aunque no
    /// haya cambiado, para que un control rechazado vuelva a su valor.
    pub fn send(&self, cmd: Command) -> bool {
        let reply = match self.core.borrow().as_ref() {
            Some(core) => core.request(cmd),
            None => Err("el núcleo está cerrado".into()),
        };
        match reply {
            Ok(reply) => {
                let ok = reply.result.is_ok();
                match reply.result {
                    Ok(Some(msg)) | Err(msg) => self.toast(msg),
                    Ok(None) => {}
                }
                self.adopt(reply.snapshot, true);
                ok
            }
            Err(e) => {
                self.toast(e);
                self.publish();
                false
            }
        }
    }

    /// Adopta una instantánea más nueva que la actual (las que llegan tarde se descartan) y la
    /// reparte. Con `force`, la reparte aunque sea la misma.
    pub fn adopt(&self, snap: Arc<Snapshot>, force: bool) {
        let newer = snap.rev > self.snapshot.borrow().rev;
        if newer {
            *self.snapshot.borrow_mut() = snap;
        }
        if newer || force {
            self.publish();
        }
    }

    /// Suscribe un componente: recibe ya la instantánea actual y después cada una que se reparta,
    /// hasta que deje de existir.
    pub fn subscribe<M: 'static>(
        &self,
        sender: &Sender<M>,
        msg: impl Fn(Arc<Snapshot>) -> M + 'static,
    ) {
        let sender = sender.clone();
        let sub: Subscriber = Box::new(move |s| sender.send(msg(s.clone())).is_ok());
        if sub(&self.snapshot()) {
            self.subscribers.borrow_mut().push(sub);
        }
    }

    pub fn toast(&self, text: impl Into<String>) {
        let _ = self.toasts.send(ToastMsg::Show(text.into()));
    }

    /// Cierra el núcleo: guarda y para el motor, el browser-host y las sesiones del portal.
    pub fn shutdown(&self) {
        if let Some(core) = self.core.borrow_mut().take() {
            core.shutdown();
        }
    }

    fn publish(&self) {
        let snap = self.snapshot();
        // Enviar solo encola el mensaje: ningún suscriptor vuelve a entrar aquí.
        self.subscribers.borrow_mut().retain(|f| f(&snap));
    }
}
