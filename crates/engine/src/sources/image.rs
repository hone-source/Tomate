//! Fuente de imagen: PNG, JPEG o WebP fijos, o un GIF animado que se repite sin fin. GStreamer no
//! sirve para los GIF: `decodebin3` y `decodebin` los repiten sin fin con timestamps sin sentido y
//! `avdemux_gif` no admite seek (medido el 10 de diciembre de 2026), así que se decodifican con el
//! crate `image`. La imagen se decodifica entera en un hilo propio (el de control no espera) y ese
//! mismo hilo entrega el cuadro que toca a la frecuencia del lienzo: un pad sin datos haría esperar
//! al compositor su ventana de latencia en cada tick. Oculta, suelta su pad y no entrega nada.

use std::fs::File;
use std::io::BufReader;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use image::codecs::gif::GifDecoder;
use image::{AnimationDecoder, ImageFormat, ImageReader, RgbaImage};
use tomate_protocol::engine::{EngineToCore, Id, Rev, SourceKind, SourceSpec, VideoPath};

use super::Link;
use crate::ctx::{Ctx, Event, log};
use crate::production::Production;

/// Tope de memoria de los cuadros decodificados de una imagen.
const MAX_BYTES: usize = 512 << 20;

/// Los navegadores muestran 100 ms los cuadros de un GIF con un retardo de 10 ms o menos (muchos
/// GIF llevan 0): se hace igual para que se vean como en el navegador.
const MIN_DELAY: Duration = Duration::from_millis(10);
const DEFAULT_DELAY: Duration = Duration::from_millis(100);

pub(super) struct ImageFeed {
    stop: Arc<AtomicBool>,
}

struct Frame {
    buffer: gst::Buffer,
    /// Cuánto se muestra; en una imagen fija no cuenta.
    delay: Duration,
}

impl ImageFeed {
    pub fn start(
        ctx: &Arc<Ctx>,
        spec: &SourceSpec,
        prod: &Production,
        link: Arc<Link>,
    ) -> Result<ImageFeed, String> {
        let SourceKind::Image { path } = &spec.kind else {
            return Err("no es una fuente de imagen".into());
        };
        // Un archivo que no está se explica ya, sin esperar al hilo.
        std::fs::metadata(path).map_err(|e| format!("no se puede abrir la imagen: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let feed = Feeder {
            ctx: ctx.clone(),
            id: spec.id.clone(),
            rev: spec.rev,
            path: path.clone(),
            // En la ruta VA el `vacompositor` parcheado solo mezcla alfa premultiplicado; el
            // `compositor` de la ruta de CPU espera alfa directo.
            premultiply: prod.path == VideoPath::Va,
            fps: prod.canvas.fps.max(1),
            base_time: prod.base_time,
            link,
            stop: stop.clone(),
        };
        thread::Builder::new()
            .name(format!("imagen {}", spec.id))
            .spawn(move || feed.run())
            .map_err(|e| format!("hilo de la imagen: {e}"))?;
        Ok(ImageFeed { stop })
    }

    /// El hilo termina en su siguiente vuelta; no se le espera.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Feeder {
    ctx: Arc<Ctx>,
    id: Id,
    rev: Rev,
    path: String,
    premultiply: bool,
    fps: u32,
    base_time: gst::ClockTime,
    link: Arc<Link>,
    stop: Arc<AtomicBool>,
}

impl Feeder {
    fn run(self) {
        let t = Instant::now();
        let (frames, (width, height)) = match decode(&self.path, self.premultiply) {
            Ok(d) => d,
            Err(reason) => {
                let _ = self.ctx.events.send(Event::SourceFailed {
                    id: self.id.clone(),
                    rev: self.rev,
                    reason,
                });
                return;
            }
        };
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        log(format!(
            "fuente «{}»: imagen de {width}x{height}, {} cuadros, decodificada en {} ms",
            self.id,
            frames.len(),
            t.elapsed().as_millis()
        ));
        self.ctx.send(&EngineToCore::SourceSize {
            source: self.id.clone(),
            width,
            height,
        });
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "BGRA")
            .field("width", width as i32)
            .field("height", height as i32)
            .field("framerate", gst::Fraction::new(self.fps as i32, 1))
            .build();
        let cycle: Duration = frames.iter().map(|f| f.delay).sum();
        let period = Duration::from_secs(1) / self.fps;
        let start = Instant::now();
        let mut next = start;
        while !self.stop.load(Ordering::Relaxed) {
            if self.link.wants_buffers() {
                let frame = current(&frames, cycle, start.elapsed());
                let now = self.ctx.clock.time();
                if let Some(pts) = now.checked_sub(self.base_time) {
                    let mut buf = frame.buffer.copy();
                    buf.make_mut().set_pts(pts);
                    self.link.push(buf, &caps);
                }
            }
            next += period;
            let now = Instant::now();
            match next.checked_duration_since(now) {
                Some(wait) => thread::sleep(wait),
                // Atrasado (el sistema se paró un rato): se sigue desde ahora, sin ráfagas.
                None => next = now,
            }
        }
    }
}

/// Cuadro que toca a los `elapsed` de empezar, repitiendo la animación.
fn current(frames: &[Frame], cycle: Duration, elapsed: Duration) -> &Frame {
    if frames.len() == 1 || cycle.is_zero() {
        return &frames[0];
    }
    let mut t = Duration::from_nanos((elapsed.as_nanos() % cycle.as_nanos()) as u64);
    for f in frames {
        if t < f.delay {
            return f;
        }
        t -= f.delay;
    }
    frames.last().unwrap()
}

/// Decodifica la imagen a cuadros BGRA, con el alfa premultiplicado si se pide.
fn decode(path: &str, premultiply: bool) -> Result<(Vec<Frame>, (u32, u32)), String> {
    let err = |e: &dyn std::fmt::Display| format!("no se puede leer la imagen: {e}");
    let reader = ImageReader::open(path)
        .map_err(|e| err(&e))?
        .with_guessed_format()
        .map_err(|e| err(&e))?;
    let mut images = Vec::new();
    if reader.format() == Some(ImageFormat::Gif) {
        let file = BufReader::new(File::open(path).map_err(|e| err(&e))?);
        let decoder = GifDecoder::new(file).map_err(|e| err(&e))?;
        let mut bytes = 0;
        for frame in decoder.into_frames() {
            let frame = frame.map_err(|e| err(&e))?;
            let (num, den) = frame.delay().numer_denom_ms();
            let delay = Duration::from_micros(u64::from(num) * 1000 / u64::from(den.max(1)));
            let delay = if delay <= MIN_DELAY {
                DEFAULT_DELAY
            } else {
                delay
            };
            let image = frame.into_buffer();
            bytes += image.as_raw().len();
            if bytes > MAX_BYTES {
                return Err(format!(
                    "el GIF ocupa más de {} MB decodificado",
                    MAX_BYTES >> 20
                ));
            }
            images.push((image, delay));
        }
    } else {
        let image = reader.decode().map_err(|e| err(&e))?.into_rgba8();
        images.push((image, DEFAULT_DELAY));
    }
    let Some((first, _)) = images.first() else {
        return Err("la imagen no tiene ningún cuadro".into());
    };
    let size = first.dimensions();
    let frames = images
        .into_iter()
        .map(|(image, delay)| Frame {
            buffer: into_buffer(image, premultiply),
            delay,
        })
        .collect();
    Ok((frames, size))
}

/// Pasa el cuadro a BGRA, el formato de las fuentes web: con RGBA en memoria del sistema, el
/// `vacompositor` tomaba mal el alfa (las zonas negras de un JPEG opaco salían transparentes,
/// medido el 10 de diciembre de 2026).
fn into_buffer(image: RgbaImage, premultiply: bool) -> gst::Buffer {
    let mut data = image.into_raw();
    for px in data.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        let a = u16::from(px[3]);
        if premultiply && a < 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    gst::Buffer::from_mut_slice(data)
}
