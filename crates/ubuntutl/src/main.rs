//! UbuntUtl — Ubuntu 向けレイヤー型動画編集ソフト。
//!
//! 使い方:
//! - `ubuntutl [project.utl | objects.exo]` … 編集画面を開く
//! - `ubuntutl --export <project> <out.mp4> [...]` … 画面を開かずに動画を書き出す

mod app;
mod autosave;
mod backup;
mod cli;
mod dialogs;
mod export_ui;
mod fonts;
mod keyboard;
mod media_files;
mod presets;
mod preview;
mod properties;
mod proxy_ui;
mod settings;
mod timeline;

use std::path::PathBuf;

/// X11 で起動するか。winit 0.30 の Wayland 実装はファイルのドラッグ&ドロップに対応していないため、
/// XWayland が使えるときは X11 を使う。`UTL_WAYLAND=1` で Wayland のまま起動する
fn prefer_x11() -> bool {
    let wayland_requested = std::env::var("UTL_WAYLAND").is_ok_and(|v| v != "0");
    !wayland_requested && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty())
}

/// ウィンドウのアイコン(packaging/icons の PNG を埋め込む)
fn window_icon() -> eframe::egui::IconData {
    let decode = || -> Option<eframe::egui::IconData> {
        let mut reader = png::Decoder::new(std::io::Cursor::new(&include_bytes!("../../../packaging/icons/ubuntutl-128.png")[..])).read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        (info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight).then(|| eframe::egui::IconData {
            rgba: buf[..info.buffer_size()].to_vec(),
            width: info.width,
            height: info.height,
        })
    };
    decode().unwrap_or_default()
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(code) = cli::run(&args) {
        std::process::exit(code);
    }
    let initial_file = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("UbuntUtl")
            .with_app_id("ubuntutl")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0])
            .with_drag_and_drop(true)
            .with_icon(window_icon()),
        event_loop_builder: Some(Box::new(|builder| {
            if prefer_x11() {
                use winit::platform::x11::EventLoopBuilderExtX11;
                builder.with_x11();
            }
        })),
        ..Default::default()
    };
    eframe::run_native(
        "UbuntUtl",
        options,
        Box::new(move |cc| Ok(Box::new(app::UtlApp::new(cc, initial_file)))),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn window_icon_decodes() {
        let icon = super::window_icon();
        assert_eq!((icon.width, icon.height, icon.rgba.len()), (128, 128, 128 * 128 * 4));
    }
}
