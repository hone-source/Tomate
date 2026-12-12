//! Audio de una vista para el motor: PCM f32 little-endian entrelazado, en el formato de su
//! mezclador (`AUDIO_CAPS`).

use std::sync::atomic::Ordering;

use tomate_protocol::browser::AudioPacket;

use crate::views::ViewShared;

/// Frecuencia que se pide a CEF.
pub const RATE: u32 = 48_000;
/// Canales que se suponen hasta que CEF anuncia los del stream.
pub const CHANNELS: u32 = 2;
/// Muestras por canal de cada paquete: 10 ms.
pub const FRAMES_PER_BUFFER: u32 = 480;

/// Paquete de audio con los planos de CEF (uno por canal) entrelazados. `None` si no hay muestras.
///
/// # Safety
///
/// Con `frames > 0` y `data` no nulo, `data` apunta a tantos punteros como canales anunció el
/// stream de la vista (`ViewShared::audio_channels`), y cada uno es nulo o apunta a `frames`
/// muestras; todo válido durante la llamada.
pub unsafe fn packet(
    view: &ViewShared,
    data: *const *const f32,
    frames: i32,
    pts_ms: i64,
    capture_ns: u64,
) -> Option<AudioPacket> {
    if data.is_null() || frames <= 0 {
        return None;
    }
    let channels = view.audio_channels.load(Ordering::Relaxed) as usize;
    let frames = frames as usize;
    let mut samples = Vec::with_capacity(frames * channels * 4);
    for f in 0..frames {
        for c in 0..channels {
            // SAFETY: lo garantiza el llamante (ver arriba).
            let s = unsafe {
                let plane = *data.add(c);
                if plane.is_null() { 0.0 } else { *plane.add(f) }
            };
            samples.extend_from_slice(&s.to_le_bytes());
        }
    }
    Some(AudioPacket {
        view: view.id.clone(),
        capture_ns,
        cef_pts_ms: pts_ms,
        rate: view.audio_rate.load(Ordering::Relaxed),
        channels: channels as u32,
        samples,
    })
}
