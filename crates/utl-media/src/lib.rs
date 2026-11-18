//! メディア層の抽象。
//!
//! 現状は拡張子による種別判定と、バックエンドのインターフェースのみ。
//! マイルストーン M1 で FFmpeg (libavformat/libavcodec) バックエンドを `ffmpeg` feature として追加する。
//! 必要パッケージ: `sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev pkg-config clang`

use std::path::Path;
use utl_core::{FrameRate, ObjectKind};

#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    pub frame_rate: Option<FrameRate>,
    pub duration_secs: f64,
    pub has_video: bool,
    pub has_audio: bool,
}

#[derive(Debug)]
pub enum MediaError {
    /// バックエンドが未実装 / 無効
    Unsupported,
    Io(std::io::Error),
    Decode(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::Unsupported => write!(f, "メディアバックエンドが未実装です"),
            MediaError::Io(e) => write!(f, "入出力エラー: {e}"),
            MediaError::Decode(m) => write!(f, "デコードエラー: {m}"),
        }
    }
}

impl std::error::Error for MediaError {}

/// RGBA8 のデコード済みフレーム
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// メディアバックエンド。FFmpeg 実装などをここに差し込む。
pub trait MediaBackend: Send + Sync {
    fn probe(&self, path: &Path) -> Result<MediaInfo, MediaError>;
    /// 指定秒の映像フレームを取得する(正確なシークはバックエンドの責務)
    fn video_frame(&self, path: &Path, secs: f64) -> Result<VideoFrame, MediaError>;
}

/// 何もしないバックエンド(FFmpeg 導入前のプレースホルダ)
pub struct NullBackend;

impl MediaBackend for NullBackend {
    fn probe(&self, _path: &Path) -> Result<MediaInfo, MediaError> {
        Err(MediaError::Unsupported)
    }
    fn video_frame(&self, _path: &Path, _secs: f64) -> Result<VideoFrame, MediaError> {
        Err(MediaError::Unsupported)
    }
}

/// 拡張子からオブジェクト種別を推定する
pub fn guess_kind(path: &Path) -> Option<ObjectKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "mpg" | "mpeg" | "ts" | "m2ts" | "wmv" | "flv" => {
            ObjectKind::Video
        }
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff" => ObjectKind::Image,
        "wav" | "mp3" | "flac" | "ogg" | "opus" | "m4a" | "aac" | "wma" => ObjectKind::Audio,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guess() {
        assert_eq!(guess_kind(Path::new("a/B.MP4")), Some(ObjectKind::Video));
        assert_eq!(guess_kind(Path::new("x.flac")), Some(ObjectKind::Audio));
        assert_eq!(guess_kind(Path::new("x.txt")), None);
    }
}
