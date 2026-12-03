//! Proceso del motor. El núcleo lo lanza con su extremo del canal interno como entrada estándar
//! y lo supervisa (regla 5).

use std::os::fd::AsFd;
use std::process::ExitCode;

fn main() -> ExitCode {
    match std::io::stdin().as_fd().try_clone_to_owned() {
        Ok(fd) => tomate_engine::run(fd),
        Err(e) => {
            eprintln!("[tomate-engine] sin canal en la entrada estándar: {e}");
            ExitCode::from(1)
        }
    }
}
