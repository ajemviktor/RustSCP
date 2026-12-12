mod app;
mod icon;
mod models;
mod remote;
mod storage;
mod watcher;

use app::RustScpApp;
use eframe::egui::Vec2;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("RustSCP")
            .with_app_id("rustscp")
            .with_icon(std::sync::Arc::new(icon::app_icon()))
            .with_inner_size(Vec2::new(1180.0, 680.0))
            .with_min_inner_size(Vec2::new(820.0, 480.0)),
        ..Default::default()
    };
    eframe::run_native(
        "RustSCP",
        options,
        Box::new(|cc| Ok(Box::new(RustScpApp::new(cc)))),
    )
}
