//! Lanzamiento y supervisión del browser-host (reglas 3 y 5), sobre [`crate::child`]. El núcleo no
//! gobierna las vistas: las declara el motor por el enlace de medios. Aquí solo se lanza el
//! proceso, se vigila y se le entrega el enlace en cada arranque.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use tomate_protocol::PROTOCOL_VERSION;
use tomate_protocol::browser::{BrowserToCore, CoreToBrowser};

use crate::child::{ChildEvent, Hooks, Link, Protocol, Supervisor};
use crate::media_link::MediaLink;

pub type BrowserEvent = ChildEvent<BrowserToCore>;

struct BrowserProtocol;

impl Protocol for BrowserProtocol {
    type Out = CoreToBrowser;
    type In = BrowserToCore;
    const NAME: &'static str = "browser-host";

    fn hello() -> CoreToBrowser {
        CoreToBrowser::Hello {
            version: PROTOCOL_VERSION.into(),
        }
    }
    fn heartbeat() -> CoreToBrowser {
        CoreToBrowser::Heartbeat
    }
    fn shutdown() -> CoreToBrowser {
        CoreToBrowser::Shutdown
    }
    fn hello_version(msg: &BrowserToCore) -> Option<&str> {
        match msg {
            BrowserToCore::Hello { version } => Some(version),
            _ => None,
        }
    }
    fn is_heartbeat(msg: &BrowserToCore) -> bool {
        matches!(msg, BrowserToCore::Heartbeat)
    }
}

pub struct BrowserHost {
    supervisor: Option<Supervisor>,
}

impl BrowserHost {
    /// Ruta del binario: `TOMATE_BROWSER_HOST` o `tomate-browser-host` junto al ejecutable actual.
    /// En Flatpak es el lanzador que pasa por `zypak-wrapper`.
    pub fn default_path() -> PathBuf {
        if let Some(p) = std::env::var_os("TOMATE_BROWSER_HOST") {
            return p.into();
        }
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("tomate-browser-host")))
            .unwrap_or_else(|| "tomate-browser-host".into())
    }

    /// Argumentos por defecto: `--no-sandbox` salvo que `TOMATE_BROWSER_SANDBOX=1`. El manifiesto
    /// de Flatpak la pone, porque allí el sandbox de Chromium funciona con zypak.
    pub fn default_args() -> Vec<String> {
        if std::env::var("TOMATE_BROWSER_SANDBOX").is_ok_and(|v| v == "1") {
            Vec::new()
        } else {
            vec!["--no-sandbox".to_string()]
        }
    }

    /// Lanza el browser-host. `args` va tal cual (por ejemplo `--no-sandbox` fuera de Flatpak).
    ///
    /// `after` es el cierre en curso de un browser-host anterior: el nuevo no arranca hasta que
    /// termine, porque los dos usarían la misma caché de CEF y el `on_stop` del viejo borraría el
    /// enlace de medios del nuevo. Espera el hilo del supervisor, no el llamante.
    pub fn spawn(
        path: PathBuf,
        args: Vec<String>,
        media: Arc<MediaLink>,
        after: Option<JoinHandle<()>>,
    ) -> (BrowserHost, mpsc::Receiver<BrowserEvent>) {
        let (m1, m2) = (media.clone(), media);
        let hooks = Hooks {
            on_start: Box::new(move |tx: Link| {
                m1.browser_started(&tx);
                Ok(())
            }),
            on_stop: Box::new(move || m2.browser_stopped()),
        };
        let (supervisor, events) = Supervisor::spawn::<BrowserProtocol>(path, args, hooks, after);
        (
            BrowserHost {
                supervisor: Some(supervisor),
            },
            events,
        )
    }

    /// Pide al browser-host que cierre sus vistas y termine, y espera al supervisor.
    pub fn shutdown(mut self) {
        if let Some(s) = self.supervisor.take() {
            s.shutdown();
        }
    }
}
