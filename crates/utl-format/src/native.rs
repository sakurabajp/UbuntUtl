//! UbuntUtl ネイティブのプロジェクト形式 `.utl`。
//!
//! 構造は AviUtl の `.exo` と同じ(`[exedit]` / `[N]` / `[N.M]`)で、以下だけが異なる:
//! - 先頭に `[utl]` セクション(形式バージョン)
//! - 文字コードは UTF-8、改行は LF
//! - ファイルパスは Linux のパスのまま
//! - テキスト本文は 16 進ではなく、`\n` / `\\` をエスケープした文字列
//!
//! これにより `.exo` との相互変換はほぼ機械的に行える。
//!
//! 形式バージョン:
//! - v1: 動画の「再生位置」は素材のフレーム番号(1 始まり)
//! - v2: 動画の「再生位置」は秒(音声と同じ)。v1 は読み込み時に変換する

use crate::exedit::{doc_to_project, project_to_doc, Flavor};
use crate::ini::Document;
use crate::{ExoOptions, FormatError, Loaded};
use std::path::Path;
use utl_core::Project;

pub const EXTENSION: &str = "utl";
pub const VERSION: u32 = 2;

pub fn to_string(project: &Project) -> String {
    let mut warnings = Vec::new();
    project_to_doc(project, &Flavor::Native, &mut warnings).write("\n")
}

/// 読み込む。古い形式(v1)の動画の再生位置は、素材のフレームレートが分からないので
/// プロジェクトのフレームレートで換算する(素材を調べられるなら [`from_str_with`] を使う)
pub fn from_str(text: &str) -> Result<Loaded, FormatError> {
    from_str_with(text, &ExoOptions::default())
}

/// 読み込む。古い形式(v1)の動画の再生位置は、`opts.video_fps` で調べた素材のフレームレートで秒に直す
pub fn from_str_with(text: &str, opts: &ExoOptions) -> Result<Loaded, FormatError> {
    let doc = Document::parse(text);
    let header = doc
        .section("utl")
        .ok_or_else(|| FormatError::Invalid("UbuntUtl プロジェクトではありません([utl] がありません)".into()))?;
    let version: u32 = header.get("version").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if version > VERSION {
        return Err(FormatError::Invalid(format!(
            "新しいバージョン(v{version})で保存されたプロジェクトです。このバージョンは v{VERSION} まで対応しています"
        )));
    }
    let mut warnings = Vec::new();
    let mut project = doc_to_project(&doc, &Flavor::Native, &mut warnings)?;
    if version < 2 {
        opts.convert_video_pos(&mut project, true, &mut warnings);
    }
    Ok(Loaded { project, warnings })
}

pub fn save(project: &Project, path: &Path) -> Result<(), FormatError> {
    // 書き込み途中で落ちても元ファイルを壊さないよう、一時ファイル経由で置き換える
    let tmp = path.with_extension("utl.tmp");
    std::fs::write(&tmp, to_string(project))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load(path: &Path) -> Result<Loaded, FormatError> {
    load_with(path, &ExoOptions::default())
}

/// [`from_str_with`] のファイル版
pub fn load_with(path: &Path, opts: &ExoOptions) -> Result<Loaded, FormatError> {
    let text = std::fs::read_to_string(path)?;
    from_str_with(&text, opts)
}
