#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod accurate_text;
#[cfg(windows)]
mod bigsur_layout;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod external_open;
#[cfg(windows)]
mod gallery_measures;
#[cfg(windows)]
mod image;
#[cfg(windows)]
mod layered;
#[cfg(windows)]
mod managed_memory;
#[cfg(windows)]
mod media_session;
#[cfg(windows)]
mod plugins;
#[cfg(windows)]
mod program_picker;
#[cfg(windows)]
mod settings_watch;
#[cfg(windows)]
mod shape;
#[cfg(windows)]
mod skin;
#[cfg(windows)]
mod tooltip;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match desktop::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Rainmeter Rust requires Windows.");
    std::process::exit(1);
}
