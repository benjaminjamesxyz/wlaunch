mod anim;
mod apps;
mod bench;
mod canvas;
mod draw;
mod font;
mod gpu;
mod icons;
mod instance;
mod power;
mod wayland;

use std::process::ExitCode;

const USAGE: &str = concat!(
    "wlaunch ",
    env!("CARGO_PKG_VERSION"),
    " — Wayland app launcher\n",
    "\n",
    "Usage: wlaunch [OPTIONS] [QUERY]    QUERY pre-filters the app list\n",
    "\n",
    "Options:\n",
    "  -h, --help       Print this help and exit\n",
    "  -V, --version    Print the version and exit\n",
    "  -p, --power      Open the power menu instead of the app list\n",
    "\n",
    "Environment:\n",
    "  WLAUNCH_GPU=1    EGL/GLES2 renderer instead of the CPU default\n",
    "  WLAUNCH_BENCH=1  Timing statistics on stderr at exit\n",
    "\n",
    "Keys: type to filter, Up/Down or wheel to move, Enter to launch, Esc to quit.",
);

fn main() -> ExitCode {
    // Optional pre-filter, e.g. `wlaunch fire`.
    let mut query = String::new();
    let mut power_menu = false;
    let mut positional = 0;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("wlaunch {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "-p" | "--power" => power_menu = true,
            other => {
                if positional == 0 {
                    other.clone_into(&mut query);
                }
                positional += 1;
            }
        }
    }
    // Held until exit; while one launcher is open a second start returns here.
    let Some(_lock) = instance::acquire() else {
        return ExitCode::SUCCESS;
    };
    match wayland::run(&query, power_menu) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wlaunch: {error}");
            ExitCode::FAILURE
        }
    }
}
