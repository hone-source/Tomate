//! Binario de desarrollo: maneja el motor a través del supervisor del núcleo hasta que exista la
//! UI. No es la app.
//!
//! Uso: `tomate-dev <spec.toml>`. El archivo no lleva stream keys: la de cada destino con
//! `uses_key = true` se lee de `TOMATE_DEV_KEY_<ID>` (id en mayúsculas, lo que no sea letra o
//! número pasa a `_`) al ejecutar `start`.
//!
//! Fuentes web: una URL sin esquema es una ruta relativa al archivo. `TOMATE_DEV_URL_<ID>`
//! sustituye la URL del archivo, para no escribir en él el token de un widget real. El
//! browser-host se lanza cuando hay alguna fuente web y se para cuando no queda ninguna; fuera de
//! Flatpak va con `--no-sandbox` salvo que `TOMATE_BROWSER_SANDBOX=1`.
//!
//! Órdenes por la entrada estándar: `reload`, `start <destino>`, `stop <destino>`,
//! `reload-web <fuente>`, `quit`.

use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use tomate_core::processes::browser::{BrowserEvent, BrowserHost};
use tomate_core::processes::child::ChildEvent;
use tomate_core::processes::engine::{EngineHost, HostEvent};
use tomate_core::services::portal::{CaptureKind, ScreenCapture};
use tomate_core::spec::SpecModel;
use tomate_protocol::engine::{
    AudioLevel, EngineSpec, EngineToCore, Id, LEVEL_INTERVAL_MS, Levels, Secret, SourceKind,
};

struct Dev {
    path: String,
    host: EngineHost,
    browser: Option<BrowserHost>,
    model: SpecModel,
    screens: HashMap<Id, ScreenCapture>,
}

impl Dev {
    /// Lee el archivo, abre el portal para cada fuente de pantalla nueva y envía el spec.
    fn reload(&mut self) -> Result<(), String> {
        let text =
            std::fs::read_to_string(&self.path).map_err(|e| format!("{}: {e}", self.path))?;
        let mut desired: EngineSpec =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", self.path))?;
        let dir = Path::new(&self.path)
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf();
        for s in &mut desired.sources {
            let id = s.id.clone();
            if let SourceKind::Browser { url, .. } = &mut s.kind {
                if let Ok(u) = std::env::var(env_var("TOMATE_DEV_URL", &id)) {
                    *url = u;
                } else if !url.contains("://") {
                    let p = dir
                        .join(&*url)
                        .canonicalize()
                        .map_err(|e| format!("fuente «{id}»: {url}: {e}"))?;
                    *url = format!("file://{}", p.display());
                }
            }
            if let SourceKind::Screen { node_id } = &mut s.kind {
                if !self.screens.contains_key(&s.id) {
                    println!("abriendo el portal de pantalla para «{}»…", s.id);
                    let cap = ScreenCapture::open(CaptureKind::Screen, None, None)?;
                    let fd = cap
                        .remote
                        .try_clone()
                        .map_err(|e| format!("duplicar el remoto: {e}"))?;
                    self.host.set_remote(s.id.clone(), fd, cap.node_id);
                    self.screens.insert(s.id.clone(), cap);
                }
                *node_id = self.screens[&s.id].node_id;
            }
        }
        let gone: Vec<Id> = self
            .screens
            .keys()
            .filter(|id| !desired.sources.iter().any(|s| &s.id == *id))
            .cloned()
            .collect();
        for id in gone {
            self.host.forget_remote(&id);
            self.screens.remove(&id).unwrap().close();
        }
        if self.model.replace(desired).map_err(|e| e.to_string())? {
            self.host.apply(self.model.spec().clone());
            println!("spec enviado");
        } else {
            println!("sin cambios");
        }
        self.update_browser_host();
        Ok(())
    }

    /// Lanza el browser-host si hay alguna fuente web y lo para si no queda ninguna.
    fn update_browser_host(&mut self) {
        let wanted = self
            .model
            .spec()
            .sources
            .iter()
            .any(|s| matches!(s.kind, SourceKind::Browser { .. }));
        if wanted && self.browser.is_none() {
            let (b, events) = BrowserHost::spawn(
                BrowserHost::default_path(),
                BrowserHost::default_args(),
                self.host.media(),
                None,
            );
            thread::spawn(move || {
                for ev in events {
                    print_browser_event(ev);
                }
            });
            self.browser = Some(b);
        } else if !wanted && let Some(b) = self.browser.take() {
            println!("[browser-host] sin fuentes web: se cierra");
            b.shutdown();
        }
    }

    fn reload_web(&self, id: &Id) -> Result<(), String> {
        if !self
            .model
            .spec()
            .sources
            .iter()
            .any(|s| &s.id == id && matches!(s.kind, SourceKind::Browser { .. }))
        {
            return Err(format!("«{id}» no es una fuente web"));
        }
        if self.host.reload_browser(id.clone()) {
            Ok(())
        } else {
            Err("el motor no está conectado".into())
        }
    }

    fn start(&mut self, id: &Id) -> Result<(), String> {
        let d = self
            .model
            .spec()
            .destinations
            .iter()
            .find(|d| &d.id == id)
            .ok_or_else(|| format!("destino desconocido «{id}»"))?;
        if d.uses_key {
            let var = env_var("TOMATE_DEV_KEY", id);
            let key = std::env::var(&var).map_err(|_| format!("falta {var}"))?;
            // La key va al motor antes de habilitar el destino, en un solo sentido (regla 9).
            self.host.set_key(id.clone(), Secret::new(key));
        }
        if self
            .model
            .set_enabled(id, true)
            .map_err(|e| e.to_string())?
        {
            self.host.apply(self.model.spec().clone());
        }
        Ok(())
    }

    fn stop(&mut self, id: &Id) -> Result<(), String> {
        if self
            .model
            .set_enabled(id, false)
            .map_err(|e| e.to_string())?
        {
            self.host.apply(self.model.spec().clone());
        }
        self.host.forget_key(id);
        Ok(())
    }
}

fn env_var(prefix: &str, id: &Id) -> String {
    let suffix: String =
        id.0.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
    format!("{prefix}_{suffix}")
}

fn print_event(ev: HostEvent) {
    match ev {
        HostEvent::Started { pid } => println!("[motor] en marcha (pid {pid})"),
        HostEvent::Exited { reason } => println!("[motor] terminado: {reason}"),
        HostEvent::Message(EngineToCore::Status(s)) => {
            println!(
                "[estado] {:?} rev {}: {:?}",
                s.object, s.applied_rev, s.state
            )
        }
        HostEvent::Message(EngineToCore::Capabilities(c)) => println!("[capacidades] {c:?}"),
        HostEvent::Message(EngineToCore::Error(e)) => println!("[error] {e:?}"),
        HostEvent::Message(EngineToCore::Levels(l)) => print_levels(&l),
        HostEvent::Message(other) => println!("[motor] {other:?}"),
    }
}

/// Los niveles llegan unas 20 veces por segundo: se muestra uno de cada segundo.
fn print_levels(l: &Levels) {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if !COUNT
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(1000 / LEVEL_INTERVAL_MS)
    {
        return;
    }
    let fmt = |lv: &AudioLevel| format!("pico {:?} rms {:?} dB", lv.peak_db, lv.rms_db);
    if let Some(p) = &l.program {
        println!("[niveles] salida: {}", fmt(p));
    }
    for (id, lv) in &l.sources {
        println!("[niveles] {id}: {}", fmt(lv));
    }
}

fn print_browser_event(ev: BrowserEvent) {
    match ev {
        ChildEvent::Started { pid } => println!("[browser-host] en marcha (pid {pid})"),
        ChildEvent::Exited { reason } => println!("[browser-host] terminado: {reason}"),
        ChildEvent::Message(m) => println!("[browser-host] {m:?}"),
    }
}

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("uso: tomate-dev <spec.toml>");
        return ExitCode::from(2);
    };
    let (host, events) = EngineHost::spawn(EngineHost::default_engine_path(), None);
    thread::spawn(move || {
        for ev in events {
            print_event(ev);
        }
    });
    let mut dev = Dev {
        path,
        host,
        browser: None,
        model: SpecModel::new(),
        screens: HashMap::new(),
    };
    if let Err(e) = dev.reload() {
        eprintln!("{e}");
        return ExitCode::from(1);
    }
    const HELP: &str =
        "órdenes: reload | start <destino> | stop <destino> | reload-web <fuente> | quit";
    println!("{HELP}");
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let mut words = line.split_whitespace();
        let result = match (words.next(), words.next()) {
            (Some("reload"), None) => dev.reload(),
            (Some("start"), Some(id)) => dev.start(&Id::from(id)),
            (Some("stop"), Some(id)) => dev.stop(&Id::from(id)),
            (Some("reload-web"), Some(id)) => dev.reload_web(&Id::from(id)),
            (Some("quit"), None) => break,
            (None, _) => Ok(()),
            _ => Err(HELP.into()),
        };
        if let Err(e) = result {
            println!("error: {e}");
        }
    }
    let Dev {
        host,
        browser,
        screens,
        ..
    } = dev;
    if let Some(b) = browser {
        b.shutdown();
    }
    host.shutdown();
    for (_, s) in screens {
        s.close();
    }
    ExitCode::SUCCESS
}
