//! Enlace de medios motor ↔ browser-host (sección 7). El núcleo no pasa frames: solo crea el
//! socketpair y entrega un extremo a cada proceso, cada vez que uno de los dos arranca o se
//! reinicia y el otro está en marcha. El proceso que sigue vivo sustituye su enlace anterior por
//! el nuevo; el browser-host conserva sus páginas abiertas mientras tanto.

use std::os::fd::AsFd;
use std::sync::Mutex;

use tomate_protocol::browser::CoreToBrowser;
use tomate_protocol::engine::CoreToEngine;
use tomate_protocol::wire;

use crate::child::Link;

#[derive(Default)]
pub struct MediaLink {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    engine: Option<Link>,
    browser: Option<Link>,
}

impl MediaLink {
    /// Desde el gancho de arranque del motor, antes de enviarle el spec.
    pub(crate) fn engine_started(&self, tx: &Link) {
        let mut i = self.inner.lock().unwrap();
        i.engine = Some(tx.clone());
        connect(&i);
    }

    pub(crate) fn engine_stopped(&self) {
        self.inner.lock().unwrap().engine = None;
    }

    pub(crate) fn browser_started(&self, tx: &Link) {
        let mut i = self.inner.lock().unwrap();
        i.browser = Some(tx.clone());
        connect(&i);
    }

    pub(crate) fn browser_stopped(&self) {
        self.inner.lock().unwrap().browser = None;
    }
}

/// Crea un enlace nuevo si los dos procesos están en marcha. Los envíos solo se encolan; un fallo
/// se registra y no se propaga: el supervisor del proceso afectado detectará el canal cerrado.
fn connect(i: &Inner) {
    let (Some(engine), Some(browser)) = (&i.engine, &i.browser) else {
        return;
    };
    let (a, b) = match wire::socketpair() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[tomate-core] enlace de medios: socketpair: {e}");
            return;
        }
    };
    if let Err(e) = engine.send_with_fds(CoreToEngine::BrowserLink, &[a.as_fd()]) {
        eprintln!("[tomate-core] enlace de medios: enviar al motor: {e}");
        return;
    }
    if let Err(e) = browser.send_with_fds(CoreToBrowser::EngineLink, &[b.as_fd()]) {
        eprintln!("[tomate-core] enlace de medios: enviar al browser-host: {e}");
        return;
    }
    eprintln!("[tomate-core] enlace de medios motor ↔ browser-host creado");
    // Las colas de envío guardan sus duplicados; estos extremos se cierran aquí.
}
