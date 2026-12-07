//! Niveles de audio (sección 6). Cada fuente de audio lleva un elemento `level` en su cadena de
//! `P`, antes del volumen de su pad en el mezclador; la mezcla del programa lleva otro tras el
//! mezclador. Sus mensajes se recogen en el *sync handler* del bus de `P` y un hilo propio los
//! envía al núcleo cada [`LEVEL_INTERVAL_MS`], sin pasar por el hilo de control.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use tomate_protocol::engine::{
    AudioLevel, EngineToCore, Id, LEVEL_FLOOR_DB, LEVEL_INTERVAL_MS, Levels,
};

use super::{SourceOwners, source_prefix};
use crate::ctx::{Ctx, log};

/// Nombre del `level` de la mezcla del programa en `P`.
pub(crate) const PROGRAM_LEVEL: &str = "salida";

/// Crea un elemento `level` con el intervalo del protocolo.
pub(crate) fn make_level(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make("level")
        .name(name)
        .property("interval", LEVEL_INTERVAL_MS * 1_000_000)
        .property("post-messages", true)
        .build()
        .map_err(|e| format!("level: {e}"))
}

/// Últimos niveles recibidos, pendientes de enviar.
#[derive(Default)]
pub(crate) struct LevelBus {
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    program: Option<AudioLevel>,
    sources: HashMap<Id, AudioLevel>,
}

impl LevelBus {
    /// Arranca el hilo que envía los niveles al núcleo. Termina cuando se suelta el `LevelBus`
    /// (al destruir `P`).
    pub fn start(ctx: Arc<Ctx>, generation: u64) -> Arc<LevelBus> {
        let bus = Arc::new(LevelBus::default());
        let weak = Arc::downgrade(&bus);
        let spawned = thread::Builder::new()
            .name(format!("niveles-{generation}"))
            .spawn(move || {
                let interval = Duration::from_millis(LEVEL_INTERVAL_MS);
                loop {
                    thread::sleep(interval);
                    let Some(bus) = weak.upgrade() else { break };
                    let levels = bus.take();
                    drop(bus);
                    if levels.program.is_some() || !levels.sources.is_empty() {
                        ctx.send(&EngineToCore::Levels(levels));
                    }
                }
            });
        if let Err(e) = spawned {
            log(format!(
                "sin niveles de audio: no se pudo lanzar el hilo: {e}"
            ));
        }
        bus
    }

    /// Recoge un mensaje del bus de `P` si es de un `level`. Devuelve si lo era.
    pub fn on_message(bus: &Weak<LevelBus>, msg: &gst::Message, owners: &SourceOwners) -> bool {
        let gst::MessageView::Element(e) = msg.view() else {
            return false;
        };
        let Some(s) = e.structure().filter(|s| s.name() == "level") else {
            return false;
        };
        let (Some(bus), Some(src)) = (bus.upgrade(), msg.src()) else {
            return true;
        };
        let level = AudioLevel {
            peak_db: channels(s, "peak"),
            rms_db: channels(s, "rms"),
        };
        let name = src.name();
        let mut p = bus.pending.lock().unwrap();
        if name == PROGRAM_LEVEL {
            match &mut p.program {
                Some(old) => merge(old, level),
                slot => *slot = Some(level),
            }
        } else if let Some((id, _)) = owners.lock().unwrap().get(source_prefix(&name)) {
            match p.sources.get_mut(id) {
                Some(old) => merge(old, level),
                None => {
                    p.sources.insert(id.clone(), level);
                }
            }
        }
        true
    }

    fn take(&self) -> Levels {
        let p = std::mem::take(&mut *self.pending.lock().unwrap());
        let mut sources: Vec<_> = p.sources.into_iter().collect();
        sources.sort_by(|a, b| a.0.cmp(&b.0));
        Levels {
            program: p.program,
            sources,
        }
    }
}

/// Si en un mismo envío llegan dos medidas de la misma fuente, se conserva el pico mayor y el RMS
/// más reciente.
fn merge(old: &mut AudioLevel, new: AudioLevel) {
    if old.peak_db.len() == new.peak_db.len() {
        for (o, n) in old.peak_db.iter_mut().zip(&new.peak_db) {
            *o = o.max(*n);
        }
        old.rms_db = new.rms_db;
    } else {
        *old = new;
    }
}

/// Valores por canal de un campo del mensaje de `level` (un `GValueArray` de `f64` en
/// GStreamer 1.28), limitados a [`LEVEL_FLOOR_DB`].
fn channels(s: &gst::StructureRef, field: &str) -> Vec<f32> {
    s.get::<glib::ValueArray>(field)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.get::<f64>().ok())
                .map(|db| {
                    if db.is_nan() {
                        LEVEL_FLOOR_DB
                    } else {
                        (db as f32).max(LEVEL_FLOOR_DB)
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}
