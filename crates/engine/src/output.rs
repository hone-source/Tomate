//! Pipeline de salida de un destino: `appsrc` (H.264 y AAC ya codificados) → `flvmux` →
//! `rtmp2sink`. Cada destino tiene el suyo, independiente de los demás (regla 12).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tomate_protocol::engine::{AudioEncoding, VideoEncoding};

use crate::ctx::log;

/// Cola máxima por destino, medida en tiempo de vídeo pendiente. Al superarla se descarta vídeo
/// hasta el siguiente keyframe, nunca paquetes sueltos (sección 8).
const QUEUE_MAX_NS: u64 = 2_000_000_000;
/// Descartando durante más de esto, el destino se da por atascado y se reconecta: `rtmp2sink` no
/// da ningún error con un servidor congelado (spike 2, hallazgo 9).
const STALL_NS: u64 = 8_000_000_000;

pub(crate) struct Output {
    pub name: String,
    pub venc: VideoEncoding,
    pub aenc: AudioEncoding,
    pub pipeline: gst::Pipeline,
    dsink: gst::Element,
    v: gst_app::AppSrc,
    a: gst_app::AppSrc,
    /// pts (running time de `P`) del primer keyframe entregado: la salida arranca en un keyframe
    /// con su propia línea de tiempo.
    offset: Mutex<Option<gst::ClockTime>>,
    dropping: AtomicBool,
    drop_since: AtomicU64,
    pub dropped: AtomicU64,
    pub stalled: AtomicBool,
    /// Buffers que han llegado al sink (tras `flvmux`).
    pub delivered: AtomicU64,
    clock: gst::Clock,
    base: gst::ClockTime,
}

impl Output {
    /// Crea el pipeline sin arrancarlo. `location` lleva la key: se fija como propiedad y no
    /// aparece en ninguna descripción ni registro.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: &str,
        location: &str,
        vcaps: &gst::Caps,
        acaps: &gst::Caps,
        venc: VideoEncoding,
        aenc: AudioEncoding,
        clock: gst::Clock,
        base: gst::ClockTime,
    ) -> Result<Arc<Output>, String> {
        let desc = "flvmux name=mux streamable=true ! \
                    rtmp2sink name=dsink async-connect=true timeout=5 sync=false \
                    appsrc name=v format=time ! h264parse ! mux. \
                    appsrc name=a format=time ! aacparse ! mux.";
        let pipeline = gst::parse::launch(desc)
            .map_err(|e| format!("pipeline de salida: {e}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "pipeline de salida: no es un pipeline".to_string())?;
        let dsink = pipeline.by_name("dsink").unwrap();
        dsink.set_property("location", location);
        let get = |n: &str| {
            pipeline
                .by_name(n)
                .unwrap()
                .downcast::<gst_app::AppSrc>()
                .unwrap()
        };
        let (v, a) = (get("v"), get("a"));
        v.set_caps(Some(vcaps));
        a.set_caps(Some(acaps));
        let out = Arc::new(Output {
            name: name.to_string(),
            venc,
            aenc,
            pipeline,
            dsink: dsink.clone(),
            v,
            a,
            offset: Mutex::new(None),
            dropping: AtomicBool::new(false),
            drop_since: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            stalled: AtomicBool::new(false),
            delivered: AtomicU64::new(0),
            clock,
            base,
        });
        if let Some(pad) = dsink.static_pad("sink") {
            let o = Arc::downgrade(&out);
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                if let Some(o) = o.upgrade() {
                    o.delivered.fetch_add(1, Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            });
        }
        Ok(out)
    }

    /// El servidor ha respondido al handshake RTMP (ver `destination::wait_connected`).
    pub fn connected(&self) -> bool {
        let stats = self.dsink.property::<gst::Structure>("stats");
        stats.get::<u64>("in-bytes-total").unwrap_or(0) > 0
    }

    /// Running time de `P` en ns.
    fn now(&self) -> u64 {
        self.clock
            .time()
            .nseconds()
            .saturating_sub(self.base.nseconds())
    }

    /// Copia del buffer con la línea de tiempo propia de la salida.
    fn rebased(buf: &gst::Buffer, off: gst::ClockTime) -> Option<gst::Buffer> {
        let pts = buf.pts()?;
        if pts < off {
            return None;
        }
        let mut b = buf.copy();
        let m = b.get_mut().unwrap();
        m.set_pts(pts - off);
        m.set_dts(buf.dts().map(|d| d.saturating_sub(off)));
        Some(b)
    }

    pub fn push_video(&self, buf: &gst::Buffer, keyframe: bool) {
        let mut off = self.offset.lock().unwrap();
        if off.is_none() {
            if !keyframe {
                return;
            }
            *off = buf.pts();
        }
        let level = self.v.property::<u64>("current-level-time");
        let now = self.now();
        if self.dropping.load(Ordering::Relaxed) {
            let since = self.drop_since.load(Ordering::Relaxed);
            if now.saturating_sub(since) > STALL_NS {
                self.stalled.store(true, Ordering::Relaxed);
            }
            if keyframe && level < QUEUE_MAX_NS / 2 {
                self.dropping.store(false, Ordering::Relaxed);
                log(format!(
                    "«{}»: el vídeo se reanuda en un keyframe tras {:.1} s de descarte",
                    self.name,
                    now.saturating_sub(since) as f64 / 1e9
                ));
            } else {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
        } else if level > QUEUE_MAX_NS {
            self.dropping.store(true, Ordering::Relaxed);
            self.drop_since.store(now, Ordering::Relaxed);
            self.dropped.fetch_add(1, Ordering::Relaxed);
            log(format!(
                "«{}»: cola de vídeo en {:.0} ms: se descarta hasta el siguiente keyframe",
                self.name,
                level as f64 / 1e6
            ));
            return;
        }
        if let Some(b) = Self::rebased(buf, off.unwrap()) {
            let _ = self.v.push_buffer(b);
        }
    }

    pub fn push_audio(&self, buf: &gst::Buffer) {
        let off = *self.offset.lock().unwrap();
        if let Some(b) = off.and_then(|o| Self::rebased(buf, o)) {
            let _ = self.a.push_buffer(b);
        }
    }
}
