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

const USAGE: &str = concat!(
    "wlaunch ",
    env!("CARGO_PKG_VERSION"),
    " — Wayland app launcher\n",
    "\n",
    "Usage: wlaunch [QUERY]    QUERY pre-filters the app list\n",
    "\n",
    "Options:\n",
    "  -h, --help       Print this help and exit\n",
    "  -V, --version    Print the version and exit\n",
    "\n",
    "Environment:\n",
    "  WLAUNCH_GPU=1    EGL/GLES2 renderer instead of the CPU default\n",
    "  WLAUNCH_BENCH=1  Timing statistics on stderr at exit\n",
    "\n",
    "Keys: type to filter, Up/Down or wheel to move, Enter to launch, Esc to quit.",
);

fn main() -> ExitCode {
    // Optional pre-filter, e.g. `wlaunch fire`.
    let query = std::env::args().nth(1).unwrap_or_default();
    match query.as_str() {
        "-h" | "--help" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        "-V" | "--version" => {
            println!("wlaunch {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    // Held until exit; while one launcher is open a second start returns here.
    let Some(_lock) = instance::acquire() else {
        return ExitCode::SUCCESS;
    };
    match wayland::run(&query) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wlaunch: {error}");
            ExitCode::FAILURE
        }
    }
}
