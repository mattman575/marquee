//! marquee-gui: poster grid + detail pages over the local library DB.

mod app;
mod backend;
mod browse;
mod fix;
mod folders;
mod images;
mod mpv;
mod player;
mod player_ui;
mod plugins;
mod settings;
mod shots;
mod theme;

use std::path::PathBuf;

use eframe::egui;

const USAGE: &str = "usage: marquee-gui [--config PATH] [--db PATH]";

/// Process start, for the startup-time measurement in screenshot mode.
pub static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn main() -> eframe::Result {
    START.get_or_init(std::time::Instant::now);
    let mut overrides = backend::Overrides::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" => overrides.config = args.next().map(PathBuf::from),
            "--db" => overrides.db = args.next().map(PathBuf::from),
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(if a == "-h" || a == "--help" { 0 } else { 2 });
            }
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("marquee")
            .with_app_id("marquee") // Hyprland window rules match on this
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([640.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native("marquee", options, Box::new(|cc| Ok(Box::new(app::MarqueeApp::new(cc, overrides)))))
}
