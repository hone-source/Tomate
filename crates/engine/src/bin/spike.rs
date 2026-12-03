//! Spike 2: motor GStreamer. Binario de medición, no código de producción.
//!
//! Topología (docs/Arquitectura.md, sección 5): un pipeline de producción `P` (compositor, mezclador
//! y encoders), un pipeline pequeño por fuente que entrega por `appsink` y se reenvía a un `appsrc`
//! de `P`, y un pipeline de salida por destino que solo recibe paquetes ya codificados.
//!
//! Uso: `tomate-engine-spike <escenario> [--seconds N] [--fps 30|60] [--bitrate KBPS] [--screen]
//! [--mic] [--out DIR]`. Escenarios: `base`, `hot`, `cycles`, `drop`, `bitrate`.

use std::fmt::Write as _;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[path = "../../spike/dmabuf.rs"]
mod dmabuf;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

const W: i32 = 1920;
const H: i32 = 1080;
/// Los encoders de vídeo de GStreamer suman 1000 horas a pts y dts para que el dts nunca sea
/// negativo (`gst_video_encoder_set_min_pts`; medido: el primer paquete de `vah264enc` sale con
/// pts=1000:00:00). Hay que quitarlas antes de alinear con el audio.
const ENC_PTS_SHIFT: u64 = 3_600_000_000_000_000;

// ───────────────────────── Contexto y estadísticas ─────────────────────────

struct VPkt {
    arr: u64,
    pts: u64,
    key: bool,
    size: usize,
}

#[derive(Default)]
struct Stats {
    video: Vec<VPkt>,
    /// (llegada, pts) de los paquetes de audio.
    audio: Vec<(u64, u64)>,
    /// Retraso entre la captura de la fuente y su entrada en `P` (ns), por fuente.
    transit: Vec<(String, u64, u64)>,
    events: Vec<(u64, String)>,
}

struct Ctx {
    clock: gst::Clock,
    /// Base time de `P` (ns), fijada al arrancarlo: el eje de running time común a todos los pipelines.
    base: AtomicU64,
    stats: Mutex<Stats>,
    vcaps: Mutex<Option<gst::Caps>>,
    /// Caps del segundo perfil de codificación (720p), si existe.
    vcaps2: Mutex<Option<gst::Caps>>,
    acaps: Mutex<Option<gst::Caps>>,
    outputs: Mutex<Vec<Arc<Output>>>,
    v_pkts: AtomicU64,
    v_bytes: AtomicU64,
    a_pkts: AtomicU64,
    keys: AtomicU64,
}

impl Ctx {
    /// Tiempo de ejecución (running time) en ns: el mismo eje para todos los pipelines.
    fn now(&self) -> u64 {
        self.clock
            .time()
            .nseconds()
            .saturating_sub(self.base.load(Ordering::Relaxed))
    }

    fn base_time(&self) -> gst::ClockTime {
        gst::ClockTime::from_nseconds(self.base.load(Ordering::Relaxed))
    }

    fn log(&self, msg: impl AsRef<str>) {
        let t = self.now();
        println!("[{:8.3}] {}", t as f64 / 1e9, msg.as_ref());
        self.stats
            .lock()
            .unwrap()
            .events
            .push((t, msg.as_ref().to_string()));
    }

    fn watch_bus(self: &Arc<Self>, pipeline: &gst::Pipeline, name: &str) {
        let ctx = self.clone();
        let name = name.to_string();
        pipeline.bus().unwrap().set_sync_handler(move |_, msg| {
            use gst::MessageView;
            match msg.view() {
                MessageView::Error(e) => ctx.log(format!(
                    "ERROR en {name} ({}): {} [{:?}]",
                    msg.src()
                        .map(|s| s.path_string().to_string())
                        .unwrap_or_default(),
                    e.error(),
                    e.debug()
                )),
                MessageView::Warning(w) => ctx.log(format!(
                    "AVISO en {name} ({}): {}",
                    msg.src()
                        .map(|s| s.path_string().to_string())
                        .unwrap_or_default(),
                    w.error()
                )),
                _ => {}
            }
            gst::BusSyncReply::Pass
        });
    }

    fn on_video(&self, sample: &gst::Sample) {
        let Some(buf) = sample.buffer() else { return };
        let arr = self.now();
        if self.v_pkts.load(Ordering::Relaxed) == 0 {
            self.log(format!(
                "primer paquete de vídeo: pts={:?} dts={:?} llegada={:.3}s",
                buf.pts(),
                buf.dts(),
                arr as f64 / 1e9
            ));
        }
        let pts = buf
            .pts()
            .map_or(0, |p| p.nseconds().saturating_sub(ENC_PTS_SHIFT));
        let key = !buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
        self.v_pkts.fetch_add(1, Ordering::Relaxed);
        self.v_bytes.fetch_add(buf.size() as u64, Ordering::Relaxed);
        if key {
            self.keys.fetch_add(1, Ordering::Relaxed);
        }
        self.stats.lock().unwrap().video.push(VPkt {
            arr,
            pts,
            key,
            size: buf.size(),
        });
        *self.vcaps.lock().unwrap() = sample.caps_owned();
        for o in self.outputs.lock().unwrap().iter() {
            if o.profile == 0 {
                o.push_video(buf, key);
            }
        }
    }

    /// Paquetes del segundo perfil de codificación (rama 720p con su propio encoder).
    fn on_video2(&self, sample: &gst::Sample) {
        let Some(buf) = sample.buffer() else { return };
        let key = !buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
        *self.vcaps2.lock().unwrap() = sample.caps_owned();
        for o in self.outputs.lock().unwrap().iter() {
            if o.profile == 1 {
                o.push_video(buf, key);
            }
        }
    }

    fn on_audio(&self, sample: &gst::Sample) {
        let Some(buf) = sample.buffer() else { return };
        let arr = self.now();
        if self.a_pkts.load(Ordering::Relaxed) == 0 {
            self.log(format!(
                "primer paquete de audio: pts={:?} llegada={:.3}s",
                buf.pts(),
                arr as f64 / 1e9
            ));
        }
        let pts = buf.pts().map_or(0, |p| p.nseconds());
        self.a_pkts.fetch_add(1, Ordering::Relaxed);
        self.stats.lock().unwrap().audio.push((arr, pts));
        *self.acaps.lock().unwrap() = sample.caps_owned();
        for o in self.outputs.lock().unwrap().iter() {
            o.push_audio(buf);
        }
    }
}

// ───────────────────────── Salida (un destino) ─────────────────────────

/// Cola máxima por destino, medida en tiempo de vídeo pendiente de entregar al muxer. Al superarla se
/// descarta vídeo hasta el siguiente keyframe (nunca paquetes sueltos).
const QUEUE_MAX_NS: u64 = 2_000_000_000;
/// Si la cola sigue por encima de esto, el destino se considera atascado y se reconecta.
const STALL_NS: u64 = 8_000_000_000;

/// Pipeline de salida: `appsrc` (H.264 y AAC ya codificados) → `flvmux` → `sink`.
struct Output {
    name: String,
    /// 0 = perfil principal (1080p), 1 = segundo perfil (720p).
    profile: usize,
    pipeline: gst::Pipeline,
    v: gst_app::AppSrc,
    a: gst_app::AppSrc,
    /// pts del primer keyframe: la salida arranca en un keyframe con su propia línea de tiempo.
    offset: Mutex<Option<gst::ClockTime>>,
    /// Instante (running time, ns) y tamaño de cada buffer que llega al sink (tras `flvmux`).
    sink_times: Mutex<Vec<(u64, u32)>>,
    /// Descartando vídeo hasta el siguiente keyframe por cola llena.
    dropping: AtomicBool,
    /// Instante (running time, ns) en que empezó el descarte actual.
    drop_since: AtomicU64,
    dropped: AtomicU64,
    stalled: AtomicBool,
    ctx: Arc<Ctx>,
}

impl Output {
    /// Crea y arranca el pipeline. `sink` es la descripción del elemento final y debe llevar
    /// `name=dsink`. No se registra en `Ctx` hasta llamar a `register`: así no se acumula vídeo
    /// mientras se conecta.
    fn build(
        ctx: &Arc<Ctx>,
        name: &str,
        sink: &str,
        profile: usize,
    ) -> Result<Arc<Output>, gst::StateChangeError> {
        let desc = format!(
            "flvmux name=mux streamable=true ! {sink} \
             appsrc name=v format=time ! h264parse ! mux. \
             appsrc name=a format=time ! aacparse ! mux."
        );
        let pipeline = gst::parse::launch(&desc)
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();
        let get = |n: &str| {
            pipeline
                .by_name(n)
                .unwrap()
                .downcast::<gst_app::AppSrc>()
                .unwrap()
        };
        let (v, a) = (get("v"), get("a"));
        let vcaps = if profile == 0 {
            &ctx.vcaps
        } else {
            &ctx.vcaps2
        };
        v.set_caps(vcaps.lock().unwrap().as_ref());
        a.set_caps(ctx.acaps.lock().unwrap().as_ref());
        let out = Arc::new(Output {
            name: name.to_string(),
            profile,
            pipeline,
            v,
            a,
            offset: Mutex::new(None),
            sink_times: Mutex::new(Vec::new()),
            dropping: AtomicBool::new(false),
            drop_since: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            stalled: AtomicBool::new(false),
            ctx: ctx.clone(),
        });
        if let Some(pad) = out
            .pipeline
            .by_name("dsink")
            .and_then(|e| e.static_pad("sink"))
        {
            let (o, c) = (out.clone(), ctx.clone());
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(gst::PadProbeData::Buffer(b)) = &info.data {
                    o.sink_times
                        .lock()
                        .unwrap()
                        .push((c.now(), b.size() as u32));
                }
                gst::PadProbeReturn::Ok
            });
        }
        out.pipeline.set_state(gst::State::Playing)?;
        Ok(out)
    }

    fn register(self: &Arc<Self>, ctx: &Arc<Ctx>) {
        ctx.outputs.lock().unwrap().push(self.clone());
    }

    fn start(ctx: &Arc<Ctx>, name: &str, sink: &str) -> Arc<Output> {
        ctx.watch_bus(&gst::Pipeline::new(), name); // sin efecto; mantiene la firma de `watch_bus`
        let out = Self::build(ctx, name, sink, 0).expect("arrancar la salida");
        out.register(ctx);
        ctx.log(format!("salida «{name}» en marcha"));
        out
    }

    /// Copia del buffer con la línea de tiempo propia de la salida: `shift` quita el desfase del
    /// encoder y `off` es el pts del primer keyframe.
    fn rebased(buf: &gst::BufferRef, shift: u64, off: gst::ClockTime) -> Option<gst::Buffer> {
        let sh = gst::ClockTime::from_nseconds(shift);
        let pts = buf.pts()?.saturating_sub(sh);
        if pts < off {
            return None;
        }
        let mut b = buf.copy();
        let m = b.get_mut().unwrap();
        m.set_pts(pts - off);
        m.set_dts(buf.dts().map(|d| d.saturating_sub(sh).saturating_sub(off)));
        Some(b)
    }

    fn level_ns(&self) -> u64 {
        self.v.property::<u64>("current-level-time")
    }

    fn push_video(&self, buf: &gst::BufferRef, key: bool) {
        let mut off = self.offset.lock().unwrap();
        if off.is_none() {
            if !key {
                return;
            }
            *off = buf
                .pts()
                .map(|p| p.saturating_sub(gst::ClockTime::from_nseconds(ENC_PTS_SHIFT)));
        }
        // Cola acotada por tiempo: descartar hasta el siguiente keyframe, no paquetes sueltos.
        let level = self.level_ns();
        let now = self.ctx.now();
        if self.dropping.load(Ordering::Relaxed) {
            if now.saturating_sub(self.drop_since.load(Ordering::Relaxed)) > STALL_NS {
                self.stalled.store(true, Ordering::Relaxed);
            }
            if key && level < QUEUE_MAX_NS / 2 {
                self.dropping.store(false, Ordering::Relaxed);
                self.ctx.log(format!(
                    "«{}»: cola de vídeo en {:.0} ms, el vídeo se reanuda en un keyframe tras {:.1} s ({} frames descartados en total)",
                    self.name,
                    level as f64 / 1e6,
                    now.saturating_sub(self.drop_since.load(Ordering::Relaxed)) as f64 / 1e9,
                    self.dropped.load(Ordering::Relaxed)
                ));
            } else {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        } else if level > QUEUE_MAX_NS {
            self.dropping.store(true, Ordering::Relaxed);
            self.drop_since.store(now, Ordering::Relaxed);
            self.dropped.fetch_add(1, Ordering::Relaxed);
            self.ctx.log(format!(
                "«{}»: cola de vídeo en {:.0} ms (límite {:.0}): se descarta hasta el siguiente keyframe",
                self.name,
                level as f64 / 1e6,
                QUEUE_MAX_NS as f64 / 1e6
            ));
            return;
        }
        if let Some(b) = Self::rebased(buf, ENC_PTS_SHIFT, off.unwrap()) {
            let _ = self.v.push_buffer(b);
        }
    }

    fn push_audio(&self, buf: &gst::BufferRef) {
        let off = self.offset.lock().unwrap();
        if let Some(b) = off.and_then(|o| Self::rebased(buf, 0, o)) {
            let _ = self.a.push_buffer(b);
        }
    }

    /// Cierre ordenado con EOS (para archivos).
    fn finish(&self, ctx: &Arc<Ctx>) {
        self.deregister(ctx);
        let _ = self.v.end_of_stream();
        let _ = self.a.end_of_stream();
        let bus = self.pipeline.bus().unwrap();
        let _ = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(5),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let _ = self.pipeline.set_state(gst::State::Null);
        ctx.log(format!("salida «{}» cerrada", self.name));
    }

    fn deregister(&self, ctx: &Arc<Ctx>) {
        ctx.outputs
            .lock()
            .unwrap()
            .retain(|o| !std::ptr::eq(o.as_ref(), self));
    }
}

/// Clasificación del error de una salida RTMP. Solo hay evidencia medida de los casos recuperables
/// (conexión rechazada, cierre por el servidor, atasco); la lista de no recuperables es una
/// hipótesis sin comprobar con un servidor real (stream key inválida).
#[derive(Debug, PartialEq)]
enum ErrClass {
    Recoverable,
    Fatal,
}

fn classify(err: &gst::glib::Error, debug: Option<&str>) -> (ErrClass, String) {
    let domain = if err.is::<gst::ResourceError>() {
        format!("ResourceError::{:?}", err.kind::<gst::ResourceError>())
    } else if err.is::<gst::StreamError>() {
        format!("StreamError::{:?}", err.kind::<gst::StreamError>())
    } else if err.is::<gst::CoreError>() {
        format!("CoreError::{:?}", err.kind::<gst::CoreError>())
    } else {
        format!("{:?}", err.domain())
    };
    let text = format!("{err} {}", debug.unwrap_or("")).to_lowercase();
    let fatal = [
        "badname",
        "authenticat",
        "not authorized",
        "unauthorized",
        "forbidden",
        "invalid stream key",
    ]
    .iter()
    .any(|p| text.contains(p));
    let desc = format!("{domain}: {err} [{}]", debug.unwrap_or(""));
    (
        if fatal {
            ErrClass::Fatal
        } else {
            ErrClass::Recoverable
        },
        desc,
    )
}

fn jitter(span: f64) -> f64 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    1.0 + span * ((n % 1000) as f64 / 1000.0 * 2.0 - 1.0)
}

/// Destino RTMP supervisado: crea su salida, la vigila y, si falla, espera con retroceso exponencial
/// y variación aleatoria y vuelve a crearla. Los encoders de `P` no se detienen y mientras la salida
/// no está registrada no se le entrega ni se acumula vídeo.
struct DestStats {
    name: String,
    attempts: u64,
    failures: Vec<String>,
    /// (instante de la caída, instante en que volvió a haber buffers en el sink), en ns.
    recoveries: Vec<(u64, u64)>,
    dropped: u64,
    sink: Vec<(u64, u32)>,
}

fn run_dest(
    ctx: Arc<Ctx>,
    name: String,
    port: u16,
    profile: usize,
    max_backoff: f64,
    stop: Arc<AtomicBool>,
) -> DestStats {
    let mut st = DestStats {
        name: name.clone(),
        attempts: 0,
        failures: Vec::new(),
        recoveries: Vec::new(),
        dropped: 0,
        sink: Vec::new(),
    };
    let mut backoff = 1.0f64;
    let mut fault_at: Option<u64> = None;
    let sink = format!(
        "rtmp2sink name=dsink location=rtmp://127.0.0.1:{port}/live/key async-connect=false timeout=5 sync=false"
    );
    while !stop.load(Ordering::Relaxed) {
        let have_caps = {
            let c = if profile == 0 {
                &ctx.vcaps
            } else {
                &ctx.vcaps2
            };
            c.lock().unwrap().is_some() && ctx.acaps.lock().unwrap().is_some()
        };
        if !have_caps {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        st.attempts += 1;
        let t_try = ctx.now();
        ctx.log(format!("«{name}»: conectando (intento {})", st.attempts));
        let mut failure: Option<(ErrClass, String)> = None;
        let out = match Output::build(&ctx, &name, &sink, profile) {
            Ok(o) => Some(o),
            Err(e) => {
                failure = Some((
                    ErrClass::Recoverable,
                    format!("el pipeline no pasó a PLAYING: {e:?}"),
                ));
                None
            }
        };
        let mut live_since: Option<u64> = None;
        if let Some(out) = &out {
            let bus = out.pipeline.bus().unwrap();
            // Un error durante la conexión llega por el bus aunque set_state haya devuelto Ok.
            out.register(&ctx);
            let mut seen_sink = 0usize;
            while !stop.load(Ordering::Relaxed) {
                if let Some(m) = bus.timed_pop_filtered(
                    gst::ClockTime::from_mseconds(200),
                    &[gst::MessageType::Error, gst::MessageType::Eos],
                ) {
                    failure = Some(match m.view() {
                        gst::MessageView::Error(e) => classify(&e.error(), e.debug().as_deref()),
                        _ => (ErrClass::Recoverable, "EOS inesperado".into()),
                    });
                    break;
                }
                let n = out.sink_times.lock().unwrap().len();
                if n > 0 && live_since.is_none() {
                    let now = ctx.now();
                    live_since = Some(now);
                    ctx.log(format!(
                        "«{name}»: EN VIVO {:.2} s después de iniciar el intento",
                        (now - t_try) as f64 / 1e9
                    ));
                    if let Some(f) = fault_at.take() {
                        st.recoveries.push((f, now));
                    }
                }
                if live_since.is_some_and(|t| ctx.now() - t > 20_000_000_000) {
                    backoff = 1.0;
                }
                if out.stalled.load(Ordering::Relaxed) {
                    failure = Some((
                        ErrClass::Recoverable,
                        "destino atascado: cola de vídeo por encima del límite".into(),
                    ));
                    break;
                }
                seen_sink = n;
            }
            let _ = seen_sink;
            out.deregister(&ctx);
            st.dropped += out.dropped.load(Ordering::Relaxed);
            st.sink
                .extend(out.sink_times.lock().unwrap().iter().copied());
            let _ = out.pipeline.set_state(gst::State::Null);
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some((class, desc)) = failure {
            fault_at.get_or_insert(ctx.now());
            ctx.log(format!("«{name}»: FALLO {class:?}: {desc}"));
            st.failures.push(format!("{class:?}: {desc}"));
            if class == ErrClass::Fatal {
                ctx.log(format!("«{name}»: error no recuperable, no se reintenta"));
                break;
            }
        }
        let wait = backoff * jitter(0.25);
        ctx.log(format!("«{name}»: espera {wait:.2} s antes de reintentar"));
        let until = ctx.now() + (wait * 1e9) as u64;
        while ctx.now() < until && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
        }
        backoff = (backoff * 2.0).min(max_backoff);
    }
    st
}

// ───────────────────────── Motor: pipeline de producción ─────────────────────────

#[derive(Clone)]
enum Kind {
    /// Posición y tamaño en el lienzo.
    Video {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        z: u32,
    },
    Audio,
}

#[derive(Clone)]
struct SrcSpec {
    name: String,
    /// Descripción de gst-launch hasta justo antes del `appsink`.
    desc: String,
    kind: Kind,
}

struct SrcState {
    appsrc: Mutex<Option<gst_app::AppSrc>>,
    chain: Mutex<Vec<gst::Element>>,
    pad: Mutex<Option<gst::Pad>>,
    frames: AtomicU64,
    /// Instante (running time, ns) de la orden de alta y del primer buffer entregado a `P`.
    called: u64,
    first: AtomicU64,
    /// Audio: frames recibidos y llegada del primer y último buffer (ns), para medir la deriva.
    samples: AtomicU64,
    first_arr: AtomicU64,
    last_arr: AtomicU64,
}

impl SrcState {
    fn new(called: u64) -> SrcState {
        SrcState {
            appsrc: Mutex::new(None),
            chain: Mutex::new(Vec::new()),
            pad: Mutex::new(None),
            frames: AtomicU64::new(0),
            called,
            first: AtomicU64::new(0),
            samples: AtomicU64::new(0),
            first_arr: AtomicU64::new(0),
            last_arr: AtomicU64::new(0),
        }
    }
}

struct Source {
    name: String,
    pipeline: gst::Pipeline,
    state: Arc<SrcState>,
}

#[derive(Clone)]
struct Engine {
    ctx: Arc<Ctx>,
    prod: gst::Pipeline,
    comp: gst::Element,
    amix: gst::Element,
    venc: gst::Element,
}

impl Engine {
    fn new(fps: i32, bitrate: u32, encoder: &str, second: bool) -> Engine {
        let clock = gst::SystemClock::obtain();
        let ctx = Arc::new(Ctx {
            clock: clock.clone(),
            base: AtomicU64::new(0),
            stats: Mutex::new(Stats::default()),
            vcaps: Mutex::new(None),
            vcaps2: Mutex::new(None),
            acaps: Mutex::new(None),
            outputs: Mutex::new(Vec::new()),
            v_pkts: AtomicU64::new(0),
            v_bytes: AtomicU64::new(0),
            a_pkts: AtomicU64::new(0),
            keys: AtomicU64::new(0),
        });
        let mem = if encoder == "va" {
            "(memory:VAMemory)"
        } else {
            ""
        };
        let mk_enc = |name: &str, kbps: u32| match encoder {
            "va" => format!(
                "vah264enc name={name} bitrate={kbps} rate-control=cbr key-int-max={} b-frames=0",
                fps * 2
            ),
            "x264" => format!(
                "x264enc name={name} bitrate={kbps} speed-preset=veryfast tune=zerolatency \
                 key-int-max={} bframes=0",
                fps * 2
            ),
            other => panic!("encoder desconocido: {other}"),
        };
        let enc = mk_enc("venc", bitrate);
        let branch2 = if second {
            format!(
                "vt. ! queue ! vapostproc ! video/x-raw{mem},width=1280,height=720 ! \
                   {} ! h264parse ! video/x-h264,stream-format=avc,alignment=au ! \
                   appsink name=vout2 sync=false ",
                mk_enc("venc2", 3000)
            )
        } else {
            String::new()
        };
        let desc = format!(
            "vacompositor name=comp ! \
               video/x-raw{mem},width={W},height={H},framerate={fps}/1 ! tee name=vt \
             vt. ! queue ! {enc} ! \
               h264parse ! video/x-h264,stream-format=avc,alignment=au ! \
               appsink name=vout sync=false \
             {branch2}\
             audiomixer name=amix ! audio/x-raw,format=F32LE,rate=48000,channels=2 ! \
               audioconvert ! avenc_aac bitrate=128000 ! aacparse ! \
               audio/mpeg,mpegversion=4,stream-format=raw ! appsink name=aout sync=false \
             videotestsrc is-live=true pattern=black ! \
               video/x-raw,format=NV12,width={W},height={H},framerate={fps}/1 ! comp. \
             audiotestsrc is-live=true wave=silence ! \
               audio/x-raw,format=F32LE,rate=48000,channels=2 ! amix."
        );
        let prod = gst::parse::launch(&desc)
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();
        prod.use_clock(Some(&clock));
        let el = |n: &str| prod.by_name(n).unwrap();
        let sink = |n: &str| el(n).downcast::<gst_app::AppSink>().unwrap();
        let c1 = ctx.clone();
        sink("vout").set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    c1.on_video(&sample);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        if second {
            let c3 = ctx.clone();
            sink("vout2").set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        c3.on_video2(&sample);
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
        }
        let c2 = ctx.clone();
        sink("aout").set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    c2.on_audio(&sample);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        ctx.watch_bus(&prod, "produccion");
        let eng = Engine {
            ctx,
            comp: el("comp"),
            amix: el("amix"),
            venc: el("venc"),
            prod,
        };
        eng.prod.set_state(gst::State::Playing).unwrap();
        let base = eng.prod.base_time().expect("base_time de P");
        eng.ctx.base.store(base.nseconds(), Ordering::Relaxed);
        eng.ctx.log(format!(
            "pipeline de producción en marcha ({W}x{H}@{fps}, {bitrate} kbps)"
        ));
        eng
    }

    /// Consulta LATENCY en los pads de salida de los agregadores y del encoder. El pipeline entero
    /// no sirve: sus `appsink` con `sync=false` responden live=false.
    fn print_latency(&self) {
        for (n, el) in [
            ("compositor", &self.comp),
            ("mezclador", &self.amix),
            ("encoder", &self.venc),
        ] {
            let mut q = gst::query::Latency::new();
            if el.static_pad("src").is_some_and(|p| p.query(&mut q)) {
                let (live, min, max) = q.result();
                self.ctx.log(format!(
                    "LATENCY de {n}: live={live} min={:.1} ms max={}",
                    min.nseconds() as f64 / 1e6,
                    max.map_or("ilimitada".into(), |m| format!(
                        "{:.1} ms",
                        m.nseconds() as f64 / 1e6
                    ))
                ));
            }
        }
    }

    /// Crea el pipeline de la fuente y lo arranca. El `appsrc` de `P` se crea con el primer buffer
    /// (así sus *caps* son las reales de la fuente) y se enlaza en caliente al compositor o mezclador.
    fn add_source(&self, spec: &SrcSpec) -> Source {
        let ctx = self.ctx.clone();
        let called = ctx.now();
        let pipeline = gst::parse::launch(&format!(
            "{} ! appsink name=sink sync=false max-buffers=3 drop=true",
            spec.desc
        ))
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        pipeline.use_clock(Some(&ctx.clock));
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(ctx.base_time());
        ctx.watch_bus(&pipeline, &spec.name);
        let state = Arc::new(SrcState::new(called));
        let appsink = pipeline
            .by_name("sink")
            .unwrap()
            .downcast::<gst_app::AppSink>()
            .unwrap();
        let (eng, st, sp) = (self.clone(), state.clone(), spec.clone());
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    eng.forward(&sp, &st, &sample);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        pipeline.set_state(gst::State::Playing).unwrap();
        ctx.log(format!(
            "alta de «{}»: pipeline de fuente arrancado en {:.1} ms",
            spec.name,
            (ctx.now() - called) as f64 / 1e6
        ));
        Source {
            name: spec.name.clone(),
            pipeline,
            state,
        }
    }

    fn forward(&self, spec: &SrcSpec, st: &SrcState, sample: &gst::Sample) {
        let Some(buf) = sample.buffer() else { return };
        let mut slot = st.appsrc.lock().unwrap();
        if slot.is_none() {
            let caps = sample.caps().unwrap().to_owned();
            *slot = Some(self.link_appsrc(spec, st, &caps, false));
            let now = self.ctx.now();
            st.first.store(now, Ordering::Relaxed);
            self.ctx.log(format!(
                "«{}»: primer buffer enlazado en P tras {:.1} ms ({})",
                spec.name,
                (now - st.called) as f64 / 1e6,
                caps.to_string()
                    .split(',')
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        st.frames.fetch_add(1, Ordering::Relaxed);
        if matches!(spec.kind, Kind::Audio) {
            // F32LE estéreo: 8 bytes por frame de audio.
            st.samples
                .fetch_add(buf.size() as u64 / 8, Ordering::Relaxed);
            let now = self.ctx.now();
            let _ = st
                .first_arr
                .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
            st.last_arr.store(now, Ordering::Relaxed);
        }
        if let Some(pts) = buf.pts() {
            let lat = self.ctx.now().saturating_sub(pts.nseconds());
            let mut s = self.ctx.stats.lock().unwrap();
            if st.frames.load(Ordering::Relaxed).is_multiple_of(30) {
                s.transit.push((spec.name.clone(), self.ctx.now(), lat));
            }
        }
        let _ = slot.as_ref().unwrap().push_buffer(buf.to_owned());
    }

    fn link_appsrc(
        &self,
        spec: &SrcSpec,
        st: &SrcState,
        caps: &gst::Caps,
        va_copy: bool,
    ) -> gst_app::AppSrc {
        let appsrc = gst_app::AppSrc::builder()
            .caps(caps)
            .format(gst::Format::Time)
            .is_live(true)
            .do_timestamp(false)
            .build();
        appsrc.set_property_from_str("leaky-type", "downstream");
        appsrc.set_property("max-buffers", 3u64);
        // Un appsrc en vivo declara por defecto latencia máxima 0 y el compositor y el mezclador
        // no pueden configurar la latencia («Impossible to configure latency»).
        appsrc.set_property("min-latency", 0i64);
        appsrc.set_property("max-latency", 1_000_000_000i64);
        match spec.kind {
            Kind::Video { x, y, w, h, z } if va_copy => {
                // Copia al llegar a una superficie VA propia del motor: CEF recicla sus buffers y los
                // reescribe en menos de un frame (medido en la fase D), así que el compositor no
                // debe leer el buffer de CEF más tarde.
                let va = gst::ElementFactory::make("vapostproc").build().unwrap();
                let cf = gst::ElementFactory::make("capsfilter")
                    .property(
                        "caps",
                        gst::Caps::from_str("video/x-raw(memory:VAMemory),format=BGRA").unwrap(),
                    )
                    .build()
                    .unwrap();
                let head: &gst::Element = appsrc.upcast_ref();
                self.prod.add_many([head, &va, &cf]).unwrap();
                gst::Element::link_many([head, &va, &cf]).unwrap();
                let pad = self.comp.request_pad_simple("sink_%u").unwrap();
                pad.set_property("xpos", x);
                pad.set_property("ypos", y);
                pad.set_property("width", w);
                pad.set_property("height", h);
                pad.set_property("zorder", z);
                cf.static_pad("src").unwrap().link(&pad).unwrap();
                for e in [head, &va, &cf] {
                    e.sync_state_with_parent().unwrap();
                }
                *st.chain.lock().unwrap() = vec![va, cf];
                *st.pad.lock().unwrap() = Some(pad);
            }
            Kind::Video { x, y, w, h, z } => {
                self.prod.add(&appsrc).unwrap();
                let pad = self.comp.request_pad_simple("sink_%u").unwrap();
                pad.set_property("xpos", x);
                pad.set_property("ypos", y);
                pad.set_property("width", w);
                pad.set_property("height", h);
                pad.set_property("zorder", z);
                appsrc.static_pad("src").unwrap().link(&pad).unwrap();
                appsrc.sync_state_with_parent().unwrap();
                *st.pad.lock().unwrap() = Some(pad);
            }
            Kind::Audio => {
                let conv = gst::ElementFactory::make("audioconvert").build().unwrap();
                let res = gst::ElementFactory::make("audioresample").build().unwrap();
                let head: &gst::Element = appsrc.upcast_ref();
                self.prod.add_many([head, &conv, &res]).unwrap();
                gst::Element::link_many([head, &conv, &res]).unwrap();
                let pad = self.amix.request_pad_simple("sink_%u").unwrap();
                res.static_pad("src").unwrap().link(&pad).unwrap();
                for e in [head, &conv, &res] {
                    e.sync_state_with_parent().unwrap();
                }
                *st.chain.lock().unwrap() = vec![conv, res];
                *st.pad.lock().unwrap() = Some(pad);
            }
        }
        appsrc
    }

    /// Quita la fuente: para su pipeline, desenlaza y libera el pad de `P` y destruye el `appsrc`.
    fn remove_source(&self, src: &Source) {
        let t0 = self.ctx.now();
        let _ = src.pipeline.set_state(gst::State::Null);
        let appsrc = src.state.appsrc.lock().unwrap().take();
        let pad = src.state.pad.lock().unwrap().take();
        if let (Some(appsrc), Some(pad)) = (appsrc, pad) {
            let chain = std::mem::take(&mut *src.state.chain.lock().unwrap());
            let last = chain.last().cloned();
            let tail = last.map_or_else(
                || appsrc.static_pad("src").unwrap(),
                |l| l.static_pad("src").unwrap(),
            );
            let _ = tail.unlink(&pad);
            let parent = pad.parent_element().unwrap();
            parent.release_request_pad(&pad);
            let _ = appsrc.set_state(gst::State::Null);
            for e in &chain {
                let _ = e.set_state(gst::State::Null);
                let _ = self.prod.remove(e);
            }
            let _ = self.prod.remove(&appsrc);
        }
        self.ctx.log(format!(
            "baja de «{}» completada en {:.1} ms",
            src.name,
            (self.ctx.now() - t0) as f64 / 1e6
        ));
    }

    fn stop(&self) {
        for o in self.ctx.outputs.lock().unwrap().clone() {
            o.finish(&self.ctx);
        }
        let _ = self.prod.set_state(gst::State::Null);
    }
}

// ───────────────────────── Fuentes de prueba ─────────────────────────

struct Portal {
    node: u32,
    fd: OwnedFd,
}

fn open_portal() -> ashpd::Result<Portal> {
    use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
    let main = gst::glib::MainContext::default();
    main.block_on(async {
        let proxy = Screencast::new().await?;
        let session = proxy.create_session(Default::default()).await?;
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::EMBEDDED)
                    .set_sources(SourceType::MONITOR)
                    .set_multiple(false)
                    .set_restore_token(None)
                    .set_persist_mode(ashpd::desktop::PersistMode::DoNot),
            )
            .await?;
        let resp = proxy
            .start(&session, None, Default::default())
            .await?
            .response()?;
        let node = resp
            .streams()
            .first()
            .expect("sin streams")
            .pipe_wire_node_id();
        let fd = proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await?;
        // La sesión debe seguir viva mientras dure la captura.
        std::mem::forget(session);
        Ok(Portal { node, fd })
    })
}

fn screen_spec(portal: Option<&Portal>, fps: i32, pattern: &str, keepalive: u32) -> SrcSpec {
    let desc = match portal {
        Some(p) => format!(
            "pipewiresrc fd={} path={} keepalive-time={keepalive} ! video/x-raw",
            p.fd.as_raw_fd(),
            p.node
        ),
        None => format!(
            "videotestsrc is-live=true pattern={pattern} ! \
             video/x-raw,format=BGRx,width={W},height={H},framerate={fps}/1"
        ),
    };
    SrcSpec {
        name: "pantalla".into(),
        desc,
        kind: Kind::Video {
            x: 0,
            y: 0,
            w: W,
            h: H,
            z: 1,
        },
    }
}

fn browser_spec(fps: i32) -> SrcSpec {
    SrcSpec {
        name: "navegador".into(),
        desc: format!(
            "videotestsrc is-live=true pattern=ball ! \
             video/x-raw,format=BGRA,width=800,height=450,framerate={fps}/1"
        ),
        kind: Kind::Video {
            x: 1100,
            y: 600,
            w: 800,
            h: 450,
            z: 3,
        },
    }
}

fn cam_spec(name: &str, x: i32, fps: i32) -> SrcSpec {
    SrcSpec {
        name: name.into(),
        desc: format!(
            "videotestsrc is-live=true pattern=smpte ! \
             video/x-raw,format=NV12,width=1280,height=720,framerate={fps}/1"
        ),
        kind: Kind::Video {
            x,
            y: 20,
            w: 480,
            h: 270,
            z: if x < 400 { 2 } else { 4 },
        },
    }
}

fn audio_spec(name: &str, mic: bool, freq: u32) -> SrcSpec {
    let head = if mic {
        "pipewiresrc".to_string()
    } else if freq == 0 {
        "audiotestsrc is-live=true wave=silence".to_string()
    } else {
        format!("audiotestsrc is-live=true wave=sine freq={freq} volume=0.1")
    };
    SrcSpec {
        name: name.into(),
        desc: format!(
            "{head} ! audioconvert ! audioresample ! \
             audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved"
        ),
        kind: Kind::Audio,
    }
}

// ───────────────────────── Análisis ─────────────────────────

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[(((v.len() - 1) as f64) * p).round() as usize]
}

/// Resumen de los paquetes de vídeo y audio con llegada entre `t0` y `t1` (segundos).
fn summary(ctx: &Ctx, label: &str, t0: f64, t1: f64) -> String {
    let (a, b) = ((t0 * 1e9) as u64, (t1 * 1e9) as u64);
    let s = ctx.stats.lock().unwrap();
    let v: Vec<&VPkt> = s.video.iter().filter(|p| p.arr >= a && p.arr < b).collect();
    let mut out = String::new();
    if v.len() < 2 {
        return format!("{label}: {} paquetes de vídeo", v.len());
    }
    let mut arr_gaps: Vec<f64> = v
        .windows(2)
        .map(|w| (w[1].arr - w[0].arr) as f64 / 1e6)
        .collect();
    let pts_gaps = v
        .windows(2)
        .map(|w| (w[1].pts as f64 - w[0].pts as f64) / 1e6)
        .fold(0.0, f64::max);
    let mut lat: Vec<f64> = v
        .iter()
        .map(|p| (p.arr as f64 - p.pts as f64) / 1e6)
        .collect();
    let bytes: usize = v.iter().map(|p| p.size).sum();
    let dur = (v.last().unwrap().arr - v[0].arr) as f64 / 1e9;
    let keys = v.iter().filter(|p| p.key).count();
    let max_gap = arr_gaps.iter().cloned().fold(0.0, f64::max);
    let p99 = pct(&mut arr_gaps, 0.99);
    let _ = write!(
        out,
        "{label} [{t0:.0}-{t1:.0}s]: vídeo n={} fps={:.2} kbps={:.0} keyframes={keys} \
         hueco_llegada máx={max_gap:.1}ms p99={p99:.1}ms hueco_pts máx={pts_gaps:.1}ms \
         latencia(llegada-pts) p50={:.1} p95={:.1} máx={:.1}ms",
        v.len(),
        (v.len() - 1) as f64 / dur,
        bytes as f64 * 8.0 / dur / 1000.0,
        pct(&mut lat, 0.5),
        pct(&mut lat, 0.95),
        lat.iter().cloned().fold(f64::MIN, f64::max)
    );
    let au: Vec<&(u64, u64)> = s.audio.iter().filter(|p| p.0 >= a && p.0 < b).collect();
    if au.len() > 1 {
        let ag = au
            .windows(2)
            .map(|w| (w[1].0 - w[0].0) as f64 / 1e6)
            .fold(0.0, f64::max);
        let apg = au
            .windows(2)
            .map(|w| (w[1].1 as f64 - w[0].1 as f64) / 1e6)
            .fold(0.0, f64::max);
        let _ = write!(
            out,
            " | audio n={} hueco_llegada máx={ag:.1}ms hueco_pts máx={apg:.1}ms",
            au.len()
        );
    }
    out
}

fn transit_summary(ctx: &Ctx) {
    let s = ctx.stats.lock().unwrap();
    let mut names: Vec<&String> = s.transit.iter().map(|t| &t.0).collect();
    names.sort();
    names.dedup();
    for n in names {
        let mut v: Vec<f64> = s
            .transit
            .iter()
            .filter(|t| &t.0 == n)
            .map(|t| t.2 as f64 / 1e6)
            .collect();
        println!(
            "tránsito captura→entrada en P, «{n}»: muestras={} p50={:.2} p95={:.2} máx={:.2} ms",
            v.len(),
            pct(&mut v, 0.5),
            pct(&mut v, 0.95),
            v.iter().cloned().fold(0.0, f64::max)
        );
    }
}

fn cpu_ticks() -> u64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rest = s.rsplit_once(')').map_or("", |x| x.1);
    let f: Vec<&str> = rest.split_whitespace().collect();
    // Tras «)» los campos empiezan en el 3.º (estado); utime y stime son el 14.º y 15.º.
    f.get(11).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0)
        + f.get(12).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0)
}

fn rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmRSS")).and_then(|l| {
                l.split_whitespace()
                    .nth(1)
                    .and_then(|x| x.parse::<f64>().ok())
            })
        })
        .unwrap_or(0.0)
        / 1024.0
}

fn fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd").map_or(0, |d| d.count())
}

fn gpu_busy() -> u32 {
    std::fs::read_to_string("/sys/class/drm/card0/device/gpu_busy_percent")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Muestrea cada `every` s a un CSV: CPU (% de un núcleo), RSS, descriptores, GPU, fps y kbps.
fn spawn_sampler(
    ctx: Arc<Ctx>,
    path: PathBuf,
    every: u64,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let hz = 100.0; // CLK_TCK en Linux x86_64
        let mut csv =
            String::from("t_s,cpu_pct,rss_mib,fds,gpu_pct,v_fps,v_kbps,a_pkts_s,keyframes\n");
        let (mut c0, mut v0, mut b0, mut a0, mut k0) = (cpu_ticks(), 0, 0, 0, 0);
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(every));
            let (c1, v1, b1, a1, k1) = (
                cpu_ticks(),
                ctx.v_pkts.load(Ordering::Relaxed),
                ctx.v_bytes.load(Ordering::Relaxed),
                ctx.a_pkts.load(Ordering::Relaxed),
                ctx.keys.load(Ordering::Relaxed),
            );
            let e = every as f64;
            let _ = writeln!(
                csv,
                "{:.0},{:.1},{:.0},{},{},{:.2},{:.0},{:.1},{}",
                ctx.now() as f64 / 1e9,
                (c1 - c0) as f64 / hz / e * 100.0,
                rss_mib(),
                fd_count(),
                gpu_busy(),
                (v1 - v0) as f64 / e,
                (b1 - b0) as f64 * 8.0 / e / 1000.0,
                (a1 - a0) as f64 / e,
                k1 - k0
            );
            (c0, v0, b0, a0, k0) = (c1, v1, b1, a1, k1);
            let _ = std::fs::write(&path, &csv);
        }
    })
}

// ───────────────────────── Escenarios ─────────────────────────

struct Opts {
    scenario: String,
    seconds: u64,
    fps: i32,
    bitrate: u32,
    encoder: String,
    /// `keepalive-time` de pipewiresrc en ms (0 = desactivado).
    keepalive: u32,
    screen: bool,
    mic: bool,
    out: PathBuf,
    /// Fase D: página de prueba del browser-host (`tear`, `alpha`) y modo software (plan B memfd).
    page: String,
    software: bool,
    /// Fase D: retraso (ms) antes de entregar cada frame al pipeline, para ver si CEF reutiliza
    /// el buffer mientras el consumidor aún lo tiene.
    hold_ms: u64,
    /// Fase D: copiar el frame de CEF a una superficie VA propia (`vapostproc`) antes del compositor.
    via_va: bool,
    /// Fase C: segundo perfil de codificación (720p, 3000 kbps) con su propio encoder.
    second_profile: bool,
    /// Fase C: puertos RTMP de los destinos A, B y C en 127.0.0.1.
    ports: [u16; 3],
    /// Fase C: fuente sintética de marcadores A/V (destello de vídeo y clic de audio a la vez).
    markers: bool,
    /// Fase C: ventanas «a-b,c-d» (segundos) para resumir la salida de `P`.
    windows: String,
    /// Fase C: espera máxima entre reintentos de un destino.
    max_backoff: f64,
}

fn parse_args() -> Opts {
    let mut a = std::env::args().skip(1);
    let mut o = Opts {
        scenario: a.next().unwrap_or_else(|| "base".into()),
        seconds: 30,
        fps: 30,
        bitrate: 6000,
        encoder: "va".into(),
        keepalive: 0,
        screen: false,
        mic: false,
        out: PathBuf::from("spike-out"),
        page: "alpha".into(),
        software: false,
        hold_ms: 0,
        via_va: false,
        second_profile: false,
        ports: [19351, 19352, 19353],
        markers: false,
        windows: String::new(),
        max_backoff: 30.0,
    };
    while let Some(k) = a.next() {
        match k.as_str() {
            "--seconds" => o.seconds = a.next().unwrap().parse().unwrap(),
            "--fps" => o.fps = a.next().unwrap().parse().unwrap(),
            "--bitrate" => o.bitrate = a.next().unwrap().parse().unwrap(),
            "--encoder" => o.encoder = a.next().unwrap(),
            "--keepalive" => o.keepalive = a.next().unwrap().parse().unwrap(),
            "--out" => o.out = PathBuf::from(a.next().unwrap()),
            "--screen" => o.screen = true,
            "--mic" => o.mic = true,
            "--software" => o.software = true,
            "--via-va" => o.via_va = true,
            "--second-profile" => o.second_profile = true,
            "--markers" => o.markers = true,
            "--windows" => o.windows = a.next().unwrap(),
            "--max-backoff" => o.max_backoff = a.next().unwrap().parse().unwrap(),
            "--ports" => {
                let v: Vec<u16> = a
                    .next()
                    .unwrap()
                    .split(',')
                    .map(|p| p.parse().unwrap())
                    .collect();
                o.ports = [v[0], v[1], v[2]];
            }
            "--page" => o.page = a.next().unwrap(),
            "--hold-ms" => o.hold_ms = a.next().unwrap().parse().unwrap(),
            other => panic!("opción desconocida: {other}"),
        }
    }
    o
}

fn sleep_until(ctx: &Ctx, t: f64) {
    while (ctx.now() as f64 / 1e9) < t {
        thread::sleep(Duration::from_millis(20));
    }
}

fn main() {
    gst::init().expect("gst::init");
    let o = parse_args();
    std::fs::create_dir_all(&o.out).unwrap();
    println!(
        "GStreamer {}; escenario «{}», encoder {}",
        gst::version_string(),
        o.scenario,
        o.encoder
    );

    if o.scenario == "cef-test" {
        run_cef_test(&o);
        return;
    }
    let portal = o.screen.then(|| open_portal().expect("portal de pantalla"));
    let eng = Engine::new(o.fps, o.bitrate, &o.encoder, o.second_profile);
    let ctx = eng.ctx.clone();
    println!(
        "EPOCH_BASE_S={:.3}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
            - ctx.now() as f64 / 1e9
    );
    let stop = Arc::new(AtomicBool::new(false));
    let sampler = spawn_sampler(
        ctx.clone(),
        o.out.join(format!("{}.csv", o.scenario)),
        5,
        stop.clone(),
    );

    // Escena base: pantalla, navegador con alfa, cámara y audio. En `bitrate` la pantalla es ruido
    // para que el CBR llegue de verdad a su objetivo.
    let pattern = if o.scenario == "bitrate" {
        "snow"
    } else {
        "smpte"
    };
    let base_scene = o.scenario != "cef";
    let screen = eng.add_source(&screen_spec(portal.as_ref(), o.fps, pattern, o.keepalive));
    let browser = eng.add_source(&browser_spec(o.fps));
    let cam = eng.add_source(&cam_spec("camara", 20, o.fps));
    let mic = eng.add_source(&audio_spec(
        "microfono",
        o.mic,
        if o.markers { 0 } else { 440 },
    ));
    if !base_scene {
        // La escena de la fase D solo lleva el fondo negro de `P`: así el alfa se mide sobre negro.
        for s in [&screen, &browser, &cam] {
            eng.remove_source(s);
        }
    }
    thread::sleep(Duration::from_secs(3));
    eng.print_latency();
    let flv = o.out.join(format!("{}.flv", o.scenario));
    let output = (o.scenario != "dest").then(|| {
        Output::start(
            &ctx,
            "archivo",
            &format!("filesink location={}", flv.display()),
        )
    });

    let mut dest_stats: Vec<DestStats> = Vec::new();
    match o.scenario.as_str() {
        "base" => sleep_until(&ctx, o.seconds as f64),
        "hot" => scenario_hot(&eng, &ctx),
        "cycles" => scenario_cycles(&eng, &ctx),
        "drop" => scenario_drop(&eng, &ctx, &cam, &mic),
        "bitrate" => scenario_bitrate(&eng, &ctx),
        "cef" => scenario_cef(&eng, &ctx, &o),
        "dest" => dest_stats = scenario_dest(&eng, &ctx, &o),
        other => panic!("escenario desconocido: {other}"),
    }

    let end = ctx.now() as f64 / 1e9;
    println!("── resumen ──");
    println!("{}", summary(&ctx, "total (tras 5 s)", 5.0, end));
    transit_summary(&ctx);
    {
        let src = &mic;
        let (s0, s1) = (
            src.state.first_arr.load(Ordering::Relaxed),
            src.state.last_arr.load(Ordering::Relaxed),
        );
        if s1 > s0 {
            // El intervalo primero→último buffer no incluye la duración del último: se resta.
            let (samples, bufs) = (
                src.state.samples.load(Ordering::Relaxed),
                src.state.frames.load(Ordering::Relaxed).max(1),
            );
            let audio_s = (samples - samples / bufs) as f64 / 48000.0;
            let wall_s = (s1 - s0) as f64 / 1e9;
            println!(
                "deriva de «{}»: {:.1} ms de audio de más en {:.1} s ({:+.1} ppm)",
                src.name,
                (audio_s - wall_s) * 1e3,
                wall_s,
                (audio_s - wall_s) / wall_s * 1e6
            );
        }
    }
    println!("frames entregados por fuente:");
    for s in [&screen, &browser, &cam, &mic] {
        println!("  {}: {}", s.name, s.state.frames.load(Ordering::Relaxed));
    }
    if let Some(out) = &output {
        out.finish(&ctx);
    }
    report_dests(&ctx, &o, &dest_stats);
    for s in [&screen, &browser, &cam, &mic] {
        let _ = s.pipeline.set_state(gst::State::Null);
    }
    eng.stop();
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    println!("salida: {}", flv.display());
}

fn scenario_hot(eng: &Engine, ctx: &Ctx) {
    sleep_until(ctx, 15.0);
    for round in 0..2 {
        let t = ctx.now() as f64 / 1e9;
        ctx.log("— añadir fuente de vídeo en caliente");
        let extra = eng.add_source(&cam_spec("camara2", 520, eng_fps(eng)));
        sleep_until(ctx, t + 8.0);
        let t2 = ctx.now() as f64 / 1e9;
        ctx.log("— quitar fuente de vídeo en caliente");
        eng.remove_source(&extra);
        sleep_until(ctx, t2 + 8.0);
        println!(
            "{}",
            summary(ctx, &format!("ronda {round} vídeo"), t, t2 + 8.0)
        );
    }
    let t = ctx.now() as f64 / 1e9;
    ctx.log("— añadir fuente de audio en caliente");
    let extra = eng.add_source(&audio_spec("audio2", false, 880));
    sleep_until(ctx, t + 8.0);
    ctx.log("— quitar fuente de audio en caliente");
    eng.remove_source(&extra);
    sleep_until(ctx, t + 16.0);
    println!("{}", summary(ctx, "ronda audio", t, t + 16.0));
    println!("{}", summary(ctx, "referencia previa", 5.0, 15.0));
}

fn eng_fps(eng: &Engine) -> i32 {
    let caps = eng.ctx.vcaps.lock().unwrap().clone();
    caps.and_then(|c| {
        c.structure(0)
            .and_then(|s| s.get::<gst::Fraction>("framerate").ok())
    })
    .map_or(30, |f| f.numer() / f.denom().max(1))
}

fn scenario_cycles(eng: &Engine, ctx: &Ctx) {
    sleep_until(ctx, 10.0);
    let (rss0, fd0) = (rss_mib(), fd_count());
    ctx.log(format!(
        "antes de los ciclos: RSS {rss0:.0} MiB, {fd0} descriptores"
    ));
    let t = ctx.now() as f64 / 1e9;
    let fps = eng_fps(eng);
    for i in 0..100 {
        let s = eng.add_source(&cam_spec("ciclo", 520, fps));
        thread::sleep(Duration::from_millis(600));
        eng.remove_source(&s);
        thread::sleep(Duration::from_millis(100));
        if i % 25 == 24 {
            ctx.log(format!(
                "ciclo {}: RSS {:.0} MiB, {} descriptores",
                i + 1,
                rss_mib(),
                fd_count()
            ));
        }
    }
    let t1 = ctx.now() as f64 / 1e9;
    sleep_until(ctx, t1 + 5.0);
    println!("{}", summary(ctx, "durante los ciclos", t, t1));
    println!(
        "ciclos: RSS {rss0:.0} → {:.0} MiB, descriptores {fd0} → {}",
        rss_mib(),
        fd_count()
    );
}

fn scenario_drop(eng: &Engine, ctx: &Ctx, cam: &Source, mic: &Source) {
    let _ = eng;
    sleep_until(ctx, 10.0);
    ctx.log("— cámara y micrófono dejan de entregar (pipeline en PAUSED, pad abierto)");
    let _ = cam.pipeline.set_state(gst::State::Paused);
    let _ = mic.pipeline.set_state(gst::State::Paused);
    sleep_until(ctx, 20.0);
    println!("{}", summary(ctx, "fuentes calladas", 10.0, 20.0));
    ctx.log("— reanudan");
    let _ = cam.pipeline.set_state(gst::State::Playing);
    let _ = mic.pipeline.set_state(gst::State::Playing);
    sleep_until(ctx, 30.0);
    println!("{}", summary(ctx, "tras reanudar", 20.0, 30.0));
    ctx.log("— los pipelines de fuente mueren (NULL) sin liberar el pad");
    let _ = cam.pipeline.set_state(gst::State::Null);
    let _ = mic.pipeline.set_state(gst::State::Null);
    sleep_until(ctx, 40.0);
    println!("{}", summary(ctx, "fuentes muertas", 30.0, 40.0));
    println!("{}", summary(ctx, "referencia", 5.0, 10.0));
}

fn scenario_bitrate(eng: &Engine, ctx: &Ctx) {
    let steps = [6000u32, 3000, 9000, 6000];
    let mut t = 5.0;
    sleep_until(ctx, t);
    for (i, kbps) in steps.iter().enumerate() {
        if i > 0 {
            ctx.log(format!("— bitrate de vah264enc → {kbps} kbps"));
            eng.venc.set_property("bitrate", *kbps);
        }
        sleep_until(ctx, t + 15.0);
        let a = ctx.now() as f64 / 1e9;
        for s in 0..3 {
            println!(
                "{}",
                summary(
                    ctx,
                    &format!("objetivo {kbps}"),
                    t + 1.0 + s as f64 * 4.0,
                    t + 5.0 + s as f64 * 4.0
                )
            );
        }
        let _ = a;
        t += 15.0;
    }
}

// ───────────────────────── Fase D: frames de CEF ─────────────────────────

fn page_path(name: &str) -> Option<PathBuf> {
    let root = std::env::current_dir()
        .unwrap()
        .join("crates/browser-host/spike");
    match name {
        "tear" => Some(root.join("tear-page.html")),
        "alpha" => None, // la página por defecto del browser-host (caja semitransparente y WebM con alfa)
        other => panic!("página desconocida: {other}"),
    }
}

fn browser_args(o: &Opts) -> Vec<String> {
    let mut v = vec!["--seconds".to_string(), o.seconds.to_string()];
    if o.software {
        v.push("--software".into());
    }
    v
}

#[derive(Default)]
struct TestStats {
    readback_ms: Vec<f64>,
    uniform: u64,
    torn: u64,
    /// Píxel central de cada frame leído, por número de secuencia.
    center: std::collections::HashMap<u64, [u8; 4]>,
    partial_px: Vec<[u8; 4]>,
    partial_ok: u64,
    partial_bad: u64,
}

/// Pipeline mínimo (`appsrc` → vapostproc o videoconvert → BGRA en memoria de sistema → `appsink`)
/// que lee en CPU cada frame y anota su contenido. El pts de cada buffer es su número de secuencia.
fn test_pipeline(
    software: bool,
    tear: bool,
    sent: Arc<Mutex<std::collections::HashMap<u64, u64>>>,
) -> (gst::Pipeline, gst_app::AppSrc, Arc<Mutex<TestStats>>) {
    use gstreamer_video::VideoFrameExt;
    let conv = if software {
        "videoconvert"
    } else {
        "vapostproc"
    };
    let pipeline = gst::parse::launch(&format!(
        "appsrc name=src format=time is-live=true do-timestamp=false ! {conv} ! \
         video/x-raw,format=BGRA ! appsink name=sink sync=false"
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let stats = Arc::new(Mutex::new(TestStats::default()));
    let st = stats.clone();
    let sink = pipeline
        .by_name("sink")
        .unwrap()
        .downcast::<gst_app::AppSink>()
        .unwrap();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let t = dmabuf::mono_ns();
                let buf = sample.buffer().unwrap();
                let seq = buf.pts().map_or(0, |p| p.nseconds());
                let info = gstreamer_video::VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
                let Ok(frame) =
                    gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buf, &info)
                else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let (w, h) = (info.width() as usize, info.height() as usize);
                let stride = frame.plane_stride()[0] as usize;
                let data = frame.plane_data(0).unwrap();
                let px = |x: usize, y: usize| -> [u8; 4] {
                    let i = y * stride + x * 4;
                    [data[i], data[i + 1], data[i + 2], data[i + 3]]
                };
                let sent_at = sent.lock().unwrap().get(&seq).copied().unwrap_or(t);
                let mut g = st.lock().unwrap();
                g.readback_ms.push(t.saturating_sub(sent_at) as f64 / 1e6);
                g.center.insert(seq, px(w / 2, h / 2));
                if tear {
                    let (a, b, c) = (px(8, 8), px(w / 2, h / 2), px(w - 8, h - 8));
                    if a == b && b == c {
                        g.uniform += 1;
                    } else {
                        g.torn += 1;
                    }
                } else if g.partial_px.len() < 6 {
                    // Píxeles de alfa parcial: con alfa premultiplicado ningún canal supera al alfa.
                    for y in (0..h).step_by(3) {
                        for x in (0..w).step_by(3) {
                            let p = px(x, y);
                            if p[3] > 0 && p[3] < 255 {
                                if p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3] {
                                    g.partial_ok += 1;
                                } else {
                                    g.partial_bad += 1;
                                }
                                if g.partial_px.len() < 6 && !g.partial_px.contains(&p) {
                                    g.partial_px.push(p);
                                }
                            }
                        }
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    pipeline.set_state(gst::State::Playing).unwrap();
    let appsrc = pipeline
        .by_name("src")
        .unwrap()
        .downcast::<gst_app::AppSrc>()
        .unwrap();
    (pipeline, appsrc, stats)
}

fn print_pcts(label: &str, v: &mut [f64], unit: &str, prec: usize) {
    println!(
        "{label}: p50={:.prec$} p95={:.prec$} máx={:.prec$} {unit}",
        dmabuf::pct(v, 0.5),
        dmabuf::pct(v, 0.95),
        v.iter().cloned().fold(f64::MIN, f64::max)
    );
}

/// Importa los frames del browser-host y comprueba su contenido en CPU. Con `--hold-ms` los entrega
/// una segunda vez, retrasados, al mismo buffer: si CEF lo reutiliza, el contenido cambia.
fn run_cef_test(o: &Opts) {
    std::fs::create_dir_all(&o.out).unwrap();
    let browser = dmabuf::spawn_browser(
        &browser_args(o)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        page_path(&o.page).as_deref(),
        &o.out.join("cef-test-browser.log"),
    );
    let tear = o.page == "tear";
    let sent: Arc<Mutex<std::collections::HashMap<u64, u64>>> = Arc::default();
    let (pipe_a, src_a, stats_a) = test_pipeline(o.software, tear, sent.clone());
    let late = (o.hold_ms > 0).then(|| test_pipeline(o.software, tear, sent.clone()));
    let bus = pipe_a.bus().unwrap();
    let hold = o.hold_ms * 1_000_000;
    let (tx, rx) = std::sync::mpsc::channel::<(u64, gst::Buffer, gst::Caps)>();
    let pusher = late.as_ref().map(|(_, src_b, _)| {
        let src_b = src_b.clone();
        thread::spawn(move || {
            let mut caps_set = false;
            while let Ok((due, buf, caps)) = rx.recv() {
                let now = dmabuf::mono_ns();
                if due > now {
                    thread::sleep(Duration::from_nanos(due - now));
                }
                if !caps_set {
                    src_b.set_caps(Some(&caps));
                    caps_set = true;
                }
                let _ = src_b.push_buffer(buf);
            }
        })
    });
    let t_start = dmabuf::mono_ns();
    let (mut seqs, mut inodes, mut ipc_ms, mut wrap_us) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut caps_set = false;
    while let Some(frame) = dmabuf::recv_frame(&browser.sock) {
        let (seq, sent_ns, recv) = (frame.hdr.seq, frame.hdr.mono_ns, frame.recv_ns);
        inodes.push(rustix::fs::fstat(&frame.fd).map_or(0, |st| st.st_ino));
        let t0 = dmabuf::mono_ns();
        let (mut buf, caps) = dmabuf::into_buffer(frame);
        buf.get_mut()
            .unwrap()
            .set_pts(gst::ClockTime::from_nseconds(seq));
        wrap_us.push(dmabuf::mono_ns().saturating_sub(t0) as f64 / 1e3);
        sent.lock().unwrap().insert(seq, sent_ns);
        seqs.push(seq);
        ipc_ms.push(recv.saturating_sub(sent_ns) as f64 / 1e6);
        if !caps_set {
            println!("caps de entrada: {caps}");
            src_a.set_caps(Some(&caps));
            caps_set = true;
        }
        if late.is_some() {
            let _ = tx.send((recv + hold, buf.clone(), caps));
        }
        let _ = src_a.push_buffer(buf);
        while let Some(m) = bus.pop_filtered(&[gst::MessageType::Error]) {
            if let gst::MessageView::Error(e) = m.view() {
                println!("ERROR: {} [{:?}]", e.error(), e.debug());
            }
        }
    }
    drop(tx);
    if let Some(p) = pusher {
        let _ = p.join();
    }
    thread::sleep(Duration::from_millis(500));
    let total = dmabuf::mono_ns().saturating_sub(t_start) as f64 / 1e9;
    println!(
        "── cef-test ({} / {}, retención {} ms) ──",
        o.page,
        if o.software {
            "memfd (plan B)"
        } else {
            "DMA-BUF"
        },
        o.hold_ms
    );
    let gaps = seqs.windows(2).filter(|w| w[1] != w[0] + 1).count();
    let mut g = stats_a.lock().unwrap();
    println!(
        "frames recibidos={} en {total:.1} s ({:.1} fps), leídos en CPU={}, huecos de secuencia={gaps}",
        seqs.len(),
        seqs.len() as f64 / total,
        g.readback_ms.len()
    );
    {
        let mut distinct = inodes.clone();
        distinct.sort_unstable();
        distinct.dedup();
        let mut last = std::collections::HashMap::new();
        let mut min_reuse = usize::MAX;
        for (i, ino) in inodes.iter().enumerate() {
            if let Some(prev) = last.insert(*ino, i) {
                min_reuse = min_reuse.min(i - prev);
            }
        }
        println!(
            "buffers distintos de CEF (inodos)={} de {} frames; distancia mínima de reutilización={} frames",
            distinct.len(),
            inodes.len(),
            if min_reuse == usize::MAX {
                "ninguna".to_string()
            } else {
                min_reuse.to_string()
            }
        );
    }
    print_pcts("emisor→receptor", &mut ipc_ms, "ms", 3);
    print_pcts(
        "envolver el descriptor en un GstBuffer (sin copia)",
        &mut wrap_us,
        "µs",
        0,
    );
    print_pcts(
        "emisor→píxeles en CPU (importación + descarga)",
        &mut g.readback_ms,
        "ms",
        2,
    );
    if tear {
        let mut hist: std::collections::BTreeMap<[u8; 4], u64> = Default::default();
        for c in g.center.values() {
            *hist.entry(*c).or_default() += 1;
        }
        let alternations = {
            let mut keys: Vec<&u64> = g.center.keys().collect();
            keys.sort();
            keys.windows(2)
                .filter(|w| g.center[w[0]] != g.center[w[1]])
                .count()
        };
        println!(
            "colores del píxel central (BGRA → nº de frames): {hist:?}; cambios de color entre frames consecutivos: {alternations}"
        );
        println!(
            "desgarro: {} frames uniformes, {} con colores mezclados",
            g.uniform, g.torn
        );
    } else {
        println!(
            "alfa parcial (BGRA): muestras con ningún canal > alfa={}, con algún canal > alfa={}; ejemplos {:?}",
            g.partial_ok, g.partial_bad, g.partial_px
        );
    }
    if let Some((_, _, stats_b)) = &late {
        let b = stats_b.lock().unwrap();
        let (mut same, mut diff) = (0u64, 0u64);
        for (seq, c) in &g.center {
            if let Some(d) = b.center.get(seq) {
                if c == d {
                    same += 1;
                } else {
                    diff += 1;
                }
            }
        }
        println!(
            "lectura tardía ({} ms) frente a lectura inmediata del MISMO buffer: {same} iguales, {diff} distintos (el buffer cambió de contenido); desgarro en la tardía: {} mezclados",
            o.hold_ms, b.torn
        );
    }
    drop(g);
    let _ = pipe_a.set_state(gst::State::Null);
    if let Some((p, _, _)) = &late {
        let _ = p.set_state(gst::State::Null);
    }
    let mut child = browser.child;
    let _ = child.wait();
}

/// Importa los frames del browser-host directamente en el compositor de `P` (sin fuentes base).
fn scenario_cef(eng: &Engine, ctx: &Arc<Ctx>, o: &Opts) {
    let browser = dmabuf::spawn_browser(
        &browser_args(o)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        page_path(&o.page).as_deref(),
        &o.out.join("cef-browser.log"),
    );
    let spec = SrcSpec {
        name: "cef".into(),
        desc: String::new(),
        kind: Kind::Video {
            x: 560,
            y: 315,
            w: 800,
            h: 450,
            z: 5,
        },
    };
    let st = SrcState::new(ctx.now());
    let mut appsrc: Option<gst_app::AppSrc> = None;
    let (mut ipc, mut push) = (Vec::new(), Vec::new());
    while let Some(frame) = dmabuf::recv_frame(&browser.sock) {
        let (sent, recv) = (frame.hdr.mono_ns, frame.recv_ns);
        let t0 = dmabuf::mono_ns();
        let (mut buf, caps) = dmabuf::into_buffer(frame);
        let pts = sent.saturating_sub(ctx.base.load(Ordering::Relaxed));
        buf.get_mut()
            .unwrap()
            .set_pts(gst::ClockTime::from_nseconds(pts));
        if appsrc.is_none() {
            ctx.log(format!("primer frame de CEF; caps: {caps}"));
            appsrc = Some(eng.link_appsrc(&spec, &st, &caps, o.via_va));
            ctx.log("fuente de CEF enlazada al compositor");
        }
        let _ = appsrc.as_ref().unwrap().push_buffer(buf);
        st.frames.fetch_add(1, Ordering::Relaxed);
        ipc.push(recv.saturating_sub(sent) as f64 / 1e6);
        push.push(dmabuf::mono_ns().saturating_sub(t0) as f64 / 1e3);
    }
    ctx.log("el browser-host terminó");
    println!(
        "frames de CEF entregados a P: {}; emisor→receptor p50={:.3} p95={:.3} ms; importar y empujar p50={:.0} p95={:.0} µs",
        st.frames.load(Ordering::Relaxed),
        dmabuf::pct(&mut ipc, 0.5),
        dmabuf::pct(&mut ipc, 0.95),
        dmabuf::pct(&mut push, 0.5),
        dmabuf::pct(&mut push, 0.95)
    );
    let mut child = browser.child;
    let _ = child.wait();
}

// ───────────────────────── Fase C: destinos y marcadores ─────────────────────────

/// Fuente sintética de marcadores: cada segundo, un frame blanco (el resto negros) y un pitido de
/// 1 kHz de 20 ms que empiezan en el mismo instante de la línea de tiempo de `P`. Sirve para medir
/// el desfase A/V que ve un reproductor en el archivo o la grabación de un destino.
fn spawn_markers(eng: &Engine, ctx: &Arc<Ctx>, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    let (eng, ctx) = (eng.clone(), ctx.clone());
    thread::spawn(move || {
        let vspec = SrcSpec {
            name: "marcador-v".into(),
            desc: String::new(),
            kind: Kind::Video {
                x: 20,
                y: 20,
                w: 480,
                h: 270,
                z: 6,
            },
        };
        let aspec = SrcSpec {
            name: "marcador-a".into(),
            desc: String::new(),
            kind: Kind::Audio,
        };
        let vcaps =
            gst::Caps::from_str("video/x-raw,format=BGRx,width=480,height=270,framerate=30/1")
                .unwrap();
        let acaps = gst::Caps::from_str(
            "audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved",
        )
        .unwrap();
        let vst = SrcState::new(ctx.now());
        let ast = SrcState::new(ctx.now());
        let vsrc = eng.link_appsrc(&vspec, &vst, &vcaps, false);
        let asrc = eng.link_appsrc(&aspec, &ast, &acaps, false);
        let black = vec![0u8; 480 * 270 * 4];
        let white = vec![255u8; 480 * 270 * 4];
        let silence = vec![0u8; 1600 * 8];
        let mut burst = silence.clone();
        for n in 0..960usize {
            let v = (0.5 * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / 48000.0).sin())
                .to_le_bytes();
            burst[n * 8..n * 8 + 4].copy_from_slice(&v);
            burst[n * 8 + 4..n * 8 + 8].copy_from_slice(&v);
        }
        let t0 = ctx.now() + 500_000_000;
        let at = |k: u64| t0 + k * 1_000_000_000 / 30;
        let mut k = 0u64;
        while !stop.load(Ordering::Relaxed) {
            let due = at(k);
            while ctx.now() < due {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let flash = k.is_multiple_of(30);
            let dur = gst::ClockTime::from_nseconds(at(k + 1) - due);
            let pts = gst::ClockTime::from_nseconds(due);
            let mut vb = gst::Buffer::from_slice(if flash { white.clone() } else { black.clone() });
            {
                let b = vb.get_mut().unwrap();
                b.set_pts(pts);
                b.set_duration(dur);
            }
            let mut ab = gst::Buffer::from_slice(if flash {
                burst.clone()
            } else {
                silence.clone()
            });
            {
                let b = ab.get_mut().unwrap();
                b.set_pts(pts);
                b.set_duration(dur);
            }
            let _ = vsrc.push_buffer(vb);
            let _ = asrc.push_buffer(ab);
            k += 1;
        }
    })
}

/// Tres destinos (A y B comparten la codificación principal; C usa la de 720p si hay segundo perfil).
fn scenario_dest(eng: &Engine, ctx: &Arc<Ctx>, o: &Opts) -> Vec<DestStats> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut dests = vec![("A", o.ports[0], 0usize), ("B", o.ports[1], 0)];
    if o.second_profile {
        dests.push(("C", o.ports[2], 1));
    }
    let handles: Vec<_> = dests
        .into_iter()
        .map(|(n, port, prof)| {
            let (c, st, bo) = (ctx.clone(), stop.clone(), o.max_backoff);
            let n = n.to_string();
            thread::spawn(move || run_dest(c, n, port, prof, bo, st))
        })
        .collect();
    let markers = o.markers.then(|| spawn_markers(eng, ctx, stop.clone()));
    sleep_until(ctx, o.seconds as f64);
    stop.store(true, Ordering::Relaxed);
    let stats = handles.into_iter().map(|h| h.join().unwrap()).collect();
    if let Some(m) = markers {
        let _ = m.join();
    }
    stats
}

fn parse_windows(w: &str) -> Vec<(f64, f64)> {
    w.split(',')
        .filter(|x| !x.is_empty())
        .filter_map(|x| {
            let (a, b) = x.split_once('-')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        })
        .collect()
}

fn report_dests(ctx: &Ctx, o: &Opts, dests: &[DestStats]) {
    if dests.is_empty() {
        return;
    }
    let wins = parse_windows(&o.windows);
    println!("── destinos ──");
    for d in dests {
        let mut csv = String::from("t_ns,bytes\n");
        let mut sink = d.sink.clone();
        sink.sort_unstable();
        for (t, b) in &sink {
            let _ = writeln!(csv, "{t},{b}");
        }
        let _ = std::fs::write(o.out.join(format!("dest-{}.csv", d.name)), csv);
        println!(
            "destino {}: intentos={} fallos={} buffers al sink={} vídeo descartado por cola llena={}",
            d.name,
            d.attempts,
            d.failures.len(),
            sink.len(),
            d.dropped
        );
        for f in &d.failures {
            println!("  fallo: {f}");
        }
        for (f, l) in &d.recoveries {
            println!(
                "  recuperación: caída en {:.2} s, de nuevo con buffers en {:.2} s (tardó {:.2} s)",
                *f as f64 / 1e9,
                *l as f64 / 1e9,
                (*l - *f) as f64 / 1e9
            );
        }
        for &(a, b) in &wins {
            let (lo, hi) = ((a * 1e9) as u64, (b * 1e9) as u64);
            let w: Vec<&(u64, u32)> = sink.iter().filter(|x| x.0 >= lo && x.0 < hi).collect();
            if w.len() < 2 {
                println!("  ventana {a:.0}-{b:.0} s: {} buffers", w.len());
                continue;
            }
            let gap = w
                .windows(2)
                .map(|p| (p[1].0 - p[0].0) as f64 / 1e6)
                .fold(0.0, f64::max);
            let bytes: u64 = w.iter().map(|x| u64::from(x.1)).sum();
            println!(
                "  ventana {a:.0}-{b:.0} s: {} buffers, hueco máx. {gap:.0} ms, {:.0} kbps",
                w.len(),
                bytes as f64 * 8.0 / (b - a) / 1000.0
            );
        }
    }
    for &(a, b) in &wins {
        println!("{}", summary(ctx, "P (perfil principal)", a, b));
    }
}
