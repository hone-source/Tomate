//! Recorte de las pantallas a su zona válida (sección 5).
//!
//! El stream de una ventana tiene caps fijas (el tamaño del monitor) y la zona válida va en un
//! `VideoCropMeta` por buffer, que cambia al redimensionarla sin renegociar caps. El compositor
//! ignora ese recorte y pintaría el buffer entero, con una franja negra. Cada frame se recorta sin
//! copia: un buffer con la misma memoria y un `VideoMeta` con el desplazamiento y el stride del
//! original. En un formato con alfa (las ventanas llegan en BGRA) el recorte se ciñe además a la
//! parte opaca, porque la zona del meta incluye la sombra de las ventanas con decoración propia,
//! que la ruta VA pinta en negro.
//!
//! Cada tamaño de recorte son caps nuevas y un pad nuevo en el compositor. Al maximizar una
//! ventana, la animación da un tamaño distinto en cada frame: un tamaño nuevo solo se adopta
//! cuando lleva [`SETTLE`] sin cambiar y, mientras tanto, se recorta con el anterior en la
//! posición nueva.

use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer_video::{VideoCropMeta, VideoFrameFlags, VideoInfo, VideoMeta};

/// Lo que un tamaño de recorte nuevo tiene que durar para adoptarlo.
const SETTLE: Duration = Duration::from_millis(150);
/// Alfa a partir del cual un píxel cuenta como parte opaca de la ventana.
const OPAQUE: u8 = 0xF0;

/// Recorte de una fuente de pantalla, con el tamaño en uso.
#[derive(Default)]
pub(super) struct Crop {
    /// Caps de entrada y lo que se deduce de ellas.
    input: Option<Input>,
    /// Tamaño en uso y caps con que sale.
    adopted: Option<((u32, u32), gst::Caps)>,
    /// Tamaño medido distinto del adoptado y desde cuándo no cambia.
    candidate: Option<((u32, u32), Instant)>,
}

struct Input {
    caps: gst::Caps,
    info: VideoInfo,
    /// Bytes por píxel.
    pixel: usize,
    /// Posición del alfa dentro del píxel, si el formato lo tiene.
    alpha: Option<usize>,
}

/// Frame recortado.
pub(super) struct Cropped {
    pub buffer: gst::Buffer,
    pub caps: gst::Caps,
    /// Tamaño que se acaba de adoptar (el primer frame o un cambio ya asentado).
    pub adopted: Option<(u32, u32)>,
}

/// Zona de un frame: x, y, ancho y alto.
type Region = (u32, u32, u32, u32);

impl Crop {
    /// Recorta un frame a su zona válida. `None` si el formato no es de un solo plano empaquetado:
    /// el frame sigue tal cual.
    pub fn apply(&mut self, buf: &gst::BufferRef, caps: &gst::CapsRef) -> Option<Cropped> {
        if self.input.as_ref().is_none_or(|i| i.caps.as_ref() != caps) {
            self.input = Input::new(caps);
            // Las caps que salen se derivan de las de entrada.
            if let (Some(input), Some((size, out))) = (&self.input, &mut self.adopted) {
                *out = input.output_caps(*size);
            }
        }
        let input = self.input.as_ref()?;
        let (full_w, full_h) = (input.info.width(), input.info.height());
        // `pipewiresrc` puede traer su propio `VideoMeta` (stride con relleno).
        let (offset, stride) = match buf.meta::<VideoMeta>() {
            Some(m) => (*m.offset().first()?, *m.stride().first()?),
            None => (input.info.offset()[0], input.info.stride()[0]),
        };
        let stride_bytes = usize::try_from(stride).ok()?;

        let mut region = buf
            .meta::<VideoCropMeta>()
            .map(|m| clamp(m.rect(), full_w, full_h))
            .unwrap_or((0, 0, full_w, full_h));
        if let Some(ao) = input.alpha
            && let Ok(map) = buf.map_readable()
        {
            region = opaque(&map, offset, stride_bytes, input.pixel, ao, region);
        }

        let measured = (region.2, region.3);
        let adopted = match &self.adopted {
            None => Some(measured),
            Some((size, _)) if *size == measured => {
                self.candidate = None;
                None
            }
            Some(_) => match self.candidate {
                Some((size, since)) if size == measured && since.elapsed() >= SETTLE => {
                    Some(measured)
                }
                Some((size, _)) if size == measured => None,
                _ => {
                    self.candidate = Some((measured, Instant::now()));
                    None
                }
            },
        };
        if let Some(size) = adopted {
            self.adopted = Some((size, input.output_caps(size)));
            self.candidate = None;
        }
        let ((w, h), out_caps) = self.adopted.clone()?;
        // Mientras el tamaño nuevo no se asienta, el anterior en la posición nueva, sin salirse.
        let (w, h) = (w.min(full_w), h.min(full_h));
        let x = region.0.min(full_w - w);
        let y = region.1.min(full_h - h);
        if (x, y, w, h) == (0, 0, full_w, full_h) {
            // Un monitor: la zona válida es el frame entero y el buffer sigue tal cual.
            return Some(Cropped {
                buffer: buf.to_owned(),
                caps: input.caps.clone(),
                adopted,
            });
        }

        let mut out = buf
            .copy_region(
                gst::BufferCopyFlags::FLAGS
                    | gst::BufferCopyFlags::TIMESTAMPS
                    | gst::BufferCopyFlags::MEMORY,
                ..,
            )
            .ok()?;
        let start = offset + y as usize * stride_bytes + x as usize * input.pixel;
        VideoMeta::add_full(
            out.get_mut()?,
            VideoFrameFlags::empty(),
            input.info.format(),
            w,
            h,
            &[start],
            &[stride],
        )
        .ok()?;
        Some(Cropped {
            buffer: out,
            caps: out_caps,
            adopted,
        })
    }
}

impl Input {
    fn new(caps: &gst::CapsRef) -> Option<Input> {
        let info = VideoInfo::from_caps(caps).ok()?;
        let finfo = info.format_info();
        if finfo.n_planes() != 1 || info.is_interlaced() {
            return None;
        }
        let pixel = usize::try_from(*finfo.pixel_stride().first()?).ok()?;
        // Solo alfa de 8 bits en un byte propio (BGRA, RGBA, ARGB, ABGR).
        let alpha = (finfo.has_alpha() && finfo.bits() == 8 && pixel == 4)
            .then(|| finfo.poffset().get(3).map(|&o| o as usize))
            .flatten();
        Some(Input {
            caps: caps.to_owned(),
            info,
            pixel,
            alpha,
        })
    }

    fn output_caps(&self, (w, h): (u32, u32)) -> gst::Caps {
        let mut caps = self.caps.clone();
        {
            let caps = caps.make_mut();
            caps.set("width", w as i32);
            caps.set("height", h as i32);
        }
        caps
    }
}

/// Recorte del meta dentro del frame.
fn clamp((x, y, w, h): Region, full_w: u32, full_h: u32) -> Region {
    let x = x.min(full_w.saturating_sub(1));
    let y = y.min(full_h.saturating_sub(1));
    let w = w.clamp(1, full_w - x);
    let h = h.clamp(1, full_h - y);
    (x, y, w, h)
}

/// Parte opaca de `r`: el primer píxel con alfa ≥ [`OPAQUE`] desde cada borde, en tres filas y
/// tres columnas lejos de las esquinas (las esquinas redondeadas son transparentes). Sin ningún
/// píxel opaco, `r` tal cual.
fn opaque(data: &[u8], offset: usize, stride: usize, pixel: usize, ao: usize, r: Region) -> Region {
    let (x, y, w, h) = r;
    let solid = |px: u32, py: u32| {
        data.get(offset + py as usize * stride + px as usize * pixel + ao)
            .is_some_and(|&a| a >= OPAQUE)
    };
    let rows = [y + h / 4, y + h / 2, y + 3 * h / 4];
    let cols = [x + w / 4, x + w / 2, x + 3 * w / 4];
    let left = rows
        .iter()
        .filter_map(|&py| (x..x + w).find(|&px| solid(px, py)))
        .min();
    let right = rows
        .iter()
        .filter_map(|&py| (x..x + w).rev().find(|&px| solid(px, py)))
        .max();
    let top = cols
        .iter()
        .filter_map(|&px| (y..y + h).find(|&py| solid(px, py)))
        .min();
    let bottom = cols
        .iter()
        .filter_map(|&px| (y..y + h).rev().find(|&py| solid(px, py)))
        .max();
    match (left, right, top, bottom) {
        (Some(l), Some(rt), Some(t), Some(b)) if rt >= l && b >= t => (l, t, rt - l + 1, b - t + 1),
        _ => r,
    }
}
