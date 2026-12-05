//! Audio por aplicación (sección 5, spike 4). Un hilo con su propio bucle de PipeWire vigila el
//! registro: anuncia las aplicaciones que reproducen audio y enlaza los puertos de salida de sus
//! streams con la captura (`pipewiresrc` con `autoconnect=false`) de cada fuente que las pide.
//! PipeWire mezcla en el puerto de captura los enlaces de varios streams de la misma aplicación.
//!
//! La identidad se lee del nodo y de su cliente: hay streams que no llevan el binario en el nodo.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pipewire as pw;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;
use tomate_protocol::engine::{AudioApp, Id};

use crate::ctx::{Event, log};

/// Prefijo del `node.name` de las capturas del motor; sus nodos nunca se anuncian ni se enlazan
/// como aplicación.
pub(crate) const NODE_PREFIX: &str = "tomate-";

enum Cmd {
    /// La captura con ese `node.name` debe recibir los streams de `app`.
    Set {
        id: Id,
        node: String,
        app: AudioApp,
    },
    /// La captura con ese `node.name` se retira.
    Remove {
        node: String,
    },
    Quit,
}

/// Extremo del hilo de PipeWire que usa el hilo de control del motor.
pub(crate) struct AppWatcher {
    tx: pw::channel::Sender<Cmd>,
    thread: Option<thread::JoinHandle<()>>,
}

impl AppWatcher {
    /// Lanza el hilo y espera a su primera conexión con PipeWire.
    pub fn start(events: mpsc::Sender<Event>) -> Result<AppWatcher, String> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("pipewire-apps".into())
            .spawn(move || run(rx, events, ready_tx))
            .map_err(|e| format!("hilo de PipeWire: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(AppWatcher {
                tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("el hilo de PipeWire terminó al arrancar".into()),
        }
    }

    pub fn set(&self, id: &Id, node: &str, app: &AudioApp) {
        let _ = self.tx.send(Cmd::Set {
            id: id.clone(),
            node: node.to_string(),
            app: app.clone(),
        });
    }

    pub fn remove(&self, node: &str) {
        let _ = self.tx.send(Cmd::Remove {
            node: node.to_string(),
        });
    }
}

impl Drop for AppWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Captura de una fuente: su aplicación y si tiene algún stream enlazado (lo último anunciado).
struct Target {
    id: Id,
    app: AudioApp,
    linked: Option<bool>,
}

struct Node {
    class: String,
    client: Option<u32>,
    name: String,
    binary: Option<String>,
    app_name: Option<String>,
}

struct Port {
    node: u32,
    output: bool,
    channel: String,
    monitor: bool,
}

#[derive(Default)]
struct State {
    /// Cliente → (binario, nombre de la aplicación).
    clients: HashMap<u32, (Option<String>, Option<String>)>,
    nodes: HashMap<u32, Node>,
    ports: HashMap<u32, Port>,
    /// `node.name` de la captura → lo que pide.
    targets: HashMap<String, Target>,
    /// Enlaces creados: (puerto de salida, puerto de entrada) → proxy. Al soltar el proxy, el
    /// enlace desaparece con él (no lleva `object.linger`).
    links: HashMap<(u32, u32), pw::link::Link>,
    /// Última lista anunciada.
    apps: Option<Vec<AudioApp>>,
}

impl State {
    /// Binario y nombre de la aplicación de un nodo, completados con los de su cliente.
    fn identity<'a>(&'a self, n: &'a Node) -> (Option<&'a str>, Option<&'a str>) {
        let client = n.client.and_then(|c| self.clients.get(&c));
        let binary = n
            .binary
            .as_deref()
            .or_else(|| client.and_then(|c| c.0.as_deref()));
        let name = n
            .app_name
            .as_deref()
            .or_else(|| client.and_then(|c| c.1.as_deref()));
        (binary, name)
    }

    /// Stream de reproducción de otra aplicación.
    fn is_app_stream(&self, n: &Node) -> bool {
        if n.class != "Stream/Output/Audio" || n.name.starts_with(NODE_PREFIX) {
            return false;
        }
        let (binary, _) = self.identity(n);
        !binary.is_some_and(|b| b.starts_with(NODE_PREFIX))
    }

    fn app_list(&self) -> Vec<AudioApp> {
        let set: BTreeSet<AudioApp> = self
            .nodes
            .values()
            .filter(|n| self.is_app_stream(n))
            .filter_map(|n| {
                let (binary, name) = self.identity(n);
                let name = name.or(binary)?;
                Some(AudioApp {
                    binary: binary.map(str::to_string),
                    name: name.to_string(),
                })
            })
            .collect();
        set.into_iter().collect()
    }

    /// Enlaces que deberían existir: (salida, entrada) → `node.name` de la captura.
    fn wanted(&self) -> HashMap<(u32, u32), &str> {
        let mut out = HashMap::new();
        for (target_name, t) in &self.targets {
            let Some((&ours, _)) = self.nodes.iter().find(|(_, n)| &n.name == target_name) else {
                continue;
            };
            let inputs: HashMap<&str, u32> = self
                .ports
                .iter()
                .filter(|(_, p)| p.node == ours && !p.output)
                .map(|(id, p)| (p.channel.as_str(), *id))
                .collect();
            for (&id, p) in &self.ports {
                if !p.output || p.monitor {
                    continue;
                }
                let Some(n) = self.nodes.get(&p.node) else {
                    continue;
                };
                if !self.is_app_stream(n) {
                    continue;
                }
                let (binary, name) = self.identity(n);
                if !t.app.matches(binary, name) {
                    continue;
                }
                // WirePlumber da a los puertos del stream la disposición de la salida: con una
                // salida estéreo llegan FL/FR aunque el audio sea mono o 5.1 (spike 4). Con otra
                // disposición solo se toman FL y FR.
                let to: &[&str] = match p.channel.as_str() {
                    "MONO" => &["FL", "FR"],
                    "FL" => &["FL"],
                    "FR" => &["FR"],
                    _ => &[],
                };
                for ch in to {
                    if let Some(&input) = inputs.get(ch) {
                        out.insert((id, input), target_name.as_str());
                    }
                }
            }
        }
        out
    }
}

fn opt(props: &DictRef, key: &str) -> Option<String> {
    props.get(key).filter(|v| !v.is_empty()).map(str::to_string)
}

/// Bucle del hilo: conecta, vigila y, si se pierde la conexión, vuelve a conectar.
fn run(
    rx: pw::channel::Receiver<Cmd>,
    events: mpsc::Sender<Event>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    pw::init();
    let mut rx = Some(rx);
    let mut ready = Some(ready);
    // Las capturas pedidas sobreviven a una reconexión.
    let mut targets: HashMap<String, Target> = HashMap::new();
    loop {
        match session(&mut rx, &events, &mut targets, &mut ready) {
            Ok(true) => return,
            Ok(false) => log("conexión con PipeWire perdida; se reintenta en 2 s"),
            Err(e) => {
                // La primera conexión la espera `AppWatcher::start`, que informa del error.
                if let Some(ready) = ready.take() {
                    let _ = ready.send(Err(e));
                    return;
                }
                log(format!("PipeWire (aplicaciones): {e}; se reintenta en 2 s"));
            }
        }
        let _ = events.send(Event::AudioApps(Vec::new()));
        for t in targets.values_mut() {
            t.linked = None;
        }
        thread::sleep(Duration::from_secs(2));
    }
}

/// Una conexión con PipeWire, hasta que se pierde o llega `Quit` (devuelve `true`). El receptor
/// de órdenes vuelve a `rx` al terminar.
fn session(
    rx: &mut Option<pw::channel::Receiver<Cmd>>,
    events: &mpsc::Sender<Event>,
    targets: &mut HashMap<String, Target>,
    ready: &mut Option<mpsc::Sender<Result<(), String>>>,
) -> Result<bool, String> {
    let mainloop =
        pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("bucle de PipeWire: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|e| format!("contexto de PipeWire: {e}"))?;
    let core = context
        .connect_rc(None)
        .map_err(|e| format!("conexión con PipeWire: {e}"))?;
    let registry = core
        .get_registry_rc()
        .map_err(|e| format!("registro de PipeWire: {e}"))?;
    if let Some(r) = ready.take() {
        let _ = r.send(Ok(()));
    }

    let state = Rc::new(RefCell::new(State {
        targets: std::mem::take(targets),
        ..State::default()
    }));
    let quit = Rc::new(RefCell::new(false));

    let _core_listener = {
        let mainloop = mainloop.clone();
        core.add_listener_local()
            .error(move |id, _seq, res, msg| {
                log(format!(
                    "PipeWire (aplicaciones): error en {id}: {msg} ({res})"
                ));
                if id == pw::core::PW_ID_CORE {
                    mainloop.quit();
                }
            })
            .register()
    };

    let sync = {
        let (state, core, events) = (state.clone(), core.clone(), events.clone());
        Rc::new(move || reconcile(&mut state.borrow_mut(), &core, &events))
    };

    let _reg_listener = {
        let (state, sync) = (state.clone(), sync.clone());
        let (state2, sync2) = (state.clone(), sync.clone());
        registry
            .add_listener_local()
            .global(move |g| {
                let Some(props) = g.props else { return };
                {
                    let mut s = state.borrow_mut();
                    match g.type_ {
                        ObjectType::Client => {
                            s.clients.insert(
                                g.id,
                                (
                                    opt(props, "application.process.binary"),
                                    opt(props, "application.name"),
                                ),
                            );
                        }
                        ObjectType::Node => {
                            s.nodes.insert(
                                g.id,
                                Node {
                                    class: props.get("media.class").unwrap_or("").to_string(),
                                    client: props.get("client.id").and_then(|c| c.parse().ok()),
                                    name: props.get("node.name").unwrap_or("").to_string(),
                                    binary: opt(props, "application.process.binary"),
                                    app_name: opt(props, "application.name"),
                                },
                            );
                        }
                        ObjectType::Port => {
                            let Some(node) = props.get("node.id").and_then(|n| n.parse().ok())
                            else {
                                return;
                            };
                            s.ports.insert(
                                g.id,
                                Port {
                                    node,
                                    output: props.get("port.direction") == Some("out"),
                                    channel: props.get("audio.channel").unwrap_or("").to_string(),
                                    monitor: props.get("port.monitor") == Some("true"),
                                },
                            );
                        }
                        _ => return,
                    }
                }
                sync();
            })
            .global_remove(move |id| {
                let changed = {
                    let mut s = state2.borrow_mut();
                    let a = s.nodes.remove(&id).is_some();
                    let b = s.ports.remove(&id).is_some();
                    let c = s.clients.remove(&id).is_some();
                    a || b || c
                };
                if changed {
                    sync2();
                }
            })
            .register()
    };

    let on_cmd = {
        let (state, sync, mainloop, quit) =
            (state.clone(), sync.clone(), mainloop.clone(), quit.clone());
        move |cmd| {
            match cmd {
                Cmd::Set { id, node, app } => {
                    state.borrow_mut().targets.insert(
                        node,
                        Target {
                            id,
                            app,
                            linked: None,
                        },
                    );
                }
                Cmd::Remove { node } => {
                    let mut s = state.borrow_mut();
                    s.targets.remove(&node);
                }
                Cmd::Quit => {
                    *quit.borrow_mut() = true;
                    mainloop.quit();
                    return;
                }
            }
            sync();
        }
    };
    let attached = rx.take().unwrap().attach(mainloop.loop_(), on_cmd);

    mainloop.run();

    *rx = Some(attached.deattach());
    let mut s = state.borrow_mut();
    s.links.clear();
    *targets = std::mem::take(&mut s.targets);
    let quit = *quit.borrow();
    Ok(quit)
}

/// Ajusta los enlaces a lo pedido y anuncia los cambios de la lista y de cada captura.
fn reconcile(s: &mut State, core: &pw::core::CoreRc, events: &mpsc::Sender<Event>) {
    let wanted: HashMap<(u32, u32), String> = s
        .wanted()
        .into_iter()
        .map(|(k, v)| (k, v.to_string()))
        .collect();
    s.links.retain(|k, _| wanted.contains_key(k));
    for &(o, i) in wanted.keys() {
        if s.links.contains_key(&(o, i)) {
            continue;
        }
        let (onode, inode) = (s.ports[&o].node, s.ports[&i].node);
        let props = pw::properties::properties! {
            "link.output.port" => o.to_string(),
            "link.input.port" => i.to_string(),
            "link.output.node" => onode.to_string(),
            "link.input.node" => inode.to_string(),
        };
        match core.create_object::<pw::link::Link>("link-factory", &props) {
            Ok(l) => {
                s.links.insert((o, i), l);
            }
            Err(e) => log(format!("PipeWire: no se pudo enlazar {o}→{i}: {e}")),
        }
    }

    let linked: HashSet<&str> = wanted.values().map(String::as_str).collect();
    let mut changes = Vec::new();
    for (node, t) in s.targets.iter_mut() {
        let now = linked.contains(node.as_str());
        if t.linked != Some(now) {
            t.linked = Some(now);
            log(format!(
                "fuente «{}»: {}",
                t.id,
                if now {
                    format!("enlazada con «{}»", t.app.name)
                } else {
                    format!("sin streams de «{}»", t.app.name)
                }
            ));
            changes.push(Event::AppLinked {
                id: t.id.clone(),
                node: node.clone(),
                linked: now,
            });
        }
    }
    for ev in changes {
        let _ = events.send(ev);
    }

    let apps = s.app_list();
    if s.apps.as_ref() != Some(&apps) {
        s.apps = Some(apps.clone());
        let _ = events.send(Event::AudioApps(apps));
    }
}
