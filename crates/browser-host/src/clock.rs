//! Reloj de los timestamps y de los plazos: el monotónico del sistema, el reloj maestro (sección 8
//! de `docs/Arquitectura.md`).

/// Instante actual en ns de `CLOCK_MONOTONIC`.
pub fn mono_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
