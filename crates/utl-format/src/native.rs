//! UbuntUtl ネイティブのプロジェクト形式 `.utl`。
//!
//! 構造は AviUtl の `.exo` と同じ(`[exedit]` / `[N]` / `[N.M]`)で、以下だけが異なる:
//! - 先頭に `[utl]` セクション(形式バージョン)
//! - 文字コードは UTF-8、改行は LF
//! - ファイルパスは Linux のパスのまま
//! - テキスト本文は 16 進ではなく、`\n` / `\\` をエスケープした文字列
//!
//! これにより `.exo` との相互変換はほぼ機械的に行える。

use crate::exedit::{doc_to_project, project_to_doc, Flavor};
use crate::ini::Document;
use crate::{FormatError, Loaded};
use std::path::Path;
use utl_core::Project;

pub const EXTENSION: &str = "utl";
pub const VERSION: u32 = 1;

pub fn to_string(project: &Project) -> String {
    let mut warnings = Vec::new();
    project_to_doc(project, &Flavor::Native, &mut warnings).write("\n")
}

pub fn from_str(text: &str) -> Result<Loaded, FormatError> {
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
    let project = doc_to_project(&doc, &Flavor::Native, &mut warnings)?;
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
    let text = std::fs::read_to_string(path)?;
    from_str(&text)
}
