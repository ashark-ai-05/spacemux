#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().nth(1).as_deref() == Some(spacemux_desktop_lib::DAEMON_ARG) {
        if let Err(e) = spacemux_desktop_lib::run_daemon() {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    spacemux_desktop_lib::run_app();
}
