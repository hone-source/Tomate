//! Elementos disponibles y elección de la ruta de vídeo (sección 5: el motor informa al arrancar
//! de los encoders disponibles).

use gstreamer as gst;
use gstreamer::prelude::*;
use tomate_protocol::engine::{Capabilities, VideoPath};

/// Propiedad de pad del `vacompositor` parcheado (`patches/gst-plugins-bad/`). El mismo parche
/// recorta al lienzo las fuentes que se salen de él: su presencia indica las dos cosas.
pub(crate) const PREMULTIPLIED_ALPHA: &str = "premultiplied-alpha";

/// Imprescindibles en cualquier ruta.
const COMMON: &[&str] = &[
    "appsrc",
    "appsink",
    "queue",
    "tee",
    "capsfilter",
    "videotestsrc",
    "audiotestsrc",
    "audiomixer",
    "audioconvert",
    "audioresample",
    "avenc_aac",
    "aacparse",
    "h264parse",
    "flvmux",
    "rtmp2sink",
    "pipewiresrc",
];
/// Ruta VA: el frame compuesto llega al encoder en memoria VA (spike 2, fase A).
const VA: &[&str] = &["vacompositor", "vapostproc", "vah264enc"];
/// Ruta de CPU: alternativa cuando no hay VA.
const SOFTWARE: &[&str] = &["compositor", "videoconvert", "videoscale", "x264enc"];
const ENCODERS: &[&str] = &["vah264enc", "x264enc", "nvh264enc", "vah265enc", "vaav1enc"];

fn has(name: &str) -> bool {
    gst::ElementFactory::find(name).is_some()
}

/// `TOMATE_VIDEO_PATH=software` fuerza la ruta de CPU (desarrollo).
pub(crate) fn probe() -> Capabilities {
    let mut missing: Vec<String> = COMMON
        .iter()
        .filter(|n| !has(n))
        .map(|n| n.to_string())
        .collect();
    let forced = std::env::var("TOMATE_VIDEO_PATH").ok();
    let va_ok = VA.iter().all(|n| has(n));
    let sw_ok = SOFTWARE.iter().all(|n| has(n));
    let path = match forced.as_deref() {
        Some("software") if sw_ok => Some(VideoPath::Software),
        Some("software") => None,
        _ if va_ok => Some(VideoPath::Va),
        _ if sw_ok => Some(VideoPath::Software),
        _ => None,
    };
    if path.is_none() {
        missing.extend(
            VA.iter()
                .chain(SOFTWARE)
                .filter(|n| !has(n))
                .map(|n| n.to_string()),
        );
    }
    let video_path = if missing.is_empty() { path } else { None };
    let web_alpha = match video_path {
        Some(VideoPath::Va) => va_premultiplied_alpha(),
        // `compositor` mezcla alfa directo; el browser-host lo despremultiplica en modo `Shm`.
        Some(VideoPath::Software) => true,
        None => false,
    };
    Capabilities {
        video_path,
        video_encoders: ENCODERS
            .iter()
            .filter(|n| has(n))
            .map(|n| n.to_string())
            .collect(),
        missing,
        web_alpha,
    }
}

/// `vacompositor` de GStreamer 1.28 solo pide al driver la mezcla con alfa por píxel si el pad
/// tiene `premultiplied-alpha`, que no existe sin el parche (hito 2).
fn va_premultiplied_alpha() -> bool {
    let Ok(comp) = gst::ElementFactory::make("vacompositor").build() else {
        return false;
    };
    comp.request_pad_simple("sink_%u")
        .is_some_and(|p| p.find_property(PREMULTIPLIED_ALPHA).is_some())
}
