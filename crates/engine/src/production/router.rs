//! Reparto de los paquetes ya codificados de `P` entre las salidas de los destinos.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use tomate_protocol::engine::{AudioEncoding, VideoEncoding};

use crate::destinations::output::Output;

/// Reparte los paquetes codificados de `P` entre las salidas registradas.
#[derive(Default)]
pub(crate) struct Router {
    vcaps: Mutex<HashMap<VideoEncoding, gst::Caps>>,
    acaps: Mutex<HashMap<AudioEncoding, gst::Caps>>,
    outputs: Mutex<Vec<Arc<Output>>>,
}

impl Router {
    /// *Caps* de las dos codificaciones, cuando ya han salido paquetes de ambas.
    pub fn caps(&self, v: &VideoEncoding, a: &AudioEncoding) -> Option<(gst::Caps, gst::Caps)> {
        let vc = self.vcaps.lock().unwrap().get(v).cloned()?;
        let ac = self.acaps.lock().unwrap().get(a).cloned()?;
        Some((vc, ac))
    }

    pub fn register(&self, out: Arc<Output>) {
        self.outputs.lock().unwrap().push(out);
    }

    pub fn deregister(&self, out: &Output) {
        self.outputs
            .lock()
            .unwrap()
            .retain(|o| !std::ptr::eq(o.as_ref(), out));
    }

    /// Olvida las *caps* de una codificación cuya rama se ha retirado.
    pub(super) fn forget_video(&self, key: &VideoEncoding) {
        self.vcaps.lock().unwrap().remove(key);
    }

    pub(super) fn forget_audio(&self, key: &AudioEncoding) {
        self.acaps.lock().unwrap().remove(key);
    }

    pub(super) fn on_video(&self, key: &VideoEncoding, sample: &gst::Sample) {
        let Some(buf) = running_time_buffer(sample) else {
            return;
        };
        if let Some(c) = sample.caps() {
            update_caps(&self.vcaps, key, c);
        }
        let keyframe = !buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
        for o in self.outputs.lock().unwrap().iter() {
            if &o.venc == key {
                o.push_video(&buf, keyframe);
            }
        }
    }

    pub(super) fn on_audio(&self, key: &AudioEncoding, sample: &gst::Sample) {
        let Some(buf) = running_time_buffer(sample) else {
            return;
        };
        if let Some(c) = sample.caps() {
            update_caps(&self.acaps, key, c);
        }
        for o in self.outputs.lock().unwrap().iter() {
            if &o.aenc == key {
                o.push_audio(&buf);
            }
        }
    }
}

/// Guarda las *caps* de una codificación solo si faltan o han cambiado: se llama con cada paquete.
fn update_caps<K: Eq + std::hash::Hash + Clone>(
    map: &Mutex<HashMap<K, gst::Caps>>,
    key: &K,
    caps: &gst::CapsRef,
) {
    let mut map = map.lock().unwrap();
    if map.get(key).is_none_or(|c| c.as_ref() != caps) {
        map.insert(key.clone(), caps.to_owned());
    }
}

/// Copia (sin copiar los datos) del buffer con pts y dts pasados a running time de `P`. Así se
/// quita el desplazamiento que añaden los encoders de vídeo para que el dts nunca sea negativo
/// (spike 2, hallazgo 1): el encoder lo refleja en su segmento.
fn running_time_buffer(sample: &gst::Sample) -> Option<gst::Buffer> {
    let buf = sample.buffer()?;
    let seg = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    let pts = seg.to_running_time(buf.pts()?)?;
    let dts = buf
        .dts()
        .and_then(|d| seg.to_running_time(d))
        .unwrap_or(pts);
    let mut out = buf.copy();
    {
        let m = out.get_mut().unwrap();
        m.set_pts(pts);
        m.set_dts(dts);
    }
    Some(out)
}
