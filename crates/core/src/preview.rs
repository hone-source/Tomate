//! Lector del canal de vista previa motor → app (sección 10). Corre en un hilo propio por cada
//! arranque del motor, nunca en el hilo del núcleo: copia cada frame del memfd, responde `Done`
//! para que el motor pueda enviar el siguiente y se lo entrega a la UI. No hay tipos de GStreamer
//! (regla 1): la imagen son bytes BGRx.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tomate_protocol::PROTOCOL_VERSION;
use tomate_protocol::preview::{AppToEngine, EngineToApp};
use tomate_protocol::wire;

const STATS_EVERY: Duration = Duration::from_secs(10);

/// Un frame de la vista previa del programa, en BGRx.
pub struct PreviewImage {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub data: Vec<u8>,
}

/// Recibe cada frame. Se llama desde el hilo lector: no debe bloquear.
pub type PreviewSink = Arc<dyn Fn(PreviewImage) + Send + Sync>;

/// Lanza el lector de un canal recién creado. Termina cuando el motor cierra su extremo.
pub(crate) fn spawn(fd: OwnedFd, sink: PreviewSink) {
    let r = thread::Builder::new()
        .name("vista-previa".into())
        .spawn(move || match run(fd, &sink) {
            Ok(()) => eprintln!("[tomate-core] canal de vista previa cerrado"),
            Err(e) => eprintln!("[tomate-core] canal de vista previa: {e}"),
        });
    if let Err(e) = r {
        eprintln!("[tomate-core] lanzar el lector de vista previa: {e}");
    }
}

fn run(fd: OwnedFd, sink: &PreviewSink) -> Result<(), String> {
    let (tx, mut rx) = wire::split(fd).map_err(|e| e.to_string())?;
    tx.send(&AppToEngine::Hello {
        version: PROTOCOL_VERSION.into(),
    })
    .map_err(|e| format!("handshake: {e}"))?;
    match rx.recv::<EngineToApp>() {
        Ok(Some((EngineToApp::Hello { version }, _))) if version == PROTOCOL_VERSION => {}
        Ok(Some((EngineToApp::Hello { version }, _))) => {
            return Err(format!(
                "versión del motor «{version}» distinta de la de la app «{PROTOCOL_VERSION}»"
            ));
        }
        Ok(Some(_)) => return Err("handshake: se esperaba Hello".into()),
        Ok(None) => return Ok(()),
        Err(e) => return Err(format!("handshake: {e}")),
    }
    let mut stats = Stats::new();
    loop {
        let Some((msg, fds)) = rx.recv::<EngineToApp>().map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let EngineToApp::Frame(f) = msg else {
            continue;
        };
        let t0 = Instant::now();
        let fd = fds.into_iter().next().ok_or("frame sin descriptor")?;
        let mut data = vec![0u8; f.stride as usize * f.height as usize];
        let read = read_exact_at(&fd, &mut data);
        drop(fd);
        // `Done` aunque la lectura falle: el motor no debe quedarse con un frame en vuelo.
        tx.send(&AppToEngine::Done { seq: f.seq })
            .map_err(|e| format!("enviar Done: {e}"))?;
        if let Err(e) = read {
            eprintln!("[tomate-core] vista previa: leer el frame {}: {e}", f.seq);
            continue;
        }
        stats.frame(f.clock_ns, f.dropped, t0.elapsed());
        sink(PreviewImage {
            seq: f.seq,
            width: f.width,
            height: f.height,
            stride: f.stride,
            data,
        });
    }
}

fn read_exact_at(fd: &OwnedFd, mut buf: &mut [u8]) -> rustix::io::Result<()> {
    let mut off = 0u64;
    while !buf.is_empty() {
        match rustix::io::pread(fd, &mut *buf, off) {
            Ok(0) => return Err(rustix::io::Errno::NODATA),
            Ok(n) => {
                off += n as u64;
                buf = &mut buf[n..];
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Mediciones del canal: frames recibidos, descartados por el motor, edad del frame al leerlo
/// (`CLOCK_MONOTONIC` frente al instante del frame en el lienzo) y coste de la copia.
struct Stats {
    since: Instant,
    frames: u64,
    dropped: u64,
    age_sum_ns: u64,
    age_max_ns: u64,
    read_ns: u64,
}

impl Stats {
    fn new() -> Stats {
        Stats {
            since: Instant::now(),
            frames: 0,
            dropped: 0,
            age_sum_ns: 0,
            age_max_ns: 0,
            read_ns: 0,
        }
    }

    fn frame(&mut self, clock_ns: u64, dropped: u64, read: Duration) {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now_ns = now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64;
        let age = now_ns.saturating_sub(clock_ns);
        self.frames += 1;
        self.dropped += dropped;
        self.age_sum_ns += age;
        self.age_max_ns = self.age_max_ns.max(age);
        self.read_ns += read.as_nanos() as u64;
        let elapsed = self.since.elapsed();
        if elapsed >= STATS_EVERY {
            let n = self.frames as f64;
            eprintln!(
                "[tomate-core] vista previa: {:.1} fps, {} descartados por el motor; edad al \
                 leer {:.1} ms de media y {:.1} ms de máximo; lectura {:.2} ms",
                n / elapsed.as_secs_f64(),
                self.dropped,
                self.age_sum_ns as f64 / n / 1e6,
                self.age_max_ns as f64 / 1e6,
                self.read_ns as f64 / n / 1e6
            );
            *self = Stats::new();
        }
    }
}
