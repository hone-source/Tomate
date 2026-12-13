//! Paso de los buffers de una fuente a `P`: un `appsrc` enlazado a un pad del compositor o del
//! mezclador, que se crea con el primer buffer y se suelta al retirar la fuente.
//!
//! El vídeo de una fuente oculta suelta también su pad hasta que vuelve a verse, y solo se guarda su
//! último frame para volver con él. Con el pad enlazado y alfa 0, `vacompositor` subía el frame a
//! una superficie VA y lo mezclaba en cada tick igualmente: soltarlo ahorra unos 10 puntos de CPU
//! y 15 de GPU con tres fuentes de 1080p ocultas (medido el 11 de diciembre de 2026, sección 5).
//! El audio oculto sigue enlazado y en silencio.
//!
//! El audio entra en las dos mezclas de `P`: la del programa y la de la pista VOD. Un `tee` tras su
//! `level` reparte la cadena en dos colas, una a cada mezclador; la que sale de la VOD solo
//! silencia su pad, sin reenlazar nada.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::{Rect, SourceSpec};

use crate::ctx::log;
use crate::probe::PREMULTIPLIED_ALPHA;
use crate::production::{Production, SourceOwners, make_level};
use crate::scene::Layout;

/// Estado del `appsrc` de una fuente en `P`.
#[derive(Default)]
struct Slot {
    appsrc: Option<gst_app::AppSrc>,
    caps: Option<gst::Caps>,
    /// Elementos entre el `appsrc` y los pads de los mezcladores.
    chain: Vec<gst::Element>,
    pad: Option<gst::Pad>,
    /// Pad del mezclador de la VOD (solo audio).
    vod_pad: Option<gst::Pad>,
    /// Último frame de un vídeo oculto, con sus *caps*: al volver a verse, el pad se enlaza con él
    /// en el momento (ver `Link::set_layout`).
    hidden_frame: Option<(gst::Buffer, gst::Caps)>,
    /// Fuente retirada: no se vuelve a enlazar.
    closed: bool,
}

/// Lo que lleva un [`Link`].
#[derive(Clone, Copy)]
pub(crate) enum Media {
    /// Vídeo, con el alfa premultiplicado (CEF, o las imágenes en la ruta VA) o directo.
    Video {
        premultiplied: bool,
    },
    Audio,
}

/// Paso de los buffers de vídeo o de audio de una fuente a `P`.
pub(crate) struct Link {
    /// Prefijo de los nombres de sus elementos en `P` (ver `SourceOwners`).
    prefix: String,
    owners: SourceOwners,
    prod: gst::Pipeline,
    /// Compositor o mezclador de `P`.
    mixer: gst::Element,
    /// Mezclador de la VOD (solo audio).
    vod_mixer: Option<gst::Element>,
    /// Vídeo: suelta su pad mientras la fuente está oculta y descarta los buffers.
    video: bool,
    /// Vídeo con alfa premultiplicado.
    premultiplied: bool,
    /// Lienzo (ancho, alto) al que se ajusta el rect cuando el `vacompositor` no trae el parche
    /// (ver `Production::clamp_to_canvas`).
    clamp: Option<(i32, i32)>,
    /// Cuándo volvió a verse la fuente (para medir el primer frame).
    shown_at: Mutex<Option<Instant>>,
    slot: Mutex<Slot>,
    layout: Mutex<Layout>,
}

impl Link {
    pub(super) fn new(
        prod: &Production,
        spec: &SourceSpec,
        layout: Layout,
        media: Media,
    ) -> Arc<Link> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (video, premultiplied) = match media {
            Media::Video { premultiplied } => (true, premultiplied),
            Media::Audio => (false, false),
        };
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
            vod_mixer: (!video).then(|| prod.vmix.clone()),
            video,
            premultiplied,
            clamp: (video && prod.clamp_to_canvas).then(|| {
                let c = &prod.canvas;
                (c.width as i32, c.height as i32)
            }),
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
        !self.video || self.shown()
    }

    /// Reenvía un buffer a `P`. El `appsrc` se crea con el primer buffer, para que sus *caps* sean
    /// las reales de la fuente.
    pub fn push(&self, buf: gst::Buffer, caps: &gst::CapsRef) {
        let mut slot = self.slot.lock().unwrap();
        if slot.closed {
            return;
        }
        if !self.wants_buffers() {
            // Un DMA-BUF es de quien lo produce (CEF recicla los suyos y los reescribe): no se
            // guarda.
            if !is_dmabuf(caps) {
                slot.hidden_frame = Some((buf, caps.to_owned()));
            }
            return;
        }
        self.feed(&mut slot, buf, caps);
    }

    /// Pasa un buffer al `appsrc`, que se enlaza si aún no lo está.
    fn feed(&self, slot: &mut Slot, buf: gst::Buffer, caps: &gst::CapsRef) {
        // Una ventana o una página pueden cambiar de tamaño. Un pad vivo no se renegocia: con
        // varios cambios seguidos, el compositor mapeó un buffer viejo con las caps nuevas (aviso
        // crítico de `gst_video_frame_map_id`) y `P` dejó de producir frames. El `appsrc` y su pad
        // se sustituyen por otros nuevos, como al añadir la fuente (sección 5).
        let renegotiate =
            slot.appsrc.is_some() && slot.caps.as_ref().is_none_or(|c| c.as_ref() != caps);
        if renegotiate {
            self.unlink_slot(slot);
        }
        if slot.appsrc.is_none() {
            if let Err(e) = self.link(slot, caps) {
                log(format!("no se pudo enlazar la fuente en P: {e}"));
                self.unlink_slot(slot);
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
            } else if self.video {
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
        if !self.wants_buffers() {
            self.unlink();
            return;
        }
        let mut slot = self.slot.lock().unwrap();
        if self.video && !was_shown {
            // El pad de la fuente que se oculta se suelta ya, así que el de esta tiene que entrar
            // con un frame en este mismo momento: esperando al siguiente de la fuente, el
            // compositor sacaba un frame solo con el fondo en 12 de 20 cortes de escena (medido
            // el 11 de diciembre de 2026). Su timestamp se lleva al principio y sin duración, para
            // que el compositor lo use en el siguiente tick, sea cual sea su instante, hasta que
            // llegue uno nuevo.
            match slot.hidden_frame.take() {
                Some((mut buf, caps)) if !slot.closed => {
                    {
                        let b = buf.make_mut();
                        b.set_pts(gst::ClockTime::ZERO);
                        b.set_dts(gst::ClockTime::NONE);
                        b.set_duration(gst::ClockTime::NONE);
                    }
                    self.feed(&mut slot, buf, &caps);
                    log(format!(
                        "{}: de vuelta en programa con su último frame",
                        self.prefix
                    ));
                }
                _ => *self.shown_at.lock().unwrap() = Some(Instant::now()),
            }
        }
        if let Some(pad) = slot.pad.as_ref() {
            self.apply_layout(pad, slot.vod_pad.as_ref(), &layout);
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
        let pads = [slot.pad.take(), slot.vod_pad.take()];
        let chain = std::mem::take(&mut slot.chain);
        slot.caps = None;
        // Una fuente que se calla (un archivo terminado, una página sin enlace) no puede volver a
        // enlazarse con un frame guardado: dejaría un pad sin datos en el compositor.
        slot.hidden_frame = None;
        let Some(appsrc) = appsrc else { return };
        for pad in pads.into_iter().flatten() {
            if let Some(peer) = pad.peer() {
                let _ = peer.unlink(&pad);
            }
            if let Some(mixer) = pad.parent_element() {
                mixer.release_request_pad(&pad);
            }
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
        if self.video && is_dmabuf(caps) {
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
        let mut all: Vec<gst::Element> = std::iter::once(head).chain(chain).collect();
        self.prod.add_many(all.iter()).map_err(|e| e.to_string())?;
        slot.chain = all[1..].to_vec();
        gst::Element::link_many(all.iter()).map_err(|e| e.to_string())?;
        let mut tail = all.last().unwrap().clone();
        let mut vod_tail = None;
        if let Some(vmix) = &self.vod_mixer {
            // Tras su `level`, el audio se reparte entre la mezcla del programa y la de la VOD, con
            // una cola en cada rama para que un mezclador no frene al otro.
            let tee = make("tee", &format!("{}-reparto", self.prefix))?;
            let queue = make("queue", &format!("{}-cola", self.prefix))?;
            let vod_queue = make("queue", &format!("{}-colavod", self.prefix))?;
            let extra = [tee, queue, vod_queue];
            self.prod.add_many(&extra).map_err(|e| e.to_string())?;
            slot.chain.extend(extra.iter().cloned());
            let [tee, queue, vod_queue] = extra;
            tail.link(&tee).map_err(|e| e.to_string())?;
            tee.link(&queue).map_err(|e| e.to_string())?;
            tee.link(&vod_queue).map_err(|e| e.to_string())?;
            all.extend([tee, queue.clone(), vod_queue.clone()]);
            tail = queue;
            vod_tail = Some((vmix, vod_queue));
        }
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
        if let Some((vmix, _)) = &vod_tail {
            slot.vod_pad = Some(
                vmix.request_pad_simple("sink_%u")
                    .ok_or("el mezclador de la VOD no da un pad nuevo")?,
            );
        }
        self.apply_layout(&pad, slot.vod_pad.as_ref(), &self.layout.lock().unwrap());
        let link = |from: &gst::Element, to: &gst::Pad| {
            from.static_pad("src")
                .unwrap()
                .link(to)
                .map(|_| ())
                .map_err(|e| format!("{e:?}"))
        };
        link(&tail, &pad)?;
        if let (Some((_, vod_queue)), Some(vod_pad)) = (&vod_tail, slot.vod_pad.as_ref()) {
            link(vod_queue, vod_pad)?;
        }
        for e in &all {
            e.sync_state_with_parent().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn apply_layout(&self, pad: &gst::Pad, vod_pad: Option<&gst::Pad>, layout: &Layout) {
        if self.video {
            if let Some(v) = layout.video {
                // Sin el parche, la parte que se sale del lienzo colgaría la GPU: se pinta solo lo
                // que queda dentro, deformado, y nada si queda entera fuera.
                let (rect, visible) = match self.clamp.map(|(w, h)| clamp_to_canvas(v.rect, w, h)) {
                    Some(Some(r)) => (r, v.shown),
                    Some(None) => (OUTSIDE_CANVAS, false),
                    None => (v.rect, v.shown),
                };
                pad.set_property("xpos", rect.x);
                pad.set_property("ypos", rect.y);
                pad.set_property("width", rect.width as i32);
                pad.set_property("height", rect.height as i32);
                // El orden de apilado se fija siempre de forma explícita (spike 2, hallazgo 4).
                // El 0 es del fondo de `P`: ninguna fuente puede empatar con él.
                pad.set_property("zorder", v.z.saturating_add(1));
                pad.set_property("alpha", if visible { 1.0f64 } else { 0.0 });
            }
        } else if let Some(a) = layout.audio {
            pad.set_property("volume", a.volume);
            pad.set_property("mute", !a.shown);
            if let Some(vod_pad) = vod_pad {
                vod_pad.set_property("volume", a.volume);
                vod_pad.set_property("mute", !a.shown || !a.vod);
            }
        }
    }
}

/// Pad de una fuente entera fuera del lienzo cuando se ajusta a él: un píxel con alfa 0.
const OUTSIDE_CANVAS: Rect = Rect {
    x: 0,
    y: 0,
    width: 1,
    height: 1,
};

/// Parte de `r` dentro de un lienzo de `w`×`h`, o `None` si queda entera fuera.
fn clamp_to_canvas(r: Rect, w: i32, h: i32) -> Option<Rect> {
    let (x0, y0) = (r.x.max(0), r.y.max(0));
    let x1 = (i64::from(r.x) + i64::from(r.width)).min(i64::from(w));
    let y1 = (i64::from(r.y) + i64::from(r.height)).min(i64::from(h));
    (x1 > i64::from(x0) && y1 > i64::from(y0)).then(|| Rect {
        x: x0,
        y: y0,
        width: (x1 - i64::from(x0)) as u32,
        height: (y1 - i64::from(y0)) as u32,
    })
}

fn is_dmabuf(caps: &gst::CapsRef) -> bool {
    caps.features(0)
        .is_some_and(|f| f.contains("memory:DMABuf"))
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
