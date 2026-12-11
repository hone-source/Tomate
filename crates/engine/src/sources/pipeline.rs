//! Pipelines propios de las fuentes de GStreamer (prueba, pantalla, captura de audio y audio de
//! aplicación), que entregan sus buffers por un `appsink`.

use std::os::fd::{AsRawFd, OwnedFd};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use tomate_protocol::engine::SourceKind;

use crate::production::AUDIO_CAPS;

const APPSINK: &str = "appsink name=sink sync=false max-buffers=3 drop=true";

pub(super) fn build_pipeline(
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
        SourceKind::Browser { .. } | SourceKind::MediaFile { .. } | SourceKind::Image { .. } => {
            unreachable!("las fuentes web, de vídeo y de imagen tienen su propio módulo")
        }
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
        SourceKind::AppAudio { .. }
        | SourceKind::Browser { .. }
        | SourceKind::MediaFile { .. }
        | SourceKind::Image { .. } => {}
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
