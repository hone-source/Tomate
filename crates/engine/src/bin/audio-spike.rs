//! Spike 4: audio por aplicación. Binario de medición, no código de producción.
//!
//! Un hilo de PipeWire vigila el registro y enlaza los puertos de salida de cada
//! `Stream/Output/Audio` de la aplicación pedida con la entrada de un `pipewiresrc` con
//! `autoconnect=false`. La fuente entrega por `appsink` a un `appsrc` de un `P` mínimo igual que el
//! del motor (`audiomixer` con una base de silencio), que acaba en un `appsink` de medición.
//!
//! Uso: `tomate-audio-spike <aplicación> [--seconds N] [--detach-silent MS]
//! [--stream-prop clave=valor]… [--src-prop clave=valor]…`. La aplicación se
//! compara, sin distinguir mayúsculas, con `application.process.binary`, `application.name` y el
//! app id de Flatpak, del nodo o de su cliente.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use pipewire as pw;
use pw::types::ObjectType;

const AUDIO_CAPS: &str = "audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved";
/// Nombre del nodo de captura, único por proceso.
fn our_node() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| format!("tomate-spike-app-{}", std::process::id()))
}

static START: OnceLock<Instant> = OnceLock::new();

fn log(msg: impl AsRef<str>) {
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f64();
    println!("[{t:9.3}] {}", msg.as_ref());
}

struct Opts {
    app: String,
    seconds: u64,
    /// Si no es 0, la fuente suelta su pad de `P` tras este silencio de la fuente (sin buffers).
    detach_silent_ms: u64,
    /// Propiedades extra del stream de `pipewiresrc` (`--stream-prop clave=valor`).
    stream_props: Vec<(String, String)>,
    /// Propiedades del elemento `pipewiresrc` (`--src-prop clave=valor`).
    src_props: Vec<(String, String)>,
}

fn opts() -> Opts {
    let mut a = std::env::args().skip(1);
    let mut o = Opts {
        app: a.next().expect("falta la aplicación"),
        seconds: 60,
        detach_silent_ms: 0,
        stream_props: Vec::new(),
        src_props: Vec::new(),
    };
    while let Some(k) = a.next() {
        match k.as_str() {
            "--seconds" => o.seconds = a.next().unwrap().parse().unwrap(),
            "--detach-silent" => o.detach_silent_ms = a.next().unwrap().parse().unwrap(),
            "--src-prop" => {
                let kv = a.next().unwrap();
                let (k, v) = kv.split_once('=').expect("clave=valor");
                o.src_props.push((k.to_string(), v.to_string()));
            }
            "--stream-prop" => {
                let kv = a.next().unwrap();
                let (k, v) = kv.split_once('=').expect("clave=valor");
                o.stream_props.push((k.to_string(), v.to_string()));
            }
            other => panic!("opción desconocida: {other}"),
        }
    }
    o
}

fn main() {
    START.get_or_init(Instant::now);
    let o = opts();
    gst::init().unwrap();
    let app = o.app.to_lowercase();
    std::thread::spawn(move || pipewire_thread(&app));
    run_gst(&o);
    std::process::exit(0);
}

// ---------------------------------------------------------------- PipeWire

#[derive(Default)]
struct PwState {
    /// Cliente → nombres con los que se compara (binario, nombre, app id).
    clients: HashMap<u32, Vec<String>>,
    /// Nodo → (clase, cliente, nombres propios, nombre del nodo).
    nodes: HashMap<u32, (String, Option<u32>, Vec<String>, String)>,
    /// Puerto → (nodo, dirección, canal, monitor).
    ports: HashMap<u32, (u32, String, String, bool)>,
    /// Nodos de la aplicación ya anunciados (para registrar altas y bajas una vez).
    matched: HashSet<u32>,
    /// Enlaces creados: (puerto de salida, puerto de entrada) → proxy.
    links: HashMap<(u32, u32), (pw::link::Link, Instant)>,
}

fn names(props: &pw::spa::utils::dict::DictRef) -> Vec<String> {
    [
        "application.process.binary",
        "application.name",
        "pipewire.access.portal.app_id",
    ]
    .iter()
    .filter_map(|k| props.get(k))
    .map(str::to_lowercase)
    .collect()
}

impl PwState {
    fn matches(&self, node: u32, app: &str) -> bool {
        let Some((class, client, own, _)) = self.nodes.get(&node) else {
            return false;
        };
        if class != "Stream/Output/Audio" {
            return false;
        }
        let from_client = client
            .and_then(|c| self.clients.get(&c))
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        own.iter().chain(from_client).any(|n| n == app)
    }

    fn our_node(&self) -> Option<u32> {
        self.nodes
            .iter()
            .find(|(_, n)| n.3 == our_node())
            .map(|(id, _)| *id)
    }

    /// Enlaces que deberían existir: (salida, entrada).
    fn wanted(&self, app: &str) -> HashSet<(u32, u32)> {
        let mut out = HashSet::new();
        let Some(ours) = self.our_node() else {
            return out;
        };
        let inputs: HashMap<&str, u32> = self
            .ports
            .iter()
            .filter(|(_, p)| p.0 == ours && p.1 == "in")
            .map(|(id, p)| (p.2.as_str(), *id))
            .collect();
        for (id, (node, dir, ch, monitor)) in &self.ports {
            if dir != "out" || *monitor || !self.matches(*node, app) {
                continue;
            }
            let targets: &[&str] = match ch.as_str() {
                "MONO" => &["FL", "FR"],
                "FL" => &["FL"],
                "FR" => &["FR"],
                _ => &[],
            };
            for t in targets {
                if let Some(inp) = inputs.get(t) {
                    out.insert((*id, *inp));
                }
            }
        }
        out
    }
}

fn pipewire_thread(app: &str) {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).expect("main loop de PipeWire");
    let context = pw::context::ContextRc::new(&mainloop, None).expect("contexto de PipeWire");
    let core = context.connect_rc(None).expect("conexión con PipeWire");
    let registry = core.get_registry_rc().expect("registro de PipeWire");
    let state = Rc::new(RefCell::new(PwState::default()));

    let _core_listener = core
        .add_listener_local()
        .error(|id, seq, res, msg| log(format!("PW error: id {id} seq {seq} res {res}: {msg}")))
        .register();

    let reconcile = {
        let (state, core, app) = (state.clone(), core.clone(), app.to_string());
        Rc::new(move || {
            let mut s = state.borrow_mut();
            let wanted = s.wanted(&app);
            s.links.retain(|k, (_, t)| {
                let keep = wanted.contains(k);
                if !keep {
                    log(format!(
                        "PW enlace {}→{} retirado tras {:.1} s",
                        k.0,
                        k.1,
                        t.elapsed().as_secs_f64()
                    ));
                }
                keep
            });
            for (o, i) in wanted {
                if s.links.contains_key(&(o, i)) {
                    continue;
                }
                let (onode, inode) = (s.ports[&o].0, s.ports[&i].0);
                let props = pw::properties::properties! {
                    "link.output.port" => o.to_string(),
                    "link.input.port" => i.to_string(),
                    "link.output.node" => onode.to_string(),
                    "link.input.node" => inode.to_string(),
                };
                match core.create_object::<pw::link::Link>("link-factory", &props) {
                    Ok(l) => {
                        log(format!(
                            "PW enlace pedido: nodo {onode} puerto {o} ({}) → puerto {i} ({})",
                            s.ports[&o].2, s.ports[&i].2
                        ));
                        s.links.insert((o, i), (l, Instant::now()));
                    }
                    Err(e) => log(format!("PW no se pudo crear el enlace {o}→{i}: {e}")),
                }
            }
        })
    };

    let _reg_listener = {
        let (state, reconcile, state2, reconcile2, app) = (
            state.clone(),
            reconcile.clone(),
            state.clone(),
            reconcile.clone(),
            app.to_string(),
        );
        registry
            .add_listener_local()
            .global(move |g| {
                let Some(props) = g.props else { return };
                let mut changed = false;
                {
                    let mut s = state.borrow_mut();
                    match g.type_ {
                        ObjectType::Client => {
                            s.clients.insert(g.id, names(props));
                            changed = true;
                        }
                        ObjectType::Node => {
                            let class = props.get("media.class").unwrap_or("").to_string();
                            let client = props.get("client.id").and_then(|c| c.parse().ok());
                            let name = props.get("node.name").unwrap_or("").to_string();
                            s.nodes
                                .insert(g.id, (class, client, names(props), name.clone()));
                            if name == our_node() {
                                log(format!("PW nodo propio {} ({:?})", g.id, g.permissions));
                            }
                            if s.matches(g.id, &app) && s.matched.insert(g.id) {
                                log(format!(
                                    "PW nodo de la aplicación +{} «{}» media.name «{}» permisos {:?}",
                                    g.id,
                                    name,
                                    props.get("media.name").unwrap_or(""),
                                    g.permissions
                                ));
                            }
                            changed = true;
                        }
                        ObjectType::Port => {
                            let node = props.get("node.id").and_then(|n| n.parse().ok());
                            if let Some(node) = node {
                                s.ports.insert(
                                    g.id,
                                    (
                                        node,
                                        props.get("port.direction").unwrap_or("").to_string(),
                                        props.get("audio.channel").unwrap_or("").to_string(),
                                        props.get("port.monitor") == Some("true"),
                                    ),
                                );
                                changed = true;
                            }
                        }
                        ObjectType::Link => {
                            let o: Option<u32> =
                                props.get("link.output.port").and_then(|p| p.parse().ok());
                            let i: Option<u32> =
                                props.get("link.input.port").and_then(|p| p.parse().ok());
                            if let (Some(o), Some(i)) = (o, i)
                                && let Some((_, t)) = s.links.get(&(o, i))
                            {
                                log(format!(
                                    "PW enlace {} activo {o}→{i} en {:.1} ms",
                                    g.id,
                                    t.elapsed().as_secs_f64() * 1000.0
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                if changed {
                    reconcile();
                }
            })
            .global_remove(move |id| {
                let changed = {
                    let mut s = state2.borrow_mut();
                    if s.matched.remove(&id) {
                        log(format!("PW nodo de la aplicación -{id}"));
                    }
                    let a = s.nodes.remove(&id).is_some();
                    let b = s.ports.remove(&id).is_some();
                    let c = s.clients.remove(&id).is_some();
                    a || b || c
                };
                if changed {
                    reconcile2();
                }
            })
            .register()
    };

    mainloop.run();
}

// ---------------------------------------------------------------- GStreamer

/// Tramo continuo de la fuente (se reinicia con cada salto de pts): mide la deriva entre las
/// muestras recibidas y los pts.
#[derive(Default)]
struct Run {
    first_pts: Option<gst::ClockTime>,
    frames: u64,
}

#[derive(Default)]
struct Stats {
    /// La fuente ya entregó algún buffer desde que se enlazó la aplicación.
    src_started: bool,
    src_bufs: u64,
    src_gaps: u64,
    src_end: Option<gst::ClockTime>,
    src_peak: f32,
    src_age_max: i64,
    out_bufs: u64,
    out_gaps: u64,
    out_end: Option<gst::ClockTime>,
    out_peak: f32,
    out_lat_sum: i64,
    out_lat_max: i64,
}

fn peak(buf: &gst::BufferRef) -> f32 {
    let map = buf.map_readable().unwrap();
    map.as_slice()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c).abs())
        .fold(0.0, f32::max)
}

fn now_running(clock: &gst::Clock, base: gst::ClockTime) -> i64 {
    clock.time().nseconds() as i64 - base.nseconds() as i64
}

/// La fuente enlazada en `P`: su appsrc, el pad del mezclador y los elementos añadidos.
type Attached = (gst_app::AppSrc, gst::Pad, Vec<gst::Element>);

fn run_gst(o: &Opts) {
    let clock = gst::SystemClock::obtain();

    // P: igual que el del motor, sin vídeo.
    let p = gst::parse::launch(&format!(
        "audiomixer name=amix ! {AUDIO_CAPS} ! appsink name=out sync=false \
         audiotestsrc is-live=true wave=silence ! {AUDIO_CAPS} ! amix."
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    p.use_clock(Some(&clock));
    p.set_state(gst::State::Playing).unwrap();
    p.state(gst::ClockTime::from_seconds(5)).0.unwrap();
    let base = p.base_time().unwrap();
    log(format!("P en marcha, base time {base}"));

    // S: fuente con su pipeline pequeño, mismo reloj y base time que P.
    let s = gst::parse::launch(&format!(
        "pipewiresrc name=src autoconnect=false \
         ! audio/x-raw,format=F32LE,rate=48000,channels=2 \
         ! audioconvert ! audioresample ! {AUDIO_CAPS} \
         ! appsink name=sink sync=false max-buffers=3 drop=true"
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let src = s.by_name("src").unwrap();
    let mut props = gst::Structure::builder("props")
        .field("node.name", our_node())
        .field("media.name", "Tomate spike 4")
        .build();
    for (k, v) in &o.stream_props {
        props.set(k.as_str(), v.as_str());
    }
    log(format!("S stream-properties: {props}"));
    src.set_property("stream-properties", props);
    for (k, v) in &o.src_props {
        src.set_property_from_str(k, v);
        log(format!("S pipewiresrc {k}={v}"));
    }
    s.use_clock(Some(&clock));
    s.set_start_time(gst::ClockTime::NONE);
    s.set_base_time(base);

    let stats = Arc::new(Mutex::new(Stats::default()));
    let run = Arc::new(Mutex::new(Run::default()));
    let last_src = Arc::new(AtomicU64::new(0));
    let detached = Arc::new(AtomicBool::new(true));
    let slot: Arc<Mutex<Option<Attached>>> = Arc::default();

    let amix = p.by_name("amix").unwrap();
    let link_to_p = {
        let (p, amix) = (p.clone(), amix.clone());
        move |caps: &gst::CapsRef| -> Attached {
            // Mismos parámetros que `Link::link` del motor.
            let appsrc = gst_app::AppSrc::builder()
                .caps(&caps.to_owned())
                .format(gst::Format::Time)
                .is_live(true)
                .do_timestamp(false)
                .build();
            appsrc.set_property_from_str("leaky-type", "downstream");
            appsrc.set_property("max-buffers", 3u64);
            appsrc.set_property("min-latency", 0i64);
            appsrc.set_property("max-latency", 1_000_000_000i64);
            let conv = gst::ElementFactory::make("audioconvert").build().unwrap();
            let res = gst::ElementFactory::make("audioresample").build().unwrap();
            let els = vec![appsrc.clone().upcast::<gst::Element>(), conv, res];
            p.add_many(&els).unwrap();
            gst::Element::link_many(&els).unwrap();
            let pad = amix.request_pad_simple("sink_%u").unwrap();
            els[2].static_pad("src").unwrap().link(&pad).unwrap();
            for e in &els {
                e.sync_state_with_parent().unwrap();
            }
            (appsrc, pad, els)
        }
    };
    let unlink_from_p = {
        let (p, amix) = (p.clone(), amix.clone());
        move |(appsrc, pad, els): Attached| {
            let _ = appsrc;
            let tail = els[2].static_pad("src").unwrap();
            let _ = tail.unlink(&pad);
            amix.release_request_pad(&pad);
            for e in &els {
                let _ = e.set_state(gst::State::Null);
            }
            let _ = p.remove_many(&els);
        }
    };

    // Buffers de la fuente.
    {
        let run = run.clone();
        let (stats, clock, last_src, detached, slot, link_to_p) = (
            stats.clone(),
            clock.clone(),
            last_src.clone(),
            detached.clone(),
            slot.clone(),
            link_to_p.clone(),
        );
        let sink = s
            .by_name("sink")
            .unwrap()
            .downcast::<gst_app::AppSink>()
            .unwrap();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sk| {
                    let sample = sk.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buf = sample.buffer_owned().unwrap();
                    let now = now_running(&clock, base);
                    last_src.store(now.max(0) as u64, Ordering::Relaxed);
                    {
                        let mut st = stats.lock().unwrap();
                        let pts = buf.pts().unwrap();
                        let dur = buf.duration().unwrap_or(gst::ClockTime::ZERO);
                        if !st.src_started {
                            st.src_started = true;
                            log(format!(
                                "S primer buffer: pts {pts}, dur {dur}, edad {:.2} ms",
                                (now - pts.nseconds() as i64) as f64 / 1e6
                            ));
                        }
                        let mut r = run.lock().unwrap();
                        if let Some(end) = st.src_end {
                            let d = pts.nseconds() as i64 - end.nseconds() as i64;
                            if d.abs() > 2_000_000 {
                                *r = Run::default();
                                st.src_gaps += 1;
                                log(format!(
                                    "S salto de pts {:+.2} ms (discont {})",
                                    d as f64 / 1e6,
                                    buf.flags().contains(gst::BufferFlags::DISCONT)
                                ));
                            }
                        }
                        r.first_pts.get_or_insert(pts);
                        r.frames += buf.size() as u64 / 8;
                        st.src_end = Some(pts + dur);
                        st.src_bufs += 1;
                        st.src_peak = st.src_peak.max(peak(&buf));
                        st.src_age_max = st.src_age_max.max(now - pts.nseconds() as i64);
                    }
                    let mut sl = slot.lock().unwrap();
                    if sl.is_none() {
                        *sl = Some(link_to_p(sample.caps().unwrap()));
                        detached.store(false, Ordering::Relaxed);
                        log("P pad de la fuente enlazado");
                    }
                    let _ = sl.as_ref().unwrap().0.push_buffer(buf);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    }

    // Salida de P.
    {
        let (stats, clock) = (stats.clone(), clock.clone());
        let out = p
            .by_name("out")
            .unwrap()
            .downcast::<gst_app::AppSink>()
            .unwrap();
        out.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sk| {
                    let sample = sk.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buf = sample.buffer().unwrap();
                    let now = now_running(&clock, base);
                    let pts = buf.pts().unwrap();
                    let dur = buf.duration().unwrap_or(gst::ClockTime::ZERO);
                    let lat = now - pts.nseconds() as i64;
                    let mut st = stats.lock().unwrap();
                    if let Some(end) = st.out_end {
                        let d = pts.nseconds() as i64 - end.nseconds() as i64;
                        if d.abs() > 1_000_000 {
                            st.out_gaps += 1;
                            log(format!(
                                "P salto de pts en la salida {:+.2} ms",
                                d as f64 / 1e6
                            ));
                        }
                    }
                    st.out_end = Some(pts + dur);
                    st.out_bufs += 1;
                    st.out_peak = st.out_peak.max(peak(buf));
                    st.out_lat_sum += lat;
                    st.out_lat_max = st.out_lat_max.max(lat);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    }

    for (name, pl) in [("P", &p), ("S", &s)] {
        let name = name.to_string();
        pl.bus().unwrap().set_sync_handler(move |_, msg| {
            match msg.view() {
                gst::MessageView::Error(e) => log(format!(
                    "{name} ERROR {}: {} ({:?})",
                    msg.src().map(|s| s.path_string()).unwrap_or_default(),
                    e.error(),
                    e.debug()
                )),
                gst::MessageView::Warning(w) => log(format!("{name} aviso: {}", w.error())),
                gst::MessageView::Latency(_) => log(format!("{name} pide recalcular la latencia")),
                _ => {}
            }
            gst::BusSyncReply::Drop
        });
    }

    // Línea base: P solo con su silencio, sin el pad de la fuente.
    std::thread::sleep(Duration::from_secs(2));
    {
        let mut st = stats.lock().unwrap();
        log(format!(
            "P sin fuente: {} bufs, lat media {:.1} ms máx {:.1} ms",
            st.out_bufs,
            st.out_lat_sum as f64 / st.out_bufs.max(1) as f64 / 1e6,
            st.out_lat_max as f64 / 1e6
        ));
        *st = Stats {
            out_end: st.out_end,
            ..Stats::default()
        };
    }

    // El cambio de estado de S va en otro hilo: se mide si bloquea.
    {
        let s = s.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            log("S set_state(Playing)…");
            let r = s.set_state(gst::State::Playing);
            log(format!(
                "S set_state(Playing) → {r:?} en {:.1} ms",
                t.elapsed().as_secs_f64() * 1000.0
            ));
        });
    }

    let cpu0 = cpu_ticks();
    let t0 = Instant::now();
    let mut prev_cpu = cpu0;
    let mut prev_t = t0;
    while t0.elapsed() < Duration::from_secs(o.seconds) {
        std::thread::sleep(Duration::from_secs(1));
        // Suelta el pad si la fuente lleva callada más de `detach_silent_ms`.
        // Cuando vuelve a llegar un buffer, el callback de S lo enlaza de nuevo.
        if o.detach_silent_ms > 0 && !detached.load(Ordering::Relaxed) {
            let silent = now_running(&clock, base) - last_src.load(Ordering::Relaxed) as i64;
            if silent > (o.detach_silent_ms * 1_000_000) as i64
                && let Some(x) = slot.lock().unwrap().take()
            {
                unlink_from_p(x);
                detached.store(true, Ordering::Relaxed);
                log(format!(
                    "P pad de la fuente soltado tras {:.0} ms sin buffers",
                    silent as f64 / 1e6
                ));
            }
        }
        let mut st = stats.lock().unwrap();
        let cpu = cpu_ticks();
        let pct =
            (cpu - prev_cpu) as f64 / ticks_per_sec() / prev_t.elapsed().as_secs_f64() * 100.0;
        prev_cpu = cpu;
        prev_t = Instant::now();
        let mut q = gst::query::Latency::new();
        let plat = if p.query(&mut q) {
            let (_, min, max) = q.result();
            format!("{min}/{}", max.map(|m| m.to_string()).unwrap_or("∞".into()))
        } else {
            "?".into()
        };
        log(format!(
            "seg: S {} bufs, {} saltos, pico {:.3}, edad máx {:.1} ms | P {} bufs, {} saltos, \
             pico {:.3}, lat media {:.1} ms máx {:.1} ms, latencia declarada {plat} | CPU {pct:.1} %",
            st.src_bufs,
            st.src_gaps,
            st.src_peak,
            st.src_age_max as f64 / 1e6,
            st.out_bufs,
            st.out_gaps,
            st.out_peak,
            if st.out_bufs > 0 {
                st.out_lat_sum as f64 / st.out_bufs as f64 / 1e6
            } else {
                0.0
            },
            st.out_lat_max as f64 / 1e6,
        ));
        {
            let r = run.lock().unwrap();
            if let (Some(first), Some(end)) = (r.first_pts, st.src_end)
                && r.frames > 0
            {
                let span = (end - first).nseconds() as f64 / 1e9;
                let samples = r.frames as f64 / 48000.0;
                log(format!(
                    "deriva del tramo: {span:.3} s de pts, {samples:.3} s de muestras, \
                     diferencia {:+.2} ms",
                    (span - samples) * 1000.0
                ));
            }
        }
        let (sg, og) = (st.src_gaps, st.out_gaps);
        *st = Stats {
            src_end: st.src_end,
            out_end: st.out_end,
            src_gaps: sg,
            out_gaps: og,
            src_started: st.src_started,
            ..Stats::default()
        };
    }
    let total = (cpu_ticks() - cpu0) as f64 / ticks_per_sec() / t0.elapsed().as_secs_f64();
    log(format!("CPU media del proceso: {:.2} %", total * 100.0));
    let _ = s.set_state(gst::State::Null);
    let _ = p.set_state(gst::State::Null);
}

/// utime + stime del proceso, en ticks.
fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split(' ').collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

fn ticks_per_sec() -> f64 {
    100.0
}
