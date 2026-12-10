//! Paso de los buffers de una fuente a `P`: un `appsrc` enlazado a un pad del compositor o del
//! mezclador, que se crea con el primer buffer y se suelta al retirar u ocultar la fuente.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::SourceSpec;

use crate::ctx::log;
use crate::probe::PREMULTIPLIED_ALPHA;
use crate::production::{Production, SourceOwners, make_level};
use crate::scene::Layout;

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
    pub(super) fn new(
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
        // Una ventana o una página pueden cambiar de tamaño. Un pad vivo no se renegocia: con
        // varios cambios seguidos, el compositor mapeó un buffer viejo con las caps nuevas (aviso
        // crítico de `gst_video_frame_map_id`) y `P` dejó de producir frames. El `appsrc` y su pad
        // se sustituyen por otros nuevos, como al añadir la fuente (sección 5).
        let renegotiate =
            slot.appsrc.is_some() && slot.caps.as_ref().is_none_or(|c| c.as_ref() != caps);
        if renegotiate {
            self.unlink_slot(&mut slot);
        }
        if slot.appsrc.is_none() {
            if let Err(e) = self.link(&mut slot, caps) {
                log(format!("no se pudo enlazar la fuente en P: {e}"));
                self.unlink_slot(&mut slot);
                return;
            }
            if renegotiate {
                log(format!(
                    "{}: caps nuevas ({}), pad nuevo",
                    self.prefix,
                    size(caps)
                ));
            } else if let Some(t) = self.shown_at.lock().unwrap().take() {
                log(format!(
                    "{}: primer frame {} ms después de volver a programa",
                    self.prefix,
                    t.elapsed().as_millis()
                ));
            } else if self.detach_hidden {
                log(format!("{}: enlazada en P", self.prefix));
            }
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
            // Mide ya en el formato del mezclador y antes del volumen de su pad (antes del fader).
            chain.push(make_level(&format!("{}-nivel", self.prefix))?);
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

/// Tamaño de unas caps de vídeo, para el registro.
fn size(caps: &gst::CapsRef) -> String {
    let dim = |f| caps.structure(0).and_then(|s| s.get::<i32>(f).ok());
    match (dim("width"), dim("height")) {
        (Some(w), Some(h)) => format!("{w}x{h}"),
        _ => "sin tamaño".into(),
    }
}

fn make(factory: &str, name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .name(name)
        .build()
        .map_err(|e| format!("{factory}: {e}"))
}
