//! Procesos hijos: el browser-host se lanza solo mientras haya fuentes web, y los eventos del
//! motor actualizan el estado de ejecución que muestra la instantánea.

use std::thread;

use tomate_protocol::engine::{EngineToCore, ObjectState};

use super::{Core, Input, forward};
use crate::client::ProcessState;
use crate::processes::browser::BrowserHost;
use crate::processes::child::ChildEvent;
use crate::processes::engine::HostEvent;

impl Core {
    /// Lanza el browser-host si hay alguna fuente web y lo cierra si no queda ninguna.
    pub(super) fn update_browser_host(&mut self) {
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

    pub(super) fn engine_event(&mut self, ev: HostEvent) {
        match ev {
            ChildEvent::Started { .. } => self.engine_state = ProcessState::Running,
            ChildEvent::Exited { reason } => {
                self.engine_state = ProcessState::Restarting { reason };
                self.statuses.clear();
                self.audio_apps.clear();
            }
            ChildEvent::Message(EngineToCore::Capabilities(c)) => self.capabilities = Some(c),
            ChildEvent::Message(EngineToCore::AudioApps(apps)) => self.audio_apps = apps,
            ChildEvent::Message(EngineToCore::SourceSize {
                source,
                width,
                height,
            }) => self.source_size(source.0, width, height),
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
}
