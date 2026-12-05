//! Vista previa (sección 10): envía a la app los frames de la rama de vista previa de `P` por su
//! canal (`tomate_protocol::preview`). Cada frame va en un memfd propio y como mucho hay uno en
//! vuelo: mientras la app no responda `Done`, los frames nuevos se descartan. El envío sale del
//! hilo del `appsink` y nunca espera a la app, así que la vista previa no frena a `P`.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use tomate_protocol::PROTOCOL_VERSION;
use tomate_protocol::preview::{AppToEngine, EngineToApp, PreviewFrame};
use tomate_protocol::wire::{self, Sender};

use crate::ctx::{Ctx, Event, log};

const STATS_EVERY: Duration = Duration::from_secs(10);

/// Estado compartido con el hilo lector del enlace.
#[derive(Default)]
struct Shared {
    /// La app respondió el `Hello` con la misma versión.
    ready: AtomicBool,
    /// Hay un frame enviado sin `Done`.
    in_flight: AtomicBool,
    /// Último frame enviado.
    seq: AtomicU64,
}

pub(crate) struct PreviewLink {
    tx: Sender,
    /// Duplicado del extremo, para cerrar el socket al soltar el enlace aunque el hilo lector
    /// siga bloqueado en él.
    fd: OwnedFd,
    shared: Arc<Shared>,
    stats: Mutex<Stats>,
}

struct Stats {
    since: Instant,
    sent: u64,
    dropped: u64,
    /// Descartes desde el último frame enviado, para la app.
    pending_dropped: u64,
    write_ns: u64,
}

impl PreviewLink {
    pub fn open(ctx: &Arc<Ctx>, fd: OwnedFd, generation: u64) -> Result<PreviewLink, String> {
        let dup = fd
            .try_clone()
            .map_err(|e| format!("duplicar el canal: {e}"))?;
        let (tx, mut rx) = wire::split(fd).map_err(|e| format!("canal: {e}"))?;
        tx.send(&EngineToApp::Hello {
            version: PROTOCOL_VERSION.into(),
        })
        .map_err(|e| format!("handshake: {e}"))?;
        let shared = Arc::new(Shared::default());
        let (s, c) = (shared.clone(), ctx.clone());
        thread::Builder::new()
            .name("vista-previa".into())
            .spawn(move || {
                let reason = loop {
                    match rx.recv::<AppToEngine>() {
                        Ok(Some((AppToEngine::Hello { version }, _))) => {
                            if version != PROTOCOL_VERSION {
                                break format!(
                                    "versión de la app «{version}» distinta de la del motor \
                                     «{PROTOCOL_VERSION}»"
                                );
                            }
                            s.ready.store(true, Ordering::Release);
                        }
                        Ok(Some((AppToEngine::Done { seq }, _))) => {
                            if seq == s.seq.load(Ordering::Acquire) {
                                s.in_flight.store(false, Ordering::Release);
                            }
                        }
                        Ok(None) => break "la app cerró el canal".into(),
                        Err(e) => break e.to_string(),
                    }
                };
                let _ = c.events.send(Event::PreviewClosed { generation, reason });
            })
            .map_err(|e| format!("lanzar el hilo lector: {e}"))?;
        Ok(PreviewLink {
            tx,
            fd: dup,
            shared,
            stats: Mutex::new(Stats {
                since: Instant::now(),
                sent: 0,
                dropped: 0,
                pending_dropped: 0,
                write_ns: 0,
            }),
        })
    }

    /// Envía un frame de la rama de vista previa, o lo descarta si la app aún no ha leído el
    /// anterior. Se llama desde el hilo del `appsink`.
    pub fn send_frame(&self, sample: &gst::Sample, base_time: gst::ClockTime) {
        let sh = &self.shared;
        if !sh.ready.load(Ordering::Acquire) || sh.in_flight.swap(true, Ordering::AcqRel) {
            let mut st = self.stats.lock().unwrap();
            st.dropped += 1;
            st.pending_dropped += 1;
            return;
        }
        let t0 = Instant::now();
        let dropped = self.stats.lock().unwrap().pending_dropped;
        // Se guarda antes de enviar: la app puede responder `Done` antes de que vuelva el envío,
        // y el hilo lector lo descartaría por número viejo, con la plaza ocupada para siempre.
        let seq = sh.seq.load(Ordering::Acquire) + 1;
        sh.seq.store(seq, Ordering::Release);
        match self.write(sample, base_time, seq, dropped) {
            Ok(()) => {
                let mut st = self.stats.lock().unwrap();
                st.sent += 1;
                st.pending_dropped = 0;
                st.write_ns += t0.elapsed().as_nanos() as u64;
                if st.since.elapsed() >= STATS_EVERY {
                    log(format!(
                        "vista previa: {} frames enviados y {} descartados en {:.0} s; copia al \
                         memfd y envío {:.2} ms de media",
                        st.sent,
                        st.dropped,
                        st.since.elapsed().as_secs_f64(),
                        st.write_ns as f64 / st.sent as f64 / 1e6
                    ));
                    *st = Stats {
                        since: Instant::now(),
                        sent: 0,
                        dropped: 0,
                        pending_dropped: 0,
                        write_ns: 0,
                    };
                }
            }
            Err(e) => {
                sh.in_flight.store(false, Ordering::Release);
                log(format!("vista previa: {e}"));
            }
        }
    }

    fn write(
        &self,
        sample: &gst::Sample,
        base_time: gst::ClockTime,
        seq: u64,
        dropped: u64,
    ) -> Result<(), String> {
        let caps = sample.caps().ok_or("frame sin caps")?;
        let info = gst_video::VideoInfo::from_caps(caps).map_err(|e| format!("caps: {e}"))?;
        let buf = sample.buffer().ok_or("sample sin buffer")?;
        let clock_ns = sample
            .segment()
            .and_then(|s| s.downcast_ref::<gst::ClockTime>())
            .zip(buf.pts())
            .and_then(|(seg, pts)| seg.to_running_time(pts))
            .map_or(0, |rt| (rt + base_time).nseconds());
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buf, &info)
            .map_err(|_| "no se pudo mapear el frame")?;
        let stride = frame.plane_stride()[0] as usize;
        let data = frame.plane_data(0).map_err(|e| format!("plano: {e}"))?;
        let len = (stride * info.height() as usize).min(data.len());
        let fd = rustix::fs::memfd_create("tomate-preview", rustix::fs::MemfdFlags::CLOEXEC)
            .map_err(|e| format!("memfd: {e}"))?;
        write_all(&fd, &data[..len]).map_err(|e| format!("escribir el memfd: {e}"))?;
        let msg = EngineToApp::Frame(PreviewFrame {
            seq,
            clock_ns,
            width: info.width(),
            height: info.height(),
            stride: stride as u32,
            dropped,
        });
        self.tx
            .send_with_fds(&msg, &[fd.as_fd()])
            .map_err(|e| format!("enviar: {e}"))
    }
}

impl Drop for PreviewLink {
    fn drop(&mut self) {
        // El hilo lector tiene el otro duplicado: sin esto el socket seguiría abierto.
        let _ = rustix::net::shutdown(&self.fd, rustix::net::Shutdown::Both);
    }
}

fn write_all(fd: &OwnedFd, mut data: &[u8]) -> rustix::io::Result<()> {
    while !data.is_empty() {
        match rustix::io::write(fd, data) {
            Ok(n) => data = &data[n..],
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
