//! UbuntUtl — Ubuntu 向けレイヤー型動画編集ソフト。
//!
//! 使い方: `ubuntutl [project.utl | objects.exo]`

mod app;
mod dialogs;
mod fonts;
mod preview;
mod properties;
mod timeline;

use std::path::PathBuf;

fn main() -> eframe::Result {
    let initial_file = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("UbuntUtl")
            .with_app_id("ubuntutl")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "UbuntUtl",
        options,
        Box::new(move |cc| Ok(Box::new(app::UtlApp::new(cc, initial_file)))),
    )
}
