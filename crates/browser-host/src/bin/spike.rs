//! Spike 1 del Browser Source (sección 12 de `docs/Arquitectura.md`).
//!
//! Carga una página local en modo sin ventana y mide: entrega de texturas
//! DMA-BUF, transparencia y WebM con alfa (solo con `--software`), captura de
//! audio y alertas con frecuencia reducida. No usa los canales internos.
//!
//! Uso: `tomate-browser-spike [--software] [--no-sandbox] [--seconds N]`

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use cef::*;

/// Spike 2, fase D: envía cada frame al motor por un socketpair con SCM_RIGHTS. Es un mensaje local
/// del spike, no el crate `protocol`, y no fija nada de la sección 7 de `docs/Arquitectura.md`.
mod export {
    use std::{
        io::IoSlice,
        mem::MaybeUninit,
        os::fd::{AsFd, BorrowedFd, OwnedFd},
        sync::{
            OnceLock,
            atomic::{AtomicU64, Ordering},
        },
    };

    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

    pub const MAGIC: u32 = 0x4244_4d54; // «TMDB»
    pub const KIND_DMABUF: u32 = 1;
    pub const KIND_SHM: u32 = 2;
    /// `DRM_FORMAT_ARGB8888` («AR24»): en memoria B, G, R, A, igual que el BGRA de CEF.
    pub const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;
    pub const HEADER_LEN: usize = 64;

    pub struct Exporter {
        sock: OwnedFd,
        seq: AtomicU64,
        pub sent: AtomicU64,
        pub dropped: AtomicU64,
    }

    static EXPORT: OnceLock<Exporter> = OnceLock::new();

    pub fn get() -> Option<&'static Exporter> {
        EXPORT.get()
    }

    /// El motor entrega su extremo del socketpair como entrada estándar.
    pub fn init_from_stdin() {
        let sock = rustix::io::dup(rustix::stdio::stdin()).expect("dup de stdin");
        let _ = EXPORT.set(Exporter {
            sock,
            seq: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        });
    }

    pub fn mono_ns() -> u64 {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }

    impl Exporter {
        #[allow(clippy::too_many_arguments)]
        pub fn send_frame(
            &self,
            kind: u32,
            fd: BorrowedFd<'_>,
            w: u32,
            h: u32,
            fourcc: u32,
            modifier: u64,
            stride: u32,
            offset: u32,
            size: u64,
        ) {
            let mut hdr = [0u8; HEADER_LEN];
            let mut put = |at: usize, b: &[u8]| hdr[at..at + b.len()].copy_from_slice(b);
            put(0, &MAGIC.to_le_bytes());
            put(4, &kind.to_le_bytes());
            put(8, &self.seq.fetch_add(1, Ordering::Relaxed).to_le_bytes());
            put(16, &mono_ns().to_le_bytes());
            put(24, &w.to_le_bytes());
            put(28, &h.to_le_bytes());
            put(32, &fourcc.to_le_bytes());
            put(40, &modifier.to_le_bytes());
            put(48, &stride.to_le_bytes());
            put(52, &offset.to_le_bytes());
            put(56, &size.to_le_bytes());
            let iov = [IoSlice::new(&hdr)];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut cmsg = SendAncillaryBuffer::new(&mut space);
            let fds = [fd.as_fd()];
            cmsg.push(SendAncillaryMessage::ScmRights(&fds));
            match sendmsg(&self.sock, &iov, &mut cmsg, SendFlags::DONTWAIT) {
                Ok(n) if n == HEADER_LEN => {
                    self.sent.fetch_add(1, Ordering::Relaxed);
                }
                // Socket lleno (el motor va más lento): se descarta el frame, nunca se bloquea CEF.
                _ => {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        /// Plan B: copia los píxeles de `on_paint` a un memfd y lo envía.
        pub fn send_pixels(&self, px: &[u8], w: u32, h: u32) {
            use std::io::Write;
            let Ok(fd) = rustix::fs::memfd_create("tomate-frame", rustix::fs::MemfdFlags::CLOEXEC)
            else {
                return;
            };
            let mut file = std::fs::File::from(fd);
            if file.write_all(px).is_err() {
                return;
            }
            self.send_frame(
                KIND_SHM,
                file.as_fd(),
                w,
                h,
                DRM_FORMAT_ARGB8888,
                0,
                w * 4,
                0,
                px.len() as u64,
            );
        }
    }
}

const VIEW_W: i32 = 800;
const VIEW_H: i32 = 450;

const PHASE_NAMES: [&str; 3] = ["visible 30 fps", "oculta 1 fps", "visible otra vez"];

#[derive(Default)]
struct Stats {
    accel_frames: [u64; 3],
    soft_frames: [u64; 3],
    max_gap_ms: [u128; 3],
    last_frame: Option<Instant>,
    accel_first: Option<String>,
    accel_dmabuf_links: Vec<String>,
    alpha_samples: Option<String>,
    alpha_partial_pixels: u64,
    audio_params: Option<String>,
    audio_packets: u64,
    audio_frames: u64,
    audio_peak: f32,
    audio_first: Option<(Instant, i64)>,
    audio_last: Option<(Instant, i64)>,
    alerts: Vec<(u64, i64, i64, usize)>,
    console: Vec<String>,
}

struct Shared {
    stats: Mutex<Stats>,
    phase: AtomicU8,
    closed: AtomicBool,
    browser: Mutex<Option<Browser>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

wrap_app! {
    struct SpikeApp {}
    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if let Some(cl) = command_line {
                cl.append_switch_with_value(
                    Some(&CefString::from("autoplay-policy")),
                    Some(&CefString::from("no-user-gesture-required")),
                );
            }
        }
    }
}

wrap_render_handler! {
    struct SpikeRender { shared: Arc<Shared> }
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(r) = rect {
                *r = Rect { x: 0, y: 0, width: VIEW_W, height: VIEW_H };
            }
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            _type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: std::os::raw::c_int,
            height: std::os::raw::c_int,
        ) {
            let phase = self.shared.phase.load(Ordering::Relaxed) as usize;
            let mut st = self.shared.stats.lock().unwrap();
            st.soft_frames[phase] += 1;
            note_gap(&mut st, phase);

            // La textura llega en BGRA con alfa premultiplicado.
            let (w, h) = (width as usize, height as usize);
            if buffer.is_null() || w == 0 || h == 0 {
                return;
            }
            let px = unsafe { std::slice::from_raw_parts(buffer, w * h * 4) };
            if let Some(ex) = export::get() {
                ex.send_pixels(px, w as u32, h as u32);
            }
            let alpha = |x: usize, y: usize| px[(y * w + x) * 4 + 3];
            // Fondo vacío, esquina del vídeo (relleno transparente) y centro del
            // cuadrado rojo del vídeo (alfa esperado ≈ 153).
            st.alpha_samples = Some(format!(
                "fondo={} esquina_video={} centro_video={}",
                alpha(700, 50),
                alpha(25, 205),
                alpha(180, 290)
            ));
            if st.soft_frames[phase] % 30 == 1 {
                st.alpha_partial_pixels =
                    px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0 && p[3] < 255).count() as u64;
            }
        }

        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            _type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            let phase = self.shared.phase.load(Ordering::Relaxed) as usize;
            let mut st = self.shared.stats.lock().unwrap();
            st.accel_frames[phase] += 1;
            note_gap(&mut st, phase);
            let Some(info) = info else { return };
            let fd = info.planes[0].fd;
            let link = std::fs::read_link(format!("/proc/self/fd/{fd}"))
                .map(|p| p.display().to_string())
                .unwrap_or_else(|e| format!("error: {e}"));
            if st.accel_first.is_none() {
                st.accel_first = Some(format!(
                    "planos={} formato={:?} modificador={:#x} tamaño={}x{} stride={} offset={} size={}",
                    info.plane_count,
                    info.format,
                    info.modifier,
                    info.extra.coded_size.width,
                    info.extra.coded_size.height,
                    info.planes[0].stride,
                    info.planes[0].offset,
                    info.planes[0].size,
                ));
            }
            if st.accel_dmabuf_links.len() < 3 {
                st.accel_dmabuf_links.push(link);
            }
            if let Some(ex) = export::get() {
                let p = &info.planes[0];
                // SAFETY: el descriptor es de CEF y sigue abierto durante esta llamada; solo se
                // envía (el kernel duplica el descriptor en el receptor).
                let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(p.fd) };
                ex.send_frame(
                    export::KIND_DMABUF,
                    fd,
                    info.extra.coded_size.width as u32,
                    info.extra.coded_size.height as u32,
                    export::DRM_FORMAT_ARGB8888,
                    info.modifier,
                    p.stride,
                    p.offset as u32,
                    p.size,
                );
            }
        }
    }
}

fn note_gap(st: &mut Stats, phase: usize) {
    let now = Instant::now();
    if let Some(last) = st.last_frame {
        let gap = now.duration_since(last).as_millis();
        if gap > st.max_gap_ms[phase] {
            st.max_gap_ms[phase] = gap;
        }
    }
    st.last_frame = Some(now);
}

wrap_audio_handler! {
    struct SpikeAudio { shared: Arc<Shared> }
    impl AudioHandler {
        fn audio_parameters(
            &self,
            _browser: Option<&mut Browser>,
            _params: Option<&mut AudioParameters>,
        ) -> std::os::raw::c_int {
            1
        }

        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            params: Option<&AudioParameters>,
            channels: std::os::raw::c_int,
        ) {
            if let Some(p) = params {
                self.shared.stats.lock().unwrap().audio_params = Some(format!(
                    "frecuencia={} Hz canales={} frames_por_buffer={}",
                    p.sample_rate, channels, p.frames_per_buffer
                ));
            }
        }

        fn on_audio_stream_packet(
            &self,
            _browser: Option<&mut Browser>,
            data: *mut *const f32,
            frames: std::os::raw::c_int,
            pts: i64,
        ) {
            let mut st = self.shared.stats.lock().unwrap();
            st.audio_packets += 1;
            st.audio_frames += frames.max(0) as u64;
            let now = Instant::now();
            if st.audio_first.is_none() {
                st.audio_first = Some((now, pts));
            }
            st.audio_last = Some((now, pts));
            if !data.is_null() && frames > 0 {
                let ch0 = unsafe { *data };
                if !ch0.is_null() {
                    let samples = unsafe { std::slice::from_raw_parts(ch0, frames as usize) };
                    for s in samples {
                        st.audio_peak = st.audio_peak.max(s.abs());
                    }
                }
            }
        }
    }
}

wrap_display_handler! {
    struct SpikeDisplay { shared: Arc<Shared> }
    impl DisplayHandler {
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            _source: Option<&CefString>,
            _line: std::os::raw::c_int,
        ) -> std::os::raw::c_int {
            let msg = message.map(|m| m.to_string()).unwrap_or_default();
            let phase = self.shared.phase.load(Ordering::Relaxed) as usize;
            let mut st = self.shared.stats.lock().unwrap();
            if let Some(rest) = msg.strip_prefix("[ALERT] seq=") {
                let mut it = rest.split(" t=");
                let seq = it.next().and_then(|s| s.parse::<u64>().ok());
                let t = it.next().and_then(|s| s.parse::<i64>().ok());
                if let (Some(seq), Some(t)) = (seq, t) {
                    st.alerts.push((seq, t, now_ms(), phase));
                }
            } else {
                st.console.push(msg);
            }
            0
        }
    }
}

wrap_life_span_handler! {
    struct SpikeLife { shared: Arc<Shared> }
    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            *self.shared.browser.lock().unwrap() = browser.map(|b| b.clone());
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> std::os::raw::c_int {
            0
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            self.shared.closed.store(true, Ordering::Relaxed);
        }
    }
}

wrap_client! {
    struct SpikeClient {
        render: RenderHandler,
        audio: AudioHandler,
        display: DisplayHandler,
        life: LifeSpanHandler,
    }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }
        fn audio_handler(&self) -> Option<AudioHandler> {
            Some(self.audio.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life.clone())
        }
    }
}

fn main() {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = args::Args::new();
    let flags: Vec<String> = std::env::args().skip(1).collect();
    let software = flags.iter().any(|f| f == "--software");
    let no_sandbox = flags.iter().any(|f| f == "--no-sandbox");
    let seconds: u64 = flags
        .iter()
        .position(|f| f == "--seconds")
        .and_then(|i| flags.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);

    if flags.iter().any(|f| f == "--export-stdin") {
        export::init_from_stdin();
    }

    let mut app = SpikeApp::new();
    let ret = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    if ret >= 0 {
        // Es un subproceso de CEF (render, GPU, zygote...).
        std::process::exit(ret);
    }

    let cache = std::env::temp_dir().join(format!("tomate-spike-{}", std::process::id()));
    let settings = Settings {
        no_sandbox: no_sandbox as i32,
        windowless_rendering_enabled: 1,
        root_cache_path: CefString::from(cache.to_string_lossy().as_ref()),
        ..Default::default()
    };
    if initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    ) != 1
    {
        eprintln!("RESULTADO inicialización de CEF: FALLO");
        std::process::exit(1);
    }
    println!(
        "RESULTADO inicialización de CEF: ok (sandbox {})",
        if no_sandbox {
            "desactivado"
        } else {
            "activado"
        }
    );

    let shared = Arc::new(Shared {
        stats: Mutex::new(Stats::default()),
        phase: AtomicU8::new(0),
        closed: AtomicBool::new(false),
        browser: Mutex::new(None),
    });
    let mut client = SpikeClient::new(
        SpikeRender::new(shared.clone()),
        SpikeAudio::new(shared.clone()),
        SpikeDisplay::new(shared.clone()),
        SpikeLife::new(shared.clone()),
    );

    let window_info = WindowInfo {
        shared_texture_enabled: !software as i32,
        ..WindowInfo::default().set_as_windowless(0)
    };
    let browser_settings = BrowserSettings {
        windowless_frame_rate: 30,
        ..Default::default()
    };
    let page = std::env::var("SPIKE_PAGE").unwrap_or_else(|_| {
        concat!(
            "file://",
            env!("CARGO_MANIFEST_DIR"),
            "/spike/test-page.html"
        )
        .to_string()
    });
    println!("página: {page}");
    let created = browser_host_create_browser(
        Some(&window_info),
        Some(&mut client),
        Some(&CefString::from(page.as_str())),
        Some(&browser_settings),
        None,
        None,
    );
    println!("browser_host_create_browser: {created}");

    let start = Instant::now();
    let phase_len = Duration::from_secs(seconds);
    let mut phase_started = [None::<Instant>; 3];
    let mut phase_ended = [None::<Instant>; 3];
    let mut closing = false;
    let mut current = 0usize;
    // Espera a que exista el navegador antes de contar el tiempo de la fase 0.
    let mut t0: Option<Instant> = None;

    while !shared.closed.load(Ordering::Relaxed) {
        do_message_loop_work();
        std::thread::sleep(Duration::from_millis(1));

        if start.elapsed() > Duration::from_secs(60) && !closing {
            eprintln!("RESULTADO tiempo máximo agotado");
            closing = true;
            if let Some(b) = shared.browser.lock().unwrap().clone() {
                b.host().unwrap().close_browser(1);
            }
        }
        let browser = shared.browser.lock().unwrap().clone();
        let Some(browser) = browser else { continue };
        if closing {
            continue;
        }
        let t0 = *t0.get_or_insert_with(|| {
            phase_started[0] = Some(Instant::now());
            Instant::now()
        });
        let host = browser.host().unwrap();
        let in_phase = t0.elapsed();
        let target = ((in_phase.as_secs_f64() / phase_len.as_secs_f64()) as usize).min(3);
        if target != current && current < 3 {
            phase_ended[current] = Some(Instant::now());
            if target < 3 {
                current = target;
                phase_started[current] = Some(Instant::now());
                shared.phase.store(current as u8, Ordering::Relaxed);
                match current {
                    1 => {
                        host.was_hidden(1);
                        host.set_windowless_frame_rate(1);
                    }
                    2 => {
                        host.was_hidden(0);
                        host.set_windowless_frame_rate(30);
                    }
                    _ => {}
                }
            } else {
                current = 3;
                closing = true;
                host.close_browser(1);
            }
        }
    }

    report(&shared, &phase_started, &phase_ended, software);
    shutdown();
}

fn report(
    shared: &Shared,
    started: &[Option<Instant>; 3],
    ended: &[Option<Instant>; 3],
    software: bool,
) {
    let st = shared.stats.lock().unwrap();
    println!("\n== Medidas ==");
    println!(
        "modo de render: {}",
        if software {
            "software (on_paint)"
        } else {
            "textura compartida (on_accelerated_paint)"
        }
    );
    for i in 0..3 {
        let secs = match (started[i], ended[i]) {
            (Some(a), Some(b)) => b.duration_since(a).as_secs_f64(),
            _ => 0.0,
        };
        let frames = st.accel_frames[i] + st.soft_frames[i];
        println!(
            "fase {} «{}»: {:.1} s, frames accel={} soft={} → {:.1} fps, hueco máximo entre frames {} ms",
            i,
            PHASE_NAMES[i],
            secs,
            st.accel_frames[i],
            st.soft_frames[i],
            if secs > 0.0 {
                frames as f64 / secs
            } else {
                0.0
            },
            st.max_gap_ms[i]
        );
    }
    println!(
        "primer frame acelerado: {}",
        st.accel_first.as_deref().unwrap_or("ninguno")
    );
    println!(
        "enlaces de /proc/self/fd del plano 0: {:?}",
        st.accel_dmabuf_links
    );
    println!(
        "alfa (solo software): {}",
        st.alpha_samples.as_deref().unwrap_or("sin datos")
    );
    println!(
        "píxeles con alfa parcial en el último muestreo: {}",
        st.alpha_partial_pixels
    );

    println!(
        "audio: {}",
        st.audio_params.as_deref().unwrap_or("sin flujo")
    );
    if let (Some((t_a, p_a)), Some((t_b, p_b))) = (st.audio_first, st.audio_last) {
        let wall = t_b.duration_since(t_a).as_secs_f64();
        println!(
            "audio: {} paquetes, {} frames, pico {:.3}, pts {}→{} (Δ{}), {:.2} s de reloj",
            st.audio_packets,
            st.audio_frames,
            st.audio_peak,
            p_a,
            p_b,
            p_b - p_a,
            wall
        );
    } else {
        println!("audio: ningún paquete");
    }

    let mut seqs: Vec<u64> = st.alerts.iter().map(|a| a.0).collect();
    seqs.sort_unstable();
    seqs.dedup();
    let missing = seqs
        .last()
        .map(|last| (0..=*last).filter(|s| !seqs.contains(s)).count())
        .unwrap_or(0);
    println!(
        "alertas recibidas: {} (huecos en la secuencia: {})",
        seqs.len(),
        missing
    );
    for ph in 0..3 {
        let lat: Vec<i64> = st
            .alerts
            .iter()
            .filter(|a| a.3 == ph)
            .map(|a| a.2 - a.1)
            .collect();
        if lat.is_empty() {
            println!("  fase {ph}: sin alertas");
        } else {
            println!(
                "  fase {ph}: {} alertas, latencia ms mín={} máx={}",
                lat.len(),
                lat.iter().min().unwrap(),
                lat.iter().max().unwrap()
            );
        }
    }
    for line in &st.console {
        println!("consola: {line}");
    }
    if let Some(ex) = export::get() {
        println!(
            "exportación al motor: {} frames enviados, {} descartados por socket lleno",
            ex.sent.load(Ordering::Relaxed),
            ex.dropped.load(Ordering::Relaxed)
        );
    }
}
