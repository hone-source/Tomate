//! Proceso del browser-host. El núcleo lo lanza con su canal de control como entrada estándar y lo
//! supervisa (regla 5). CEF vuelve a ejecutar este mismo binario para sus subprocesos.

fn main() -> std::process::ExitCode {
    tomate_browser_host::run()
}
