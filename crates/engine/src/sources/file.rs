//! Fuente de archivo de vídeo: `filesrc ! decodebin3` y, por cada flujo que elige `decodebin3` (uno
//! de vídeo y uno de audio como mucho), una rama hacia su `appsink`. Un archivo no es una fuente en
//! vivo: los `appsink` sincronizan con el reloj maestro, así que entregan cada buffer a su hora, y
//! el motor lo reestampa en el running time de `P`. El bucle es un seek de segmento sin vaciado: al
//! volver al principio el running time sigue creciendo y no queda hueco.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::{EngineToCore, Id, SourceKind, SourceSpec};

use super::Link;
use crate::ctx::{Ctx, Event, bus_error, log};
use crate::production::AUDIO_CAPS;

/// Formatos que los compositores de las dos rutas aceptan en memoria del sistema: un vídeo opaco
/// pasa sin convertir y uno con alfa (WebM con canal alfa) se convierte a BGRA.
const VIDEO_CAPS: &str = "video/x-raw,format={NV12,I420,BGRA}";

pub(super) struct FileFeed {
    pipeline: gst::Pipeline,
    /// Fuente retirada. Se toma mientras cambia el estado del pipeline: una tarea pendiente
    /// (arrancar o volver al principio) no puede reanimar un pipeline ya parado.
    stopped: Arc<Mutex<bool>>,
}

impl FileFeed {
    pub fn start(
        ctx: &Arc<Ctx>,
        spec: &SourceSpec,
        prod_base: gst::ClockTime,
        video: Arc<Link>,
        audio: Arc<Link>,
    ) -> Result<FileFeed, String> {
        let SourceKind::MediaFile { path, looping } = &spec.kind else {
            return Err("no es una fuente de archivo".into());
        };
        let (id, rev, looping) = (&spec.id, spec.rev, *looping);
        // Un archivo que no está se explica así, y no con el error de `filesrc`.
        std::fs::metadata(path).map_err(|e| format!("no se puede abrir el archivo: {e}"))?;
        let pipeline = gst::Pipeline::new();
        let src = make("filesrc")?;
        src.set_property("location", path);
        let dec = make("decodebin3")?;
        pipeline.add_many([&src, &dec]).map_err(|e| e.to_string())?;
        src.link(&dec).map_err(|e| e.to_string())?;
        // Mismo reloj que `P`; el base time es el suyo, y la diferencia con el de `P` se suma a
        // cada buffer.
        pipeline.use_clock(Some(&ctx.clock));

        if let Some(bin) = dec.downcast_ref::<gst::Bin>() {
            let id = id.clone();
            bin.connect_deep_element_added(move |_, _, el| {
                if let Some(f) = el
                    .factory()
                    .filter(|f| f.has_type(gst::ElementFactoryType::DECODER))
                {
                    log(format!("fuente «{id}»: decodificador {}", f.name()));
                }
            });
        }

        let taken = Arc::new(Mutex::new((false, false)));
        let (c, sid, weak) = (ctx.clone(), id.clone(), pipeline.downgrade());
        let (v, a) = (video.clone(), audio.clone());
        dec.connect_pad_added(move |_, pad| {
            let Some(pipeline) = weak.upgrade() else {
                return;
            };
            // Subtítulos o un segundo flujo del mismo tipo no se usan, pero se enlazan a un
            // sumidero: un pad sin enlazar podría parar el resto con `not-linked`.
            let Some(is_video) = stream_is_video(pad) else {
                discard(&pipeline, pad);
                return;
            };
            {
                let mut t = taken.lock().unwrap();
                let slot = if is_video { &mut t.0 } else { &mut t.1 };
                if std::mem::replace(slot, true) {
                    discard(&pipeline, pad);
                    return;
                }
            }
            let link = if is_video { v.clone() } else { a.clone() };
            let size = is_video.then(|| (c.clone(), sid.clone()));
            if let Err(reason) = branch(&pipeline, pad, is_video, prod_base, link, size) {
                let _ = c.events.send(Event::SourceFailed {
                    id: sid.clone(),
                    rev,
                    reason,
                });
            }
        });

        let stopped = Arc::new(Mutex::new(false));
        let prerolled = AtomicBool::new(false);
        let (c, id, weak, guard) = (
            ctx.clone(),
            id.clone(),
            pipeline.downgrade(),
            stopped.clone(),
        );
        pipeline.bus().unwrap().set_sync_handler(move |_, msg| {
            match msg.view() {
                // Con el primer preroll se pide el segmento que hace posible el bucle y se arranca.
                gst::MessageView::AsyncDone(_)
                    if looping && !prerolled.swap(true, Ordering::SeqCst) =>
                {
                    run(&weak, &guard, |p| {
                        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::SEGMENT;
                        if p.seek_simple(flags, gst::ClockTime::ZERO).is_err() {
                            log("archivo: no admite el seek de segmento; se reproduce una vez");
                        }
                        let _ = p.set_state(gst::State::Playing);
                    });
                }
                // Fin del segmento: vuelve al principio sin vaciar el pipeline.
                gst::MessageView::SegmentDone(_) => run(&weak, &guard, |p| {
                    let _ = p.seek_simple(gst::SeekFlags::SEGMENT, gst::ClockTime::ZERO);
                }),
                // Terminó sin bucle: suelta sus pads, porque un pad sin datos haría esperar al
                // compositor su ventana de latencia en cada tick.
                gst::MessageView::Eos(_) => {
                    video.unlink();
                    audio.unlink();
                    log(format!("fuente «{id}»: reproducción terminada"));
                    let _ = c.events.send(Event::SourceEnded {
                        id: id.clone(),
                        rev,
                    });
                }
                _ => {
                    if let Some(reason) = bus_error(msg) {
                        let _ = c.events.send(Event::SourceFailed {
                            id: id.clone(),
                            rev,
                            reason,
                        });
                    }
                }
            }
            gst::BusSyncReply::Drop
        });

        // Con bucle, primero el preroll (el seek de segmento necesita el pipeline en PAUSED); el
        // cambio de estado es asíncrono y el hilo de control no espera.
        let target = if looping {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        if let Err(e) = pipeline.set_state(target) {
            let _ = pipeline.set_state(gst::State::Null);
            return Err(format!("el pipeline del archivo no arranca: {e:?}"));
        }
        Ok(FileFeed { pipeline, stopped })
    }

    pub fn stop(&self) {
        let mut stopped = self.stopped.lock().unwrap();
        *stopped = true;
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Ejecuta `f` sobre el pipeline fuera del hilo de streaming que publicó el mensaje, salvo que la
/// fuente ya esté retirada.
fn run(
    weak: &glib::WeakRef<gst::Pipeline>,
    stopped: &Arc<Mutex<bool>>,
    f: impl FnOnce(&gst::Pipeline) + Send + 'static,
) {
    let Some(p) = weak.upgrade() else {
        return;
    };
    let stopped = stopped.clone();
    p.call_async(move |el| {
        let guard = stopped.lock().unwrap();
        if !*guard && let Some(p) = el.downcast_ref::<gst::Pipeline>() {
            f(p);
        }
    });
}

/// Si el pad de `decodebin3` es de vídeo (`Some(true)`), de audio (`Some(false)`) o de otra cosa.
fn stream_is_video(pad: &gst::Pad) -> Option<bool> {
    if let Some(t) = pad.stream().map(|s| s.stream_type()) {
        if t.contains(gst::StreamType::VIDEO) {
            return Some(true);
        }
        if t.contains(gst::StreamType::AUDIO) {
            return Some(false);
        }
        return None;
    }
    let name = pad.name();
    if name.starts_with("video") {
        Some(true)
    } else if name.starts_with("audio") {
        Some(false)
    } else {
        None
    }
}

/// Rama de un flujo hasta su `appsink`, que reestampa cada buffer en el running time de `P` y lo
/// pasa a su [`Link`]. Con `size`, anuncia al núcleo el tamaño de la imagen con el primer frame y
/// cada vez que cambia, para encajar el vídeo a su proporción.
fn branch(
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
    video: bool,
    prod_base: gst::ClockTime,
    link: Arc<Link>,
    size: Option<(Arc<Ctx>, Id)>,
) -> Result<(), String> {
    let mut chain = if video {
        vec![make("videoconvert")?, capsfilter(VIDEO_CAPS)?]
    } else {
        vec![
            make("audioconvert")?,
            make("audioresample")?,
            capsfilter(AUDIO_CAPS)?,
        ]
    };
    let sink = gst_app::AppSink::builder()
        .sync(true)
        .enable_last_sample(false)
        .build();
    chain.push(sink.clone().upcast());

    let mut current: Option<(u32, u32)> = None;
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let (Some(buf), Some(caps)) = (sample.buffer(), sample.caps()) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Some(pts) = prod_running_time(s, &sample, buf, prod_base) else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                if let Some((ctx, id)) = &size
                    && let Some((width, height)) = display_size(caps)
                    && current != Some((width, height))
                {
                    current = Some((width, height));
                    log(format!("fuente «{id}»: imagen de {width}x{height}"));
                    ctx.send(&EngineToCore::SourceSize {
                        source: id.clone(),
                        width,
                        height,
                    });
                }
                let mut out = buf.copy();
                {
                    let b = out.make_mut();
                    b.set_pts(pts);
                    b.set_dts(gst::ClockTime::NONE);
                }
                link.push(out, caps);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    pipeline.add_many(&chain).map_err(|e| e.to_string())?;
    gst::Element::link_many(&chain).map_err(|e| e.to_string())?;
    pad.link(&chain[0].static_pad("sink").unwrap())
        .map_err(|e| format!("{e:?}"))?;
    for e in &chain {
        e.sync_state_with_parent().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Enlaza un flujo que no se usa a un `fakesink`.
fn discard(pipeline: &gst::Pipeline, pad: &gst::Pad) {
    let Ok(sink) = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .property("async", false)
        .build()
    else {
        return;
    };
    if pipeline.add(&sink).is_ok() {
        let _ = pad.link(&sink.static_pad("sink").unwrap());
        let _ = sink.sync_state_with_parent();
    }
}

/// Running time de `P` en que se debe mostrar el buffer: su running time en el pipeline del
/// archivo más la diferencia entre los base time de los dos pipelines (el mismo reloj).
fn prod_running_time(
    sink: &gst_app::AppSink,
    sample: &gst::Sample,
    buf: &gst::BufferRef,
    prod_base: gst::ClockTime,
) -> Option<gst::ClockTime> {
    let segment = sample.segment()?.downcast_ref::<gst::format::Time>()?;
    let rt = segment.to_running_time(buf.pts()?)?;
    (rt + sink.base_time()?).checked_sub(prod_base)
}

/// Tamaño de la imagen tal como se ve, con la proporción de píxel aplicada al ancho.
fn display_size(caps: &gst::CapsRef) -> Option<(u32, u32)> {
    let s = caps.structure(0)?;
    let (w, h) = (s.get::<i32>("width").ok()?, s.get::<i32>("height").ok()?);
    let par = s
        .get::<gst::Fraction>("pixel-aspect-ratio")
        .unwrap_or_else(|_| gst::Fraction::new(1, 1));
    let w = i64::from(w) * i64::from(par.numer()) / i64::from(par.denom().max(1));
    Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?))
}

fn capsfilter(caps: &str) -> Result<gst::Element, String> {
    let caps = caps
        .parse::<gst::Caps>()
        .map_err(|e| format!("caps «{caps}»: {e}"))?;
    gst::ElementFactory::make("capsfilter")
        .property("caps", caps)
        .build()
        .map_err(|e| format!("capsfilter: {e}"))
}

fn make(factory: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| format!("{factory}: {e}"))
}
