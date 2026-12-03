//! Fuentes (sección 5). Cada fuente entrega sus buffers a uno o dos [`Link`] (vídeo y audio), que
//! los reenvían a un `appsrc` de `P` enlazado a un pad del compositor o del mezclador. Añadir o
//! quitar una fuente crea o destruye ese `appsrc` y su pad; el grafo central no se reconstruye.
//!
//! Las fuentes de GStreamer (prueba, pantalla, captura de audio) tienen un pipeline pequeño que
//! entrega por `appsink`. Las fuentes web reciben los frames y el audio del browser-host por el
//! enlace de medios ([`crate::browser`]).

use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::{Id, Rev, SourceKind, SourceSpec};

use crate::apps::NODE_PREFIX;
use crate::browser::WebFeed;
use crate::ctx::{Ctx, Event, bus_error, log};
use crate::probe::PREMULTIPLIED_ALPHA;
use crate::production::{AUDIO_CAPS, Production, SourceOwners};
use crate::scene::Layout;

pub(crate) struct Source {
    pub id: Id,
    pub rev: Rev,
    pub started: Instant,
    feed: Feed,
    links: Vec<Arc<Link>>,
    /// `node.name` de la captura de una fuente de aplicación, registrada en el hilo de PipeWire.
    pub app_node: Option<String>,
}

enum Feed {
    Pipeline {
        pipeline: gst::Pipeline,
        /// Remoto de PipeWire de una fuente de pantalla; debe vivir tanto como la captura.
        _remote: Option<OwnedFd>,
    },
    Web(Arc<WebFeed>),
}

impl Source {
    pub fn start(
        ctx: &Arc<Ctx>,
        prod: &Production,
        spec: &SourceSpec,
        layout: Layout,
        remote: Option<OwnedFd>,
    ) -> Result<Source, String> {
        if let SourceKind::Browser { .. } = spec.kind {
            // El pad de vídeo de una fuente web solo existe mientras se ve: una página oculta
            // entrega 1 fps y dejaría un pad casi mudo en el compositor (sección 8).
            let video = Link::new(prod, spec, layout, true, true, true);
            let audio = Link::new(prod, spec, layout, false, false, false);
            let feed =
                WebFeed::register(ctx, &spec.id, prod.base_time, video.clone(), audio.clone());
            log(format!("fuente web «{}» lista (rev {})", spec.id, spec.rev));
            return Ok(Source {
                id: spec.id.clone(),
                rev: spec.rev,
                started: Instant::now(),
                feed: Feed::Web(feed),
                links: vec![video, audio],
                app_node: None,
            });
        }

        let video = spec.kind.has_video();
        if let (SourceKind::AppAudio { .. }, Err(e)) = (&spec.kind, &ctx.apps) {
            return Err(format!("sin conexión con PipeWire: {e}"));
        }
        let pipeline = build_pipeline(&spec.kind, prod.canvas.fps, remote.as_ref())?;
        let app_node = match &spec.kind {
            SourceKind::AppAudio { .. } => {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let node = format!(
                    "{NODE_PREFIX}app-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                );
                // Sin `always-process`, `pipewiresrc` no termina de arrancar ni se puede parar
                // hasta que tiene un enlace: una aplicación cerrada colgaría el motor (spike 4).
                let props = gst::Structure::builder("props")
                    .field("node.name", node.as_str())
                    .field("node.always-process", "true")
                    .field("media.name", spec.id.0.as_str())
                    .build();
                pipeline
                    .by_name("src")
                    .unwrap()
                    .set_property("stream-properties", props);
                Some(node)
            }
            _ => None,
        };
        // Mismo reloj y mismo base time que `P`: los timestamps de captura ya están en el running
        // time de `P` y el compositor los compara directamente.
        pipeline.use_clock(Some(&ctx.clock));
        pipeline.set_start_time(gst::ClockTime::NONE);
        pipeline.set_base_time(prod.base_time);

        let (c, id, rev) = (ctx.clone(), spec.id.clone(), spec.rev);
        pipeline.bus().unwrap().set_sync_handler(move |_, msg| {
            if let Some(reason) = bus_error(msg) {
                let _ = c.events.send(Event::SourceFailed {
                    id: id.clone(),
                    rev,
                    reason,
                });
            }
            gst::BusSyncReply::Drop
        });

        let link = Link::new(prod, spec, layout, video, false, false);
        let sink = pipeline
            .by_name("sink")
            .and_then(|s| s.downcast::<gst_app::AppSink>().ok())
            .ok_or("fuente sin appsink")?;
        let l = link.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let (Some(buf), Some(caps)) = (sample.buffer_owned(), sample.caps()) {
                        l.push(buf, caps);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            let _ = pipeline.set_state(gst::State::Null);
            link.close();
            return Err(format!("el pipeline de la fuente no arranca: {e:?}"));
        }
        if let (Some(node), SourceKind::AppAudio { app }, Ok(apps)) =
            (&app_node, &spec.kind, &ctx.apps)
        {
            apps.set(&spec.id, node, app);
        }
        log(format!("fuente «{}» en marcha (rev {})", spec.id, spec.rev));
        Ok(Source {
            id: spec.id.clone(),
            rev: spec.rev,
            started: Instant::now(),
            feed: Feed::Pipeline {
                pipeline,
                _remote: remote,
            },
            links: vec![link],
            app_node,
        })
    }

    pub fn set_layout(&self, layout: Layout) {
        for l in &self.links {
            l.set_layout(layout);
        }
    }

    pub fn is_web(&self) -> bool {
        matches!(self.feed, Feed::Web(_))
    }

    /// Para la fuente, desenlaza y libera sus pads de `P` y destruye sus `appsrc`.
    pub fn stop(self, ctx: &Ctx) {
        if let (Some(node), Ok(apps)) = (&self.app_node, &ctx.apps) {
            apps.remove(node);
        }
        match &self.feed {
            // En NULL ya no hay hilo de streaming que pueda enlazar el appsrc a la vez.
            Feed::Pipeline { pipeline, .. } => {
                let _ = pipeline.set_state(gst::State::Null);
            }
            // Fuera del registro, el lector del enlace de medios ya no la encuentra.
            Feed::Web(feed) => feed.unregister(ctx),
        }
        for l in &self.links {
            l.close();
        }
        log(format!("fuente «{}» retirada", self.id));
    }
}

/// Estado del `appsrc` de una fuente en `P`.
#[derive(Default)]
struct Slot {
    appsrc: Option<gst_app::AppSrc>,
    caps: Option<gst::Caps>,
    /// Elementos entre el `appsrc` y el pad del mezclador.
    chain: Vec<gst::Element>,
    pad: Option<gst::Pad>,
    /// Fuente retirada: no se vuelve a enlazar.
    closed: bool,
}

/// Paso de los buffers de vídeo o de audio de una fuente a `P`.
pub(crate) struct Link {
    /// Prefijo de los nombres de sus elementos en `P` (ver `SourceOwners`).
    prefix: String,
    owners: SourceOwners,
    prod: gst::Pipeline,
    /// Compositor o mezclador de `P`.
    mixer: gst::Element,
    video: bool,
    /// Suelta su pad mientras la fuente está oculta y descarta los buffers.
    detach_hidden: bool,
    /// Vídeo con alfa premultiplicado (CEF).
    premultiplied: bool,
    /// Cuándo volvió a verse una fuente que suelta su pad oculta (para medir el primer frame).
    shown_at: Mutex<Option<Instant>>,
    slot: Mutex<Slot>,
    layout: Mutex<Layout>,
}

impl Link {
    fn new(
        prod: &Production,
        spec: &SourceSpec,
        layout: Layout,
        video: bool,
        detach_hidden: bool,
        premultiplied: bool,
    ) -> Arc<Link> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let prefix = format!("fuente{}", NEXT.fetch_add(1, Ordering::Relaxed));
        prod.owners
            .lock()
            .unwrap()
            .insert(prefix.clone(), (spec.id.clone(), spec.rev));
        Arc::new(Link {
            prefix,
            owners: prod.owners.clone(),
            prod: prod.pipeline.clone(),
            mixer: if video {
                prod.comp.clone()
            } else {
                prod.amix.clone()
            },
            video,
            detach_hidden,
            premultiplied,
            shown_at: Mutex::new(None),
            slot: Mutex::new(Slot::default()),
            layout: Mutex::new(layout),
        })
    }

    fn shown(&self) -> bool {
        let l = self.layout.lock().unwrap();
        if self.video {
            l.video.is_some_and(|v| v.shown)
        } else {
            l.audio.is_some_and(|a| a.shown)
        }
    }

    /// Si los buffers se van a usar (comprobación barata antes de construirlos).
    pub fn wants_buffers(&self) -> bool {
        !self.detach_hidden || self.shown()
    }

    /// Reenvía un buffer a `P`. El `appsrc` se crea con el primer buffer, para que sus *caps* sean
    /// las reales de la fuente.
    pub fn push(&self, buf: gst::Buffer, caps: &gst::CapsRef) {
        let mut slot = self.slot.lock().unwrap();
        if slot.closed || (self.detach_hidden && !self.shown()) {
            return;
        }
        if slot.appsrc.is_none() {
            if let Err(e) = self.link(&mut slot, caps) {
                log(format!("no se pudo enlazar la fuente en P: {e}"));
                self.unlink_slot(&mut slot);
                return;
            }
            if let Some(t) = self.shown_at.lock().unwrap().take() {
                log(format!(
                    "{}: primer frame {} ms después de volver a programa",
                    self.prefix,
                    t.elapsed().as_millis()
                ));
            } else if self.detach_hidden {
                log(format!("{}: enlazada en P", self.prefix));
            }
        } else if slot.caps.as_ref().is_none_or(|c| c.as_ref() != caps) {
            // La pantalla o la página pueden cambiar de tamaño: el appsrc anuncia las caps nuevas.
            let owned = caps.to_owned();
            slot.appsrc.as_ref().unwrap().set_caps(Some(&owned));
            slot.caps = Some(owned);
        }
        let _ = slot.appsrc.as_ref().unwrap().push_buffer(buf);
    }

    pub fn set_layout(&self, layout: Layout) {
        let was_shown = self.shown();
        {
            let mut cur = self.layout.lock().unwrap();
            if *cur == layout {
                return;
            }
            *cur = layout;
        }
        if self.detach_hidden && !self.shown() {
            self.unlink();
            return;
        }
        if self.detach_hidden && !was_shown {
            *self.shown_at.lock().unwrap() = Some(Instant::now());
        }
        if let Some(pad) = self.slot.lock().unwrap().pad.as_ref() {
            self.apply_layout(pad, &layout);
        }
    }

    /// Suelta el pad y destruye el `appsrc`; el siguiente buffer vuelve a enlazar.
    pub fn unlink(&self) {
        let mut slot = self.slot.lock().unwrap();
        self.unlink_slot(&mut slot);
    }

    /// Retira el paso para siempre.
    pub fn close(&self) {
        let mut slot = self.slot.lock().unwrap();
        slot.closed = true;
        self.unlink_slot(&mut slot);
        self.owners.lock().unwrap().remove(&self.prefix);
    }

    fn unlink_slot(&self, slot: &mut Slot) {
        let appsrc = slot.appsrc.take();
        let pad = slot.pad.take();
        let chain = std::mem::take(&mut slot.chain);
        slot.caps = None;
        let Some(appsrc) = appsrc else { return };
        let tail = chain
            .last()
            .and_then(|e| e.static_pad("src"))
            .or_else(|| appsrc.static_pad("src"));
        if let (Some(tail), Some(pad)) = (tail, pad.as_ref()) {
            let _ = tail.unlink(pad);
        }
        if let Some(pad) = pad {
            self.mixer.release_request_pad(&pad);
        }
        let _ = appsrc.set_state(gst::State::Null);
        for e in &chain {
            let _ = e.set_state(gst::State::Null);
            let _ = self.prod.remove(e);
        }
        let _ = self.prod.remove(&appsrc);
    }

    fn link(&self, slot: &mut Slot, caps: &gst::CapsRef) -> Result<(), String> {
        let appsrc = gst_app::AppSrc::builder()
            .caps(&caps.to_owned())
            .format(gst::Format::Time)
            .is_live(true)
            .do_timestamp(false)
            .name(self.prefix.as_str())
            .build();
        appsrc.set_property_from_str("leaky-type", "downstream");
        appsrc.set_property("max-buffers", 3u64);
        // Un appsrc en vivo declara latencia máxima 0 y el compositor y el mezclador no pueden
        // configurar la suya (spike 2, hallazgo 2).
        appsrc.set_property("min-latency", 0i64);
        appsrc.set_property("max-latency", 1_000_000_000i64);
        let head: gst::Element = appsrc.clone().upcast();
        // Se guarda ya en el slot: si algo falla, `unlink_slot` lo retira de `P`.
        slot.appsrc = Some(appsrc);
        slot.caps = Some(caps.to_owned());
        let mut chain = Vec::new();
        let dmabuf = caps
            .features(0)
            .is_some_and(|f| f.contains("memory:DMABuf"));
        if self.video && dmabuf {
            // Copia al llegar a una superficie VA propia: CEF recicla sus buffers y los reescribe
            // en menos de un frame, así que el compositor no puede conservar el de CEF como
            // último frame (spike 2, hallazgo 6).
            chain.push(make("vapostproc", &format!("{}-copia", self.prefix))?);
            let cf = make("capsfilter", &format!("{}-va", self.prefix))?;
            cf.set_property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .features(["memory:VAMemory"])
                    .field("format", "BGRA")
                    .build(),
            );
            chain.push(cf);
        }
        if !self.video {
            chain.push(make("audioconvert", &format!("{}-conv", self.prefix))?);
            chain.push(make("audioresample", &format!("{}-res", self.prefix))?);
        }
        let all: Vec<&gst::Element> = std::iter::once(&head).chain(chain.iter()).collect();
        self.prod
            .add_many(all.iter().copied())
            .map_err(|e| e.to_string())?;
        slot.chain = chain.clone();
        gst::Element::link_many(all.iter().copied()).map_err(|e| e.to_string())?;
        let pad = self
            .mixer
            .request_pad_simple("sink_%u")
            .ok_or("el mezclador no da un pad nuevo")?;
        slot.pad = Some(pad.clone());
        // Con el `vacompositor` parcheado el driver mezcla por píxel el alfa premultiplicado de
        // CEF (hito 2). `compositor` no tiene la propiedad: en la ruta de CPU el browser-host
        // entrega alfa directo.
        if self.premultiplied && pad.find_property(PREMULTIPLIED_ALPHA).is_some() {
            pad.set_property(PREMULTIPLIED_ALPHA, true);
        }
        self.apply_layout(&pad, &self.layout.lock().unwrap());
        let tail = all.last().unwrap().static_pad("src").unwrap();
        tail.link(&pad).map_err(|e| format!("{e:?}"))?;
        for e in &all {
            e.sync_state_with_parent().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn apply_layout(&self, pad: &gst::Pad, layout: &Layout) {
        if self.video {
            if let Some(v) = layout.video {
                pad.set_property("xpos", v.rect.x);
                pad.set_property("ypos", v.rect.y);
                pad.set_property("width", v.rect.width as i32);
                pad.set_property("height", v.rect.height as i32);
                // El orden de apilado se fija siempre de forma explícita (spike 2, hallazgo 4).
                // El 0 es del fondo de `P`: ninguna fuente puede empatar con él.
                pad.set_property("zorder", v.z.saturating_add(1));
                pad.set_property("alpha", if v.shown { 1.0f64 } else { 0.0 });
            }
        } else if let Some(a) = layout.audio {
            pad.set_property("volume", a.volume);
            pad.set_property("mute", !a.shown);
        }
    }
}

fn make(factory: &str, name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .name(name)
        .build()
        .map_err(|e| format!("{factory}: {e}"))
}

const APPSINK: &str = "appsink name=sink sync=false max-buffers=3 drop=true";

fn build_pipeline(
    kind: &SourceKind,
    fps: u32,
    remote: Option<&OwnedFd>,
) -> Result<gst::Pipeline, String> {
    let desc = match kind {
        SourceKind::TestVideo { .. } => {
            format!("videotestsrc name=src is-live=true ! capsfilter name=caps ! {APPSINK}")
        }
        SourceKind::Screen { .. } => format!("pipewiresrc name=src ! video/x-raw ! {APPSINK}"),
        SourceKind::TestAudio { .. } => format!(
            "audiotestsrc name=src is-live=true ! audioconvert ! audioresample ! \
             {AUDIO_CAPS} ! {APPSINK}"
        ),
        SourceKind::AudioCapture { .. } => format!(
            "pipewiresrc name=src ! audioconvert ! audioresample ! {AUDIO_CAPS} ! {APPSINK}"
        ),
        // Sin conexión automática: el hilo de PipeWire enlaza los streams de la aplicación. Las
        // caps fijas dan a la captura puertos FL/FR a los que enlazar.
        SourceKind::AppAudio { .. } => format!(
            "pipewiresrc name=src autoconnect=false ! \
             audio/x-raw,format=F32LE,rate=48000,channels=2 ! \
             audioconvert ! audioresample ! {AUDIO_CAPS} ! {APPSINK}"
        ),
        SourceKind::Browser { .. } => unreachable!("las fuentes web no tienen pipeline propio"),
    };
    let pipeline = gst::parse::launch(&desc)
        .map_err(|e| format!("pipeline de la fuente: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "pipeline de la fuente: no es un pipeline".to_string())?;
    let src = pipeline.by_name("src").unwrap();
    match kind {
        SourceKind::TestVideo {
            pattern,
            width,
            height,
        } => {
            set_enum(&src, "pattern", pattern)?;
            // Formato fijo y con alfa: sin él, `videotestsrc` elige uno que `vacompositor` no
            // acepta (not-negotiated, medido).
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "BGRA")
                .field("width", *width as i32)
                .field("height", *height as i32)
                .field("framerate", gst::Fraction::new(fps as i32, 1))
                .build();
            pipeline.by_name("caps").unwrap().set_property("caps", caps);
        }
        SourceKind::Screen { node_id } => {
            let fd = remote.ok_or("falta el remoto de PipeWire")?;
            src.set_property("fd", fd.as_raw_fd());
            src.set_property("path", node_id.to_string());
            // Reenvía el último frame a la frecuencia del lienzo: una pantalla estática casi no
            // emite frames y un pad sin datos añade ≈62 ms al compositor (spike 2, hallazgo 3).
            src.set_property("keepalive-time", (1000 / fps.max(1)) as i32);
        }
        SourceKind::TestAudio { freq_hz } => {
            if *freq_hz == 0 {
                set_enum(&src, "wave", "silence")?;
            } else {
                set_enum(&src, "wave", "sine")?;
                src.set_property("freq", *freq_hz as f64);
                src.set_property("volume", 0.1f64);
            }
        }
        SourceKind::AudioCapture { target } => {
            if let Some(t) = target {
                src.set_property("target-object", t);
            }
        }
        SourceKind::AppAudio { .. } | SourceKind::Browser { .. } => {}
    }
    Ok(pipeline)
}

/// Fija una propiedad enumerada por su nombre corto, con error en vez de pánico si no existe.
fn set_enum(el: &gst::Element, prop: &str, nick: &str) -> Result<(), String> {
    let pspec = el
        .find_property(prop)
        .ok_or_else(|| format!("{prop}: propiedad desconocida"))?;
    let value = glib::EnumClass::with_type(pspec.value_type())
        .and_then(|c| c.to_value_by_nick(nick))
        .ok_or_else(|| format!("{prop}: valor desconocido «{nick}»"))?;
    el.set_property_from_value(prop, &value);
    Ok(())
}
