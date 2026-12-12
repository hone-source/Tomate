//! Browser-host: un solo proceso con CEF y varias vistas web (secciones 3 y 7 de
//! `docs/Arquitectura.md`). Único crate que enlaza CEF (regla 3).
//!
//! El núcleo lo lanza con su canal de control como entrada estándar y lo supervisa; le entrega el
//! enlace de medios con el motor, que declara las vistas y recibe frames y audio.

mod audio;
mod clock;
mod control;
mod engine_link;
mod frames;
mod handlers;
mod log;
mod outbox;
mod shm_pool;
mod ui_thread;
mod views;

use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::process::ExitCode;

use cef::*;

use crate::log::log;

wrap_app! {
    struct BrowserApp {}
    impl App {
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if let Some(cl) = command_line {
                // Las alertas reproducen audio y vídeo sin interacción del usuario.
                cl.append_switch_with_value(
                    Some(&CefString::from("autoplay-policy")),
                    Some(&CefString::from("no-user-gesture-required")),
                );
            }
        }
    }
}

pub fn run() -> ExitCode {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = args::Args::new();
    let mut app = BrowserApp::new();
    let ret = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    if ret >= 0 {
        // Subproceso de CEF (render, GPU, zygote...).
        std::process::exit(ret);
    }
    let no_sandbox = std::env::args().skip(1).any(|a| a == "--no-sandbox");

    let channel = match take_stdin() {
        Ok(fd) => fd,
        Err(e) => {
            log(format!("sin canal en la entrada estándar: {e}"));
            return ExitCode::from(1);
        }
    };
    let (tx, rx) = match control::handshake(channel) {
        Ok(p) => p,
        Err(e) => {
            log(e);
            return ExitCode::from(2);
        }
    };
    outbox::start_sender();
    control::start(tx, rx);

    let cache = cache_dir();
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
        log("no se pudo iniciar CEF");
        return ExitCode::from(1);
    }
    log(format!(
        "CEF en marcha (sandbox {})",
        if no_sandbox {
            "desactivado"
        } else {
            "activado"
        }
    ));
    views::start_ticks();
    run_message_loop();
    shutdown();
    log("terminado");
    ExitCode::SUCCESS
}

/// Toma el canal de control de la entrada estándar y la sustituye por `/dev/null`: los
/// subprocesos de CEF heredan la entrada estándar y mantendrían el canal abierto, así que el
/// núcleo no vería el cierre si este proceso muere.
fn take_stdin() -> std::io::Result<OwnedFd> {
    let fd = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stdin(), 3)?;
    let null = std::fs::File::open("/dev/null")?;
    rustix::stdio::dup2_stdin(&null)?;
    Ok(fd)
}

/// Caché de CEF en el directorio de caché de la app (en Flatpak, el de la app).
fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("tomate").join("cef");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log(format!("no se pudo crear la caché de CEF: {e}"));
    }
    dir
}
