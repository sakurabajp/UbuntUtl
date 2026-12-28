//! アプリの設定(`~/.config/ubuntutl/settings.ini`)。
//!
//! ウィンドウ位置・パネル幅は eframe の persistence が別途保存する。

use std::path::{Path, PathBuf};
use utl_format::ini::{Document, Section};
use utl_format::{PathMap, PathRule};

const MAX_RECENT: usize = 10;

/// プレビューの合成解像度
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewQuality {
    /// 表示サイズと再生速度に合わせて自動
    Auto,
    Full,
    Half,
    Quarter,
}

impl PreviewQuality {
    pub const ALL: [PreviewQuality; 4] = [PreviewQuality::Auto, PreviewQuality::Full, PreviewQuality::Half, PreviewQuality::Quarter];

    pub fn label(self) -> &'static str {
        match self {
            PreviewQuality::Auto => "自動",
            PreviewQuality::Full => "100%",
            PreviewQuality::Half => "50%",
            PreviewQuality::Quarter => "25%",
        }
    }

    fn key(self) -> &'static str {
        match self {
            PreviewQuality::Auto => "auto",
            PreviewQuality::Full => "100",
            PreviewQuality::Half => "50",
            PreviewQuality::Quarter => "25",
        }
    }

    fn parse(s: &str) -> Self {
        Self::ALL.into_iter().find(|q| q.key() == s.trim()).unwrap_or(PreviewQuality::Auto)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub path_map: PathMap,
    pub export_crf: u8,
    /// ビットレートで指定するか、その値(kbps)
    pub export_use_bitrate: bool,
    pub export_bitrate: u32,
    pub export_preset: String,
    pub export_audio: bool,
    pub export_encoder: utl_media::VideoEncoder,
    /// 出力形式(None = 連番 PNG)
    pub export_format: crate::export_ui::ExportKind,
    pub export_transparent: bool,
    pub preview_quality: PreviewQuality,
    /// プレビューでプロキシを使う
    pub use_proxy: bool,
    /// 作成するプロキシの高さ
    pub proxy_height: u32,
    /// ハードウェアデコード(VA-API)を使う
    pub hw_decode: bool,
    /// キーボード操作モード(マウスをほとんど使わずに編集する)
    pub keyboard_mode: bool,
    /// プレビューのグリッド・セーフエリア
    pub preview_grid: bool,
    pub grid_size: u32,
    pub preview_safe: bool,
    /// タイムラインのドラッグで音を鳴らす
    pub scrub: bool,
    /// 複数選択中のプロパティの変更を、他の選択オブジェクトにも反映する
    pub batch_edit: bool,
    /// 分割したあともグループを保つ(切れ目の前後で別のグループにする)。
    /// オフ(既定)なら、分割したオブジェクトを含むグループは解除する
    pub keep_group_on_split: bool,
    /// 世代バックアップ
    pub backup: crate::backup::BackupSettings,
    /// 最近使ったファイル(新しい順)
    pub recent: Vec<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            path_map: PathMap::default(),
            export_crf: 20,
            export_use_bitrate: false,
            export_bitrate: 8000,
            export_preset: "medium".into(),
            export_audio: true,
            export_encoder: utl_media::VideoEncoder::X264,
            export_format: crate::export_ui::ExportKind::Video(utl_media::OutputFormat::Mp4),
            export_transparent: false,
            preview_quality: PreviewQuality::Auto,
            use_proxy: true,
            proxy_height: utl_media::proxy::DEFAULT_HEIGHT,
            hw_decode: true,
            keyboard_mode: false,
            preview_grid: false,
            grid_size: 100,
            preview_safe: false,
            scrub: true,
            batch_edit: true,
            keep_group_on_split: false,
            backup: Default::default(),
            recent: Vec::new(),
        }
    }
}

/// `$XDG_CONFIG_HOME` または `~/.config`
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ubuntutl")
}

/// `$XDG_DATA_HOME` または `~/.local/share`
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ubuntutl")
}

/// `$XDG_CACHE_HOME` または `~/.cache`(消しても困らないもの: プロキシなど)
pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ubuntutl")
}

impl Settings {
    fn file() -> PathBuf {
        config_dir().join("settings.ini")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::file()).map(|t| Self::from_ini(&t)).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("ini.tmp");
        std::fs::write(&tmp, self.to_ini())?;
        std::fs::rename(tmp, path)
    }

    pub fn push_recent(&mut self, path: &Path) {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.recent.retain(|p| *p != path);
        self.recent.insert(0, path);
        self.recent.truncate(MAX_RECENT);
    }

    fn to_ini(&self) -> String {
        let mut doc = Document::default();
        let mut pm = Section::new("path_map");
        pm.push("wine_fallback", if self.path_map.wine_fallback { "1" } else { "0" });
        for (i, r) in self.path_map.rules.iter().enumerate() {
            pm.push(format!("rule.{i}.linux"), r.linux.clone());
            pm.push(format!("rule.{i}.windows"), r.windows.clone());
        }
        doc.sections.push(pm);

        let mut ex = Section::new("export");
        ex.push("crf", self.export_crf.to_string());
        ex.push("use_bitrate", if self.export_use_bitrate { "1" } else { "0" });
        ex.push("bitrate", self.export_bitrate.to_string());
        ex.push("preset", self.export_preset.clone());
        ex.push("audio", if self.export_audio { "1" } else { "0" });
        ex.push("encoder", self.export_encoder.key());
        ex.push("format", self.export_format.key());
        ex.push("transparent", if self.export_transparent { "1" } else { "0" });
        doc.sections.push(ex);

        let mut pv = Section::new("preview");
        pv.push("quality", self.preview_quality.key());
        pv.push("use_proxy", if self.use_proxy { "1" } else { "0" });
        pv.push("proxy_height", self.proxy_height.to_string());
        pv.push("hw_decode", if self.hw_decode { "1" } else { "0" });
        pv.push("keyboard_mode", if self.keyboard_mode { "1" } else { "0" });
        pv.push("grid", if self.preview_grid { "1" } else { "0" });
        pv.push("grid_size", self.grid_size.to_string());
        pv.push("safe_area", if self.preview_safe { "1" } else { "0" });
        pv.push("scrub", if self.scrub { "1" } else { "0" });
        pv.push("batch_edit", if self.batch_edit { "1" } else { "0" });
        pv.push("keep_group_on_split", if self.keep_group_on_split { "1" } else { "0" });
        doc.sections.push(pv);

        let mut bk = Section::new("backup");
        bk.push("enabled", if self.backup.enabled { "1" } else { "0" });
        bk.push("generations", self.backup.generations.to_string());
        bk.push("interval_secs", self.backup.interval_secs.to_string());
        doc.sections.push(bk);

        let mut rc = Section::new("recent");
        for (i, p) in self.recent.iter().enumerate() {
            rc.push(i.to_string(), p.to_string_lossy().into_owned());
        }
        doc.sections.push(rc);
        doc.write("\n")
    }

    fn from_ini(text: &str) -> Self {
        let doc = Document::parse(text);
        let mut s = Settings::default();
        if let Some(pm) = doc.section("path_map") {
            s.path_map.wine_fallback = pm.get("wine_fallback").is_none_or(|v| v.trim() != "0");
            for i in 0.. {
                let (Some(l), Some(w)) = (pm.get(&format!("rule.{i}.linux")), pm.get(&format!("rule.{i}.windows"))) else { break };
                s.path_map.rules.push(PathRule { linux: l.to_string(), windows: w.to_string() });
            }
        }
        if let Some(ex) = doc.section("export") {
            s.export_crf = ex.get("crf").and_then(|v| v.trim().parse().ok()).unwrap_or(s.export_crf).min(51);
            s.export_use_bitrate = ex.get("use_bitrate").is_some_and(|v| v.trim() == "1");
            s.export_bitrate = ex.get("bitrate").and_then(|v| v.trim().parse().ok()).unwrap_or(s.export_bitrate).clamp(100, 200_000);
            if let Some(p) = ex.get("preset").filter(|p| !p.trim().is_empty()) {
                s.export_preset = p.trim().to_string();
            }
            s.export_audio = ex.get("audio").is_none_or(|v| v.trim() != "0");
            s.export_encoder = ex.get("encoder").and_then(utl_media::VideoEncoder::parse).unwrap_or(s.export_encoder);
            s.export_format = ex.get("format").and_then(crate::export_ui::ExportKind::parse).unwrap_or(s.export_format);
            s.export_transparent = ex.get("transparent").is_some_and(|v| v.trim() == "1");
        }
        if let Some(pv) = doc.section("preview") {
            s.preview_quality = PreviewQuality::parse(pv.get("quality").unwrap_or(""));
            s.use_proxy = pv.get("use_proxy").is_none_or(|v| v.trim() != "0");
            s.hw_decode = pv.get("hw_decode").is_none_or(|v| v.trim() != "0");
            s.keyboard_mode = pv.get("keyboard_mode").is_some_and(|v| v.trim() == "1");
            s.preview_grid = pv.get("grid").is_some_and(|v| v.trim() == "1");
            s.grid_size = pv.get("grid_size").and_then(|v| v.trim().parse().ok()).unwrap_or(s.grid_size).clamp(4, 2000);
            s.preview_safe = pv.get("safe_area").is_some_and(|v| v.trim() == "1");
            s.scrub = pv.get("scrub").is_none_or(|v| v.trim() != "0");
            s.batch_edit = pv.get("batch_edit").is_none_or(|v| v.trim() != "0");
            s.keep_group_on_split = pv.get("keep_group_on_split").is_some_and(|v| v.trim() == "1");
            s.proxy_height = pv.get("proxy_height").and_then(|v| v.trim().parse().ok()).unwrap_or(s.proxy_height).clamp(144, 2160);
        }
        if let Some(bk) = doc.section("backup") {
            use crate::backup::BackupSettings as B;
            s.backup.enabled = bk.get("enabled").is_none_or(|v| v.trim() != "0");
            s.backup.generations =
                bk.get("generations").and_then(|v| v.trim().parse().ok()).unwrap_or(s.backup.generations).clamp(*B::GENERATIONS.start(), *B::GENERATIONS.end());
            s.backup.interval_secs =
                bk.get("interval_secs").and_then(|v| v.trim().parse().ok()).unwrap_or(s.backup.interval_secs).clamp(*B::INTERVAL_SECS.start(), *B::INTERVAL_SECS.end());
        }
        if let Some(rc) = doc.section("recent") {
            s.recent = rc.entries.iter().map(|(_, v)| PathBuf::from(v)).take(MAX_RECENT).collect();
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut s = Settings::default();
        s.path_map.rules.push(PathRule { linux: "/home/a/動画".into(), windows: "D:\\videos=1".into() });
        s.path_map.wine_fallback = false;
        s.export_crf = 18;
        s.export_use_bitrate = true;
        s.export_bitrate = 4500;
        s.export_preset = "slow".into();
        s.export_audio = false;
        s.export_encoder = utl_media::VideoEncoder::Vaapi;
        s.export_format = crate::export_ui::ExportKind::Wav;
        s.export_transparent = true;
        s.preview_quality = PreviewQuality::Half;
        s.use_proxy = false;
        s.proxy_height = 360;
        s.hw_decode = false;
        s.keyboard_mode = true;
        s.preview_grid = true;
        s.grid_size = 64;
        s.preview_safe = true;
        s.scrub = false;
        s.batch_edit = false;
        s.backup = crate::backup::BackupSettings { enabled: false, generations: 50, interval_secs: 90 };
        s.recent = vec!["/tmp/a.utl".into(), "/tmp/b c.exo".into()];
        assert_eq!(Settings::from_ini(&s.to_ini()), s);
        // 壊れた・空の設定ファイルでも既定値で起動できる
        assert_eq!(Settings::from_ini("garbage\n[export]\ncrf=abc"), Settings::default());
    }

    #[test]
    fn recent_order() {
        let mut s = Settings::default();
        for i in 0..12 {
            s.push_recent(Path::new(&format!("/nonexistent/{i}.utl")));
        }
        s.push_recent(Path::new("/nonexistent/5.utl"));
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], PathBuf::from("/nonexistent/5.utl"));
        assert_eq!(s.recent.iter().filter(|p| p.ends_with("5.utl")).count(), 1);
    }
}
