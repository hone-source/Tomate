//! Salida hacia el motor por el enlace de medios. Ningún callback de CEF se bloquea en el socket:
//! dejan el mensaje en el [`Outbox`] y un hilo propio lo envía.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread;

use tomate_protocol::browser::{BrowserToEngine, Frame};
use tomate_protocol::engine::Id;
use tomate_protocol::wire::Sender;

use crate::log::log;
use crate::shm_pool::SlotLease;

static OUTBOX: LazyLock<Outbox> = LazyLock::new(Outbox::default);

pub fn outbox() -> &'static Outbox {
    &OUTBOX
}

/// Arranca el hilo que envía al motor lo que dejan los callbacks.
pub fn start_sender() {
    thread::Builder::new()
        .name("emisor-motor".into())
        .spawn(|| outbox().run_sender())
        .expect("lanzar el emisor");
}

/// Dónde están los píxeles de un frame.
pub enum Payload {
    /// Descriptor adjunto (DMA-BUF).
    Fd(OwnedFd),
    /// Plaza del pool de la vista (`Shm`).
    Slot(SlotLease),
}

#[derive(Default)]
struct Out {
    /// Enlace actual con su generación.
    link: Option<(u64, Arc<Sender>)>,
    /// Último frame pendiente de cada vista: uno nuevo sustituye al anterior (se cuenta como
    /// descartado). Nunca se acumula vídeo.
    frames: HashMap<Id, (Frame, Payload)>,
    /// Pools, audio y estados, en orden y sin pérdidas mientras haya enlace, con sus descriptores.
    /// Salen antes que los frames, así que un pool llega antes que los frames que lo usan.
    queue: VecDeque<(BrowserToEngine, Vec<OwnedFd>)>,
}

#[derive(Default)]
pub struct Outbox {
    st: Mutex<Out>,
    cv: Condvar,
    next_gen: AtomicU64,
    pub frames_sent: AtomicU64,
    pub frames_dropped: AtomicU64,
}

impl Outbox {
    /// Generación del enlace actual, o `None` sin enlace: lo que se deje entonces se descarta.
    pub fn generation(&self) -> Option<u64> {
        self.st.lock().unwrap().link.as_ref().map(|(g, _)| *g)
    }

    /// Deja un frame para enviar. Sin enlace se descarta (el descriptor se cierra; la plaza queda
    /// libre).
    pub fn frame(&self, frame: Frame, payload: Payload) {
        let mut st = self.st.lock().unwrap();
        if st.link.is_none() {
            return;
        }
        if st
            .frames
            .insert(frame.view.clone(), (frame, payload))
            .is_some()
        {
            self.frames_dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.cv.notify_one();
    }

    /// Deja un mensaje sin descriptor (audio, estado). Sin enlace se descarta: al llegar un enlace
    /// nuevo el motor declara sus vistas y se le reenvía el estado de cada una.
    pub fn message(&self, msg: BrowserToEngine) {
        self.message_with_fds(msg, Vec::new());
    }

    /// Deja un mensaje con descriptores adjuntos y devuelve la generación del enlace por el que
    /// saldrá, o `None` si no hay enlace (y se descarta).
    pub fn message_with_fds(&self, msg: BrowserToEngine, fds: Vec<OwnedFd>) -> Option<u64> {
        let mut st = self.st.lock().unwrap();
        let generation = st.link.as_ref()?.0;
        st.queue.push_back((msg, fds));
        self.cv.notify_one();
        Some(generation)
    }

    /// Sustituye el enlace por uno nuevo y devuelve su generación.
    pub fn attach(&self, tx: Arc<Sender>) -> u64 {
        let generation = self.next_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let mut st = self.st.lock().unwrap();
        st.link = Some((generation, tx));
        st.frames.clear();
        st.queue.clear();
        self.cv.notify_one();
        generation
    }

    /// Suelta el enlace de esa generación, si sigue siendo el actual.
    pub fn detach(&self, generation: u64) {
        let mut st = self.st.lock().unwrap();
        if st.link.as_ref().is_some_and(|(g, _)| *g == generation) {
            st.link = None;
            st.frames.clear();
            st.queue.clear();
        }
    }

    fn run_sender(&self) {
        loop {
            let (generation, tx, queue, frames) = {
                let mut st = self.st.lock().unwrap();
                while st.link.is_none() || (st.frames.is_empty() && st.queue.is_empty()) {
                    st = self.cv.wait(st).unwrap();
                }
                let (g, tx) = st.link.clone().unwrap();
                let queue: Vec<_> = st.queue.drain(..).collect();
                let frames: Vec<_> = st.frames.drain().map(|(_, f)| f).collect();
                (g, tx, queue, frames)
            };
            let mut result = Ok(());
            for (msg, fds) in &queue {
                let fds: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
                result = result.and_then(|_| tx.send_with_fds(msg, &fds));
            }
            for (frame, payload) in frames {
                if result.is_err() {
                    break;
                }
                let msg = BrowserToEngine::Frame(frame);
                result = match payload {
                    Payload::Fd(fd) => tx.send_with_fds(&msg, &[fd.as_fd()]),
                    Payload::Slot(lease) => tx.send(&msg).map(|()| lease.sent()),
                };
                if result.is_ok() {
                    self.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
            }
            if let Err(e) = result {
                log(format!("enlace con el motor cerrado al enviar: {e}"));
                self.detach(generation);
            }
        }
    }
}
