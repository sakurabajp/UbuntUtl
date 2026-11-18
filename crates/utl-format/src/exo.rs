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
}

/// `.exo` のバイト列と警告を返す。
pub fn to_bytes(project: &Project, opts: &ExoOptions) -> (Vec<u8>, Vec<String>) {
    let mut warnings = Vec::new();
    let text = project_to_doc(project, &Flavor::Exo(&opts.path_map), &mut warnings).write("\r\n");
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
    let project = doc_to_project(&doc, &Flavor::Exo(&opts.path_map), &mut warnings)?;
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
