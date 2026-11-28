mod anim;
mod apps;
mod bench;
mod canvas;
mod draw;
mod font;
mod gpu;
mod icons;
mod instance;
mod wayland;

use std::process::ExitCode;

fn main() -> ExitCode {
    // Held until exit; while one launcher is open a second start returns here.
    let Some(_lock) = instance::acquire() else {
        return ExitCode::SUCCESS;
    };
    // Optional pre-filter, e.g. `wlaunch fire`.
    let query = std::env::args().nth(1).unwrap_or_default();
    match wayland::run(&query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wlaunch: {error}");
            ExitCode::FAILURE
        }
    }
}
