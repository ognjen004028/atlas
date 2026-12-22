//! `atlas-app`: Atlas in a window of its own, with a tray icon. It runs the same server as `atlas serve` and shows its
//! page. A program apart from `atlas`, because a Windows program either always has a console or never has one.
#![windows_subsystem = "windows"]

#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod shortcuts;

#[cfg(windows)]
fn main() {
    desktop::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("atlas-app is Windows only: `atlas serve --open` opens Atlas in your browser");
    std::process::exit(1);
}
