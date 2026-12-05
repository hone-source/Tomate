//! Reintentos con espera exponencial de los objetos que fallan al aplicarse.

use std::time::{Duration, Instant};

use tomate_protocol::engine::Rev;

const RETRY_MAX: Duration = Duration::from_secs(30);
/// Un objeto que lleva esto funcionando antes de fallar vuelve a la espera mínima.
pub(super) const STABLE: Duration = Duration::from_secs(60);

/// Reintentos con espera exponencial de un objeto que falló al aplicarse.
#[derive(Default)]
pub(super) struct Retry {
    rev: Rev,
    attempts: u32,
    pub(super) next: Option<Instant>,
}

impl Retry {
    pub(super) fn due(&self, rev: Rev) -> bool {
        self.rev != rev || self.next.is_none_or(|t| Instant::now() >= t)
    }

    pub(super) fn fail(&mut self, rev: Rev) {
        if self.rev != rev {
            self.rev = rev;
            self.attempts = 0;
        }
        self.attempts += 1;
        let wait = Duration::from_secs(1 << (self.attempts - 1).min(5)).min(RETRY_MAX);
        self.next = Some(Instant::now() + wait);
    }

    /// Arrancó bien: no hay reintento pendiente, pero se conserva el número de intentos hasta
    /// que el objeto demuestre estar estable.
    pub(super) fn started(&mut self) {
        self.next = None;
    }
}
