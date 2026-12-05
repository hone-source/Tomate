//! Fuentes web: enlace de medios con el browser-host (sección 7). El motor declara las vistas que
//! quiere y recibe frames (DMA-BUF o memfd, por `SCM_RIGHTS`) y audio PCM. El hilo lector empuja
//! los buffers directamente a los `appsrc` de `P`, sin pasar por el hilo de control; los cambios de
//! estado de las vistas y el cierre del enlace sí van al hilo de control como eventos.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, IntoRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::thread;

use gstreamer as gst;
use gstreamer_allocators as gst_alloc;
use gstreamer_allocators::prelude::{DmaBufAllocatorExtManual, FdAllocatorExtManual};
use gstreamer_video as gst_video;
use tomate_protocol::PROTOCOL_VERSION;
use tomate_protocol::browser::{
    AudioPacket, BrowserToEngine, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, EngineToBrowser, Frame,
    FrameMode, ViewSpec,
};
use tomate_protocol::engine::Id;
use tomate_protocol::wire::{self, Receiver, Sender};

use crate::ctx::{Ctx, Event, log};
use crate::sources::Link;

/// Diferencia entre el reloj de las muestras y la hora de llegada a partir de la cual el audio
/// se vuelve a anclar (con `DISCONT`).
const AUDIO_RESYNC_NS: i64 = 50_000_000;
const AUDIO_LOG_EVERY_NS: u64 = 10_000_000_000;

/// Fuentes web en marcha, por id, para el hilo lector del enlace.
pub(crate) type WebRegistry = Mutex<HashMap<Id, Arc<WebFeed>>>;

/// Destino en `P` de los frames y el audio de una vista.
pub(crate) struct WebFeed {
    id: Id,
    video: Arc<Link>,
    audio: Arc<Link>,
    base_time: gst::ClockTime,
    clock: Mutex<AudioClock>,
    /// *Caps* del último frame: se reutilizan mientras el formato no cambie. Además de ahorrar
    /// construirlas en cada frame, `Link::push` las compara por puntero antes que por contenido.
    video_caps: Mutex<Option<(FrameFormat, gst::Caps)>>,
}

/// Lo que determina las *caps* de un frame.
#[derive(Clone, Copy, PartialEq)]
struct FrameFormat {
    mode: FrameMode,
    drm_format: u32,
    modifier: u64,
    width: u32,
    height: u32,
}

impl FrameFormat {
    fn of(f: &Frame) -> FrameFormat {
        FrameFormat {
            mode: f.mode,
            drm_format: f.drm_format,
            modifier: f.modifier,
            width: f.width,
            height: f.height,
        }
    }

    fn caps(&self) -> gst::Caps {
        let (width, height) = (self.width as i32, self.height as i32);
        let framerate = gst::Fraction::new(0, 1);
        match self.mode {
            FrameMode::DmaBuf => {
                let fourcc = String::from_utf8_lossy(&self.drm_format.to_le_bytes()).into_owned();
                gst::Caps::builder("video/x-raw")
                    .features(["memory:DMABuf"])
                    .field("format", "DMA_DRM")
                    .field("drm-format", format!("{fourcc}:{:#018x}", self.modifier))
                    .field("width", width)
                    .field("height", height)
                    .field("framerate", framerate)
                    .build()
            }
            FrameMode::Shm => gst::Caps::builder("video/x-raw")
                .field("format", "BGRA")
                .field("width", width)
                .field("height", height)
                .field("framerate", framerate)
                .build(),
        }
    }
}

/// Allocators del hilo lector, creados una vez en vez de en cada frame.
struct Allocators {
    dmabuf: gst_alloc::DmaBufAllocator,
    fd: gst_alloc::FdAllocator,
}

/// Timestamps continuos del audio: se anclan a la hora de llegada del primer paquete y avanzan
/// por recuento de muestras.
#[derive(Default)]
struct AudioClock {
    anchor_rt: Option<u64>,
    samples: u64,
    rate: u32,
    last_log_ns: u64,
    /// *Caps* de los paquetes a `rate`, con su número de canales.
    caps: Option<(usize, gst::Caps)>,
}

impl AudioClock {
    fn caps(&mut self, channels: usize) -> gst::Caps {
        match &self.caps {
            Some((ch, caps)) if *ch == channels => caps.clone(),
            _ => {
                let caps = gst::Caps::builder("audio/x-raw")
                    .field("format", "F32LE")
                    .field("rate", self.rate as i32)
                    .field("channels", channels as i32)
                    .field("layout", "interleaved")
                    .build();
                self.caps = Some((channels, caps.clone()));
                caps
            }
        }
    }
}

impl WebFeed {
    pub fn register(
        ctx: &Ctx,
        id: &Id,
        base_time: gst::ClockTime,
        video: Arc<Link>,
        audio: Arc<Link>,
    ) -> Arc<WebFeed> {
        let feed = Arc::new(WebFeed {
            id: id.clone(),
            video,
            audio,
            base_time,
            clock: Mutex::default(),
            video_caps: Mutex::default(),
        });
        ctx.web.lock().unwrap().insert(id.clone(), feed.clone());
        feed
    }

    pub fn unregister(&self, ctx: &Ctx) {
        let mut web = ctx.web.lock().unwrap();
        if web.get(&self.id).is_some_and(|f| std::ptr::eq(&**f, self)) {
            web.remove(&self.id);
        }
    }

    /// Sin enlace con el browser-host: no puede quedar ningún pad mudo.
    pub fn detach(&self) {
        self.video.unlink();
        self.audio.unlink();
        *self.clock.lock().unwrap() = AudioClock::default();
    }

    fn on_frame(&self, alloc: &Allocators, f: Frame, fd: OwnedFd) {
        if !self.video.wants_buffers() {
            return;
        }
        let Some(rt) = f.capture_ns.checked_sub(self.base_time.nseconds()) else {
            return;
        };
        match into_buffer(alloc, &f, fd) {
            Ok(mut buf) => {
                buf.get_mut()
                    .unwrap()
                    .set_pts(gst::ClockTime::from_nseconds(rt));
                let caps = self.frame_caps(&f);
                self.video.push(buf, &caps);
            }
            Err(e) => log(format!("frame de «{}»: {e}", self.id)),
        }
    }

    fn frame_caps(&self, f: &Frame) -> gst::Caps {
        let format = FrameFormat::of(f);
        let mut cached = self.video_caps.lock().unwrap();
        match &*cached {
            Some((k, caps)) if *k == format => caps.clone(),
            _ => {
                let caps = format.caps();
                *cached = Some((format, caps.clone()));
                caps
            }
        }
    }

    fn on_audio(&self, p: AudioPacket) {
        let channels = p.channels.max(1) as usize;
        let frames = (p.samples.len() / (4 * channels)) as u64;
        if frames == 0 || p.rate == 0 {
            return;
        }
        let Some(arrival_rt) = p.capture_ns.checked_sub(self.base_time.nseconds()) else {
            return;
        };
        let (pts, discont, caps) = {
            let mut c = self.clock.lock().unwrap();
            if c.rate != p.rate {
                *c = AudioClock {
                    rate: p.rate,
                    ..AudioClock::default()
                };
            }
            let mut discont = false;
            let pts = match c.anchor_rt {
                Some(anchor) => {
                    let pts = anchor + c.samples * 1_000_000_000 / c.rate as u64;
                    let drift = arrival_rt as i64 - pts as i64;
                    if p.capture_ns.saturating_sub(c.last_log_ns) > AUDIO_LOG_EVERY_NS {
                        c.last_log_ns = p.capture_ns;
                        log(format!(
                            "audio web «{}»: llegada − reloj de muestras {:+.1} ms; pts de CEF − \
                             monotónico {:+} ms",
                            self.id,
                            drift as f64 / 1e6,
                            p.cef_pts_ms - (p.capture_ns / 1_000_000) as i64
                        ));
                    }
                    if drift.abs() > AUDIO_RESYNC_NS {
                        log(format!(
                            "audio web «{}»: se vuelve a anclar ({:+.1} ms)",
                            self.id,
                            drift as f64 / 1e6
                        ));
                        c.anchor_rt = Some(arrival_rt);
                        c.samples = 0;
                        discont = true;
                        arrival_rt
                    } else {
                        pts
                    }
                }
                None => {
                    c.anchor_rt = Some(arrival_rt);
                    c.samples = 0;
                    c.last_log_ns = p.capture_ns;
                    discont = true;
                    arrival_rt
                }
            };
            c.samples += frames;
            (pts, discont, c.caps(channels))
        };
        let mut buf = gst::Buffer::from_mut_slice(p.samples);
        {
            let b = buf.get_mut().unwrap();
            b.set_pts(gst::ClockTime::from_nseconds(pts));
            b.set_duration(gst::ClockTime::from_nseconds(
                frames * 1_000_000_000 / p.rate as u64,
            ));
            if discont {
                b.set_flags(gst::BufferFlags::DISCONT);
            }
        }
        self.audio.push(buf, &caps);
    }

    fn on_audio_stopped(&self) {
        // El pad del mezclador solo existe mientras la página emite audio.
        self.audio.unlink();
        *self.clock.lock().unwrap() = AudioClock::default();
    }
}

/// Envuelve el descriptor recibido en un `GstBuffer` sin copiar los píxeles: DMA-BUF como memoria
/// `DmaBuf` (la copia a una superficie propia la hace `vapostproc` en `P`) y memfd como memoria
/// `Fd` mapeable. Medido en el spike 2 (`docs/spikes/02-motor-gstreamer.md`).
fn into_buffer(alloc: &Allocators, f: &Frame, fd: OwnedFd) -> Result<gst::Buffer, String> {
    let size = if f.size > 0 {
        f.size as usize
    } else {
        rustix::fs::seek(fd.as_fd(), rustix::fs::SeekFrom::End(0)).unwrap_or(0) as usize
    };
    if size == 0 || f.width == 0 || f.height == 0 {
        return Err("frame vacío".into());
    }
    // El memfd siempre es BGRA; el DMA-BUF, el formato que indica el browser-host.
    let format = match (f.mode, f.drm_format) {
        (FrameMode::Shm, _) | (FrameMode::DmaBuf, DRM_FORMAT_ARGB8888) => {
            gst_video::VideoFormat::Bgra
        }
        (FrameMode::DmaBuf, DRM_FORMAT_ABGR8888) => gst_video::VideoFormat::Rgba,
        (FrameMode::DmaBuf, other) => {
            return Err(format!("formato DRM {other:#010x} no soportado"));
        }
    };
    // El descriptor sigue siendo de `fd` hasta que la memoria lo acepta: si el alloc falla,
    // GStreamer no lo cierra y se cierra al soltar `fd`.
    let raw = fd.as_raw_fd();
    // SAFETY: `raw` es un descriptor abierto y propio; con éxito, pasa a ser propiedad de la
    // memoria (que lo cierra al liberarse) y `fd` lo suelta sin cerrarlo.
    let mem = match f.mode {
        FrameMode::DmaBuf => {
            unsafe { alloc.dmabuf.alloc_dmabuf(raw, size) }.map_err(|e| format!("DMA-BUF: {e}"))?
        }
        FrameMode::Shm => unsafe { alloc.fd.alloc_fd(raw, size, gst_alloc::FdMemoryFlags::NONE) }
            .map_err(|e| format!("memfd: {e}"))?,
    };
    let _ = fd.into_raw_fd();
    let mut buf = gst::Buffer::new();
    {
        let b = buf.get_mut().unwrap();
        b.append_memory(mem);
        gst_video::VideoMeta::add_full(
            b,
            gst_video::VideoFrameFlags::empty(),
            format,
            f.width,
            f.height,
            &[f.offset as usize],
            &[f.stride as i32],
        )
        .map_err(|e| format!("VideoMeta: {e}"))?;
    }
    Ok(buf)
}

/// Enlace de medios del lado del motor.
pub(crate) struct BrowserLink {
    tx: Sender,
    sent: Option<Vec<ViewSpec>>,
}

impl BrowserLink {
    pub fn open(ctx: &Arc<Ctx>, fd: OwnedFd, generation: u64) -> Result<BrowserLink, String> {
        let (tx, rx) = wire::split(fd).map_err(|e| e.to_string())?;
        tx.send(&EngineToBrowser::Hello {
            version: PROTOCOL_VERSION.into(),
        })
        .map_err(|e| e.to_string())?;
        let c = ctx.clone();
        thread::Builder::new()
            .name(format!("lector-web-{generation}"))
            .spawn(move || read_loop(c, rx, generation))
            .map_err(|e| e.to_string())?;
        Ok(BrowserLink { tx, sent: None })
    }

    /// Envía las vistas deseadas si cambiaron desde el último envío.
    pub fn send_views(&mut self, views: Vec<ViewSpec>) {
        if self.sent.as_ref() == Some(&views) {
            return;
        }
        match self.tx.send(&EngineToBrowser::Views(views.clone())) {
            Ok(()) => self.sent = Some(views),
            Err(e) => log(format!("enviar vistas al browser-host: {e}")),
        }
    }

    pub fn reload(&self, view: Id) -> Result<(), String> {
        self.tx
            .send(&EngineToBrowser::Reload { view })
            .map_err(|e| e.to_string())
    }
}

fn read_loop(ctx: Arc<Ctx>, mut rx: Receiver, generation: u64) {
    let feed = |id: &Id| ctx.web.lock().unwrap().get(id).cloned();
    let alloc = Allocators {
        dmabuf: gst_alloc::DmaBufAllocator::new(),
        fd: gst_alloc::FdAllocator::new(),
    };
    let mut greeted = false;
    let reason = loop {
        match rx.recv::<BrowserToEngine>() {
            Ok(Some((BrowserToEngine::Hello { version }, _))) => {
                if version != PROTOCOL_VERSION {
                    break format!(
                        "versión del browser-host «{version}» distinta de «{PROTOCOL_VERSION}»"
                    );
                }
                greeted = true;
            }
            Ok(Some(_)) if !greeted => break "el browser-host no empezó con Hello".into(),
            Ok(Some((BrowserToEngine::Frame(f), fds))) => {
                if let (Some(fd), Some(w)) = (fds.into_iter().next(), feed(&f.view)) {
                    w.on_frame(&alloc, f, fd);
                }
            }
            Ok(Some((BrowserToEngine::Audio(p), _))) => {
                if let Some(w) = feed(&p.view) {
                    w.on_audio(p);
                }
            }
            Ok(Some((BrowserToEngine::AudioStopped { view }, _))) => {
                if let Some(w) = feed(&view) {
                    w.on_audio_stopped();
                }
            }
            Ok(Some((BrowserToEngine::ViewState { view, state }, _))) => {
                let _ = ctx.events.send(Event::WebState {
                    generation,
                    view,
                    state,
                });
            }
            Ok(None) => break "canal cerrado".into(),
            Err(e) => break e.to_string(),
        }
    };
    let _ = ctx.events.send(Event::BrowserClosed { generation, reason });
}
