//! Pool de memfd de cada vista para los frames `Shm` (sección 5 de `docs/Arquitectura.md`). La vista
//! tiene unas pocas plazas ya proyectadas en memoria y las reutiliza: una plaza está ocupada desde
//! que se escribe un frame en ella hasta que el motor la devuelve con `FrameDone`. Estrenar un memfd
//! por frame costaba ≈1,45 ms de cada `on_paint` de 1080p, en el hilo UI de CEF (medido el 11 de
//! diciembre de 2026).
//!
//! El pool se registra en el motor con `ShmPool` (los descriptores viajan una sola vez) y vale para
//! el enlace en que se registró: con un enlace nuevo, el motor no tiene sus proyecciones y la vista
//! crea otro. También crea otro al cambiar de tamaño.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use rustix::fs::MemfdFlags;
use tomate_protocol::browser::{BrowserToEngine, ShmSlot};
use tomate_protocol::shm::Mapping;

use crate::log::log;
use crate::outbox::outbox;
use crate::views::ViewShared;

/// Plazas por pool. En régimen, el motor retiene una o dos (la del compositor y la que llega); en
/// la cola del `appsrc` de `P` caben hasta 3 más si se atasca. Sin plaza libre se pierde el frame,
/// y el compositor sigue con el último.
const SLOTS: usize = 4;

static NEXT_POOL: AtomicU32 = AtomicU32::new(1);
/// Pools vivos por id, para que el lector del enlace devuelva plazas sin pasar por el hilo UI.
static POOLS: LazyLock<Mutex<HashMap<u32, Weak<Pool>>>> = LazyLock::new(Mutex::default);
/// Frames perdidos por no tener plaza libre.
pub static NO_SLOT: AtomicU64 = AtomicU64::new(0);

pub struct Pool {
    id: u32,
    width: u32,
    height: u32,
    /// Generación del enlace en que se registró.
    generation: u64,
    slots: Vec<Slot>,
}

struct Slot {
    busy: AtomicBool,
    /// Solo la escribe el hilo UI; el `Mutex` da el `&mut` sin que haga falta más.
    map: Mutex<Mapping>,
}

impl Pool {
    /// Crea las plazas y deja el `ShmPool` en el `Outbox`. `None` sin enlace o si falla un memfd.
    fn create(view: &ViewShared, width: u32, height: u32) -> Option<Arc<Pool>> {
        let stride = width * 4;
        let len = stride as usize * height as usize;
        let mut fds = Vec::with_capacity(SLOTS);
        let mut slots = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let fd = rustix::fs::memfd_create("tomate-frame", MemfdFlags::CLOEXEC).ok()?;
            rustix::fs::ftruncate(&fd, len as u64).ok()?;
            let map = Mapping::writable(&fd, len).ok()?;
            slots.push(Slot {
                busy: AtomicBool::new(false),
                map: Mutex::new(map),
            });
            fds.push(fd);
        }
        let id = NEXT_POOL.fetch_add(1, Ordering::Relaxed);
        let msg = BrowserToEngine::ShmPool {
            view: view.id.clone(),
            pool: id,
            width,
            height,
            stride,
            slots: SLOTS as u32,
        };
        let generation = outbox().message_with_fds(msg, fds)?;
        let pool = Arc::new(Pool {
            id,
            width,
            height,
            generation,
            slots,
        });
        let mut pools = POOLS.lock().unwrap();
        pools.retain(|_, p| p.strong_count() > 0);
        pools.insert(id, Arc::downgrade(&pool));
        drop(pools);
        log(format!(
            "vista «{}»: pool {id} de {SLOTS} plazas de {width}x{height}",
            view.id
        ));
        Some(pool)
    }
}

/// Reserva una plaza del pool de la vista para un frame de `width`×`height`, y crea antes un pool
/// nuevo si no hay ninguno o es de otro tamaño o de otro enlace. `None` sin enlace (el frame se
/// descartaría igualmente), si no hay plaza libre o si no se pudo crear el pool.
pub fn acquire(view: &ViewShared, width: u32, height: u32) -> Option<SlotLease> {
    let generation = outbox().generation()?;
    let mut current = view.shm.lock().unwrap();
    let stale = current
        .as_ref()
        .is_none_or(|p| (p.width, p.height) != (width, height) || p.generation != generation);
    if stale {
        *current = Some(Pool::create(view, width, height)?);
    }
    let pool = current.as_ref().unwrap();
    let free = pool.slots.iter().position(|s| {
        s.busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    });
    let Some(index) = free else {
        NO_SLOT.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    Some(SlotLease {
        pool: pool.clone(),
        index,
        sent: false,
    })
}

/// `FrameDone`: el motor ya no usa la plaza. Una de un pool que ya no existe se ignora.
pub fn release(slot: ShmSlot) {
    let pool = POOLS
        .lock()
        .unwrap()
        .get(&slot.pool)
        .and_then(Weak::upgrade);
    if let Some(s) = pool.as_ref().and_then(|p| p.slots.get(slot.index as usize)) {
        s.busy.store(false, Ordering::Release);
    }
}

/// Plaza reservada para un frame. Si se suelta sin haberse enviado (el `Outbox` la sustituyó por un
/// frame más nuevo o perdió el enlace), vuelve a quedar libre; enviada, sigue ocupada hasta
/// `FrameDone`.
pub struct SlotLease {
    pool: Arc<Pool>,
    index: usize,
    sent: bool,
}

impl SlotLease {
    pub fn slot(&self) -> ShmSlot {
        ShmSlot {
            pool: self.pool.id,
            index: self.index as u32,
        }
    }

    /// Escribe en la plaza, que mide `stride * height` bytes.
    pub fn write(&self, f: impl FnOnce(&mut [u8])) {
        f(self.pool.slots[self.index].map.lock().unwrap().bytes_mut());
    }

    /// El frame salió hacia el motor: la plaza queda ocupada hasta que la devuelva.
    pub fn sent(mut self) {
        self.sent = true;
    }
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        if !self.sent {
            self.pool.slots[self.index]
                .busy
                .store(false, Ordering::Release);
        }
    }
}
