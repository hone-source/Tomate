//! Buzón y pulso del hilo UI de CEF. Los demás hilos le dejan órdenes, que recoge en su tick
//! ([`views`](crate::views)); cada tick queda anotado, y los latidos hacia el núcleo
//! ([`control`](crate::control)) solo salen mientras el hilo siga haciéndolos.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use tomate_protocol::browser::ViewSpec;
use tomate_protocol::engine::Id;

/// Órdenes para el hilo UI.
pub enum Command {
    Views(Vec<ViewSpec>),
    Reload(Id),
    Quit,
}

static COMMANDS: Mutex<VecDeque<Command>> = Mutex::new(VecDeque::new());
/// Último tick (ns monotónicos); 0 mientras CEF arranca.
static LAST_TICK_NS: AtomicU64 = AtomicU64::new(0);

pub fn push(c: Command) {
    COMMANDS.lock().unwrap().push_back(c);
}

/// Recoge las órdenes pendientes, en orden de llegada.
pub fn take() -> Vec<Command> {
    COMMANDS.lock().unwrap().drain(..).collect()
}

pub fn mark_tick(now_ns: u64) {
    LAST_TICK_NS.store(now_ns, Ordering::Relaxed);
}

/// Instante del último tick, o `None` si CEF aún no ha hecho ninguno.
pub fn last_tick_ns() -> Option<u64> {
    match LAST_TICK_NS.load(Ordering::Relaxed) {
        0 => None,
        t => Some(t),
    }
}
