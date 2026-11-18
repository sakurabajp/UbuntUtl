//! egui の標準フォントには日本語グリフが無いため、システムの日本語フォントを追加する。

use eframe::egui;
use std::sync::Arc;

const FALLBACK_FONTS: &[&str] = &[
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/ipaexfont-gothic/ipaexg.ttf",
    "/usr/share/fonts/opentype/ipafont-gothic/ipagp.ttf",
    "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
];

/// fontconfig に日本語サンセリフを問い合わせる(ファイルパス, TTC インデックス)
fn query_fontconfig() -> Option<(String, u32)> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", "sans-serif:lang=ja"])
        .output()
        .ok()?;
    let s = String::from_utf8(out.stdout).ok()?;
    let mut lines = s.lines();
    let file = lines.next()?.trim().to_string();
    let index = lines.next().and_then(|i| i.trim().parse().ok()).unwrap_or(0);
    (!file.is_empty()).then_some((file, index))
}

pub fn install_japanese_font(ctx: &egui::Context) {
    let candidates = query_fontconfig()
        .into_iter()
        .chain(FALLBACK_FONTS.iter().map(|p| (p.to_string(), 0)));
    for (path, index) in candidates {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let mut data = egui::FontData::from_owned(bytes);
        data.index = index;
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("jp".into(), Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("jp".into());
        }
        ctx.set_fonts(fonts);
        return;
    }
    eprintln!("警告: 日本語フォントが見つかりません(fonts-noto-cjk の導入を推奨)");
}
