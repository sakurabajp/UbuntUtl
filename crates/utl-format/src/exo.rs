//! AviUtl 拡張編集オブジェクトファイル `.exo` の入出力。
//!
//! - 文字コード: Shift_JIS (CP932)、改行: CRLF
//! - フレーム・レイヤーは 1 始まり
//! - ファイルパスは [`PathMap`] で Windows パスに変換する
//!
//! 書き出した `.exo` を AviUtl のタイムラインへドラッグ&ドロップすれば編集を引き継げる。

use crate::exedit::{doc_to_project, project_to_doc, Flavor};
use crate::ini::Document;
use crate::path_map::PathMap;
use crate::{FormatError, Loaded};
use std::path::Path;
use utl_core::Project;

pub const EXTENSION: &str = "exo";

#[derive(Clone, Debug, Default)]
pub struct ExoOptions {
    pub path_map: PathMap,
    /// 動画素材のフレームレートを調べる(再生位置の 秒 ⇔ フレーム番号 の変換に使う)。
    /// 無ければ、または分からない素材は、プロジェクトのフレームレートで換算する
    pub video_fps: Option<VideoFps>,
}

/// 動画素材(Linux のパス)のフレームレートを返す関数の型
pub type VideoFpsFn = dyn Fn(&str) -> Option<f64>;

/// 動画素材(Linux のパス)のフレームレートを返す関数
#[derive(Clone)]
pub struct VideoFps(pub std::sync::Arc<VideoFpsFn>);

impl std::fmt::Debug for VideoFps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VideoFps")
    }
}

impl ExoOptions {
    /// 動画の再生位置を変換する(`to_secs`: フレーム番号 → 秒)。換算に使う fps が分からなかった素材があれば警告を足す
    pub(crate) fn convert_video_pos(&self, project: &mut Project, to_secs: bool, warnings: &mut Vec<String>) {
        let none = |_: &str| None;
        let fps: &dyn Fn(&str) -> Option<f64> = match &self.video_fps {
            Some(f) => &*f.0,
            None => &none,
        };
        let unknown = project.convert_video_pos(to_secs, fps);
        if !unknown.is_empty() {
            let names: Vec<&str> =
                unknown.iter().map(|p| p.rsplit(['/', '\\']).next().unwrap_or(p)).map(|n| if n.is_empty() { "(ファイル未指定)" } else { n }).collect();
            warnings.push(format!(
                "動画のフレームレートが分からないため、再生位置をプロジェクトのフレームレート({:.3} fps)で換算しました: {}",
                project.settings.rate.fps(),
                names.join(", ")
            ));
        }
    }
}

/// `.exo` のバイト列と警告を返す。
pub fn to_bytes(project: &Project, opts: &ExoOptions) -> (Vec<u8>, Vec<String>) {
    let mut warnings = Vec::new();
    // AviUtl 1 の動画の再生位置は素材のフレーム番号
    let mut project = project.clone();
    opts.convert_video_pos(&mut project, false, &mut warnings);
    let text = project_to_doc(&project, &Flavor::Exo(&opts.path_map), &mut warnings).write("\r\n");
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(&text);
    warnings.dedup();
    (bytes.into_owned(), warnings)
}

pub fn from_bytes(bytes: &[u8], opts: &ExoOptions) -> Result<Loaded, FormatError> {
    // 通常は Shift_JIS。BOM 付き UTF-8 の場合のみ UTF-8 として読む
    let text = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) => String::from_utf8_lossy(rest).into_owned(),
        None => encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned(),
    };
    let doc = Document::parse(&text);
    let mut warnings = Vec::new();
    let mut project = doc_to_project(&doc, &Flavor::Exo(&opts.path_map), &mut warnings)?;
    opts.convert_video_pos(&mut project, true, &mut warnings);
    warnings.dedup();
    Ok(Loaded { project, warnings })
}

/// エクスポートし、警告を返す。
pub fn export(project: &Project, path: &Path, opts: &ExoOptions) -> Result<Vec<String>, FormatError> {
    let (bytes, warnings) = to_bytes(project, opts);
    std::fs::write(path, bytes)?;
    Ok(warnings)
}

pub fn import(path: &Path, opts: &ExoOptions) -> Result<Loaded, FormatError> {
    from_bytes(&std::fs::read(path)?, opts)
}
