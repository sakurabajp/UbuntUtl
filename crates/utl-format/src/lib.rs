//! プロジェクトファイルの入出力。
//!
//! | 形式 | 読込 | 書出 | 備考 |
//! |---|---|---|---|
//! | `.utl` | ○ | ○ | ネイティブ形式。`.exo` と同じ構造の UTF-8 テキスト |
//! | `.exo` | ○ | ○ | AviUtl 拡張編集オブジェクトファイル |
//! | `.aup2` | ○ | × | AviUtl ExEdit2 プロジェクト(読み込みのみ) |
//! | `.aup` | × | × | 未対応(バイナリ・非公開仕様)。docs/DESIGN.md 参照 |

pub mod aup2;
mod exedit;
pub mod exa;
pub mod exo;
pub mod ini;
pub mod native;
pub mod path_map;

pub use exo::{ExoOptions, VideoFps};
pub use path_map::{PathMap, PathRule};

use utl_core::Project;

/// 読込結果。読込自体は成功したが注意すべき点を `warnings` に入れる。
#[derive(Debug)]
pub struct Loaded {
    pub project: Project,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub enum FormatError {
    Io(std::io::Error),
    Invalid(String),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormatError::Io(e) => write!(f, "入出力エラー: {e}"),
            FormatError::Invalid(m) => write!(f, "形式エラー: {m}"),
        }
    }
}

impl std::error::Error for FormatError {}

impl From<std::io::Error> for FormatError {
    fn from(e: std::io::Error) -> Self {
        FormatError::Io(e)
    }
}
