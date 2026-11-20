//! メディア(動画/画像/音声)のプローブとデコード。
//!
//! - [`MediaBackend`] / [`VideoSource`]: デコーダの抽象。`ffmpeg` feature(既定で有効)で FFmpeg 実装を使う
//! - [`FrameServer`]: バックグラウンドスレッドでデコードし、フレームをキャッシュする。UI スレッドを止めない
//!
//! FFmpeg のビルドに必要なパッケージ:
//! `sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev pkg-config clang`

#[cfg(feature = "ffmpeg")]
mod encode;
#[cfg(feature = "ffmpeg")]
mod ffmpeg;
#[cfg(feature = "ffmpeg")]
mod hw;
#[cfg(feature = "ffmpeg")]
mod hdr;
#[cfg(feature = "ffmpeg")]
pub mod proxy;
mod server;

#[cfg(feature = "ffmpeg")]
pub use encode::{EncodeSettings, Mp4Writer, OutputFormat, VideoEncoder};

pub use server::{FrameServer, Notify};

use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use utl_core::{FrameRate, ObjectKind};

#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    /// 映像の平均フレームレート
    pub frame_rate: Option<FrameRate>,
    /// 長さ(秒)。不明なら None
    pub duration_secs: Option<f64>,
    pub has_video: bool,
    pub has_audio: bool,
}

impl MediaInfo {
    /// 映像のフレームレート(不明なら 30fps とみなす)
    pub fn fps(&self) -> f64 {
        self.frame_rate.map_or(30.0, |r| r.fps())
    }
}

#[derive(Debug, Clone)]
pub enum MediaError {
    /// バックエンドが無効 / 未対応
    Unsupported,
    Open(String),
    Decode(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::Unsupported => write!(f, "メディアバックエンドが無効です"),
            MediaError::Open(m) => write!(f, "ファイルを開けません: {m}"),
            MediaError::Decode(m) => write!(f, "デコードエラー: {m}"),
        }
    }
}

impl std::error::Error for MediaError {}

/// ハードウェアデコードの使い方
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwDecode {
    /// 常にソフトウェアでデコードする
    Off,
    /// VA-API が使えれば使う(使えない環境・形式ではソフトウェア)
    Auto,
    /// Vulkan Video を試す(実験用。環境変数 UTL_HWDEC=vulkan で選ぶ)
    Vulkan,
}

impl HwDecode {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => HwDecode::Off,
            2 => HwDecode::Vulkan,
            _ => HwDecode::Auto,
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "no" | "sw" => Some(HwDecode::Off),
            "1" | "auto" | "vaapi" | "on" => Some(HwDecode::Auto),
            "vulkan" => Some(HwDecode::Vulkan),
            _ => None,
        }
    }
}

static HW_DECODE: AtomicU8 = AtomicU8::new(1);

/// これから開くデコーダのハードウェアデコード設定(開いているデコーダには影響しない)。
/// 環境変数 `UTL_HWDEC`(off / auto / vulkan)があればそちらを優先する
pub fn set_hw_decode(mode: HwDecode) {
    HW_DECODE.store(mode as u8, Ordering::Relaxed);
}

pub fn hw_decode() -> HwDecode {
    static ENV: std::sync::OnceLock<Option<HwDecode>> = std::sync::OnceLock::new();
    ENV.get_or_init(|| std::env::var("UTL_HWDEC").ok().and_then(|v| HwDecode::parse(&v)))
        .unwrap_or_else(|| HwDecode::from_u8(HW_DECODE.load(Ordering::Relaxed)))
}

/// これまでにハードウェアでデコードしたフレーム数(実際に使われているかの確認用)
pub fn hw_decoded_frames() -> u64 {
    #[cfg(feature = "ffmpeg")]
    {
        ffmpeg::hw_decoded_frames()
    }
    #[cfg(not(feature = "ffmpeg"))]
    {
        0
    }
}

/// ハードウェアデコードの状態(設定画面などの表示用)
pub fn hw_decode_status() -> String {
    #[cfg(feature = "ffmpeg")]
    {
        match hw::Kind::of(hw_decode()) {
            None => "オフ(ソフトウェアでデコード)".into(),
            Some(k) => match hw::status(k) {
                Ok(()) => format!(
                    "{} デバイスを利用できます(対応していない形式はソフトウェア。これまで {} フレームをハードウェアでデコード)",
                    k.label(),
                    hw_decoded_frames()
                ),
                Err(e) => format!("使用できません: {e}"),
            },
        }
    }
    #[cfg(not(feature = "ffmpeg"))]
    {
        "使用できません".into()
    }
}

static NEXT_FRAME_ID: AtomicU64 = AtomicU64::new(1);

/// デコード済みの映像フレーム(RGBA8、ストレートアルファ、sRGB)。クローンは安価。
#[derive(Clone)]
pub struct VideoFrame {
    /// フレームごとに一意な ID(テクスチャ再アップロードの判定に使う)
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// フレームの表示時刻(秒)
    pub time: f64,
    /// 描画するときの大きさ(元素材のピクセル数)。プロキシから読んだフレームでは width/height より大きい
    pub display: (u32, u32),
    pub rgba: Arc<[u8]>,
}

impl VideoFrame {
    pub fn new(width: u32, height: u32, time: f64, rgba: Vec<u8>) -> Self {
        debug_assert_eq!(rgba.len(), (width * height * 4) as usize);
        Self { id: NEXT_FRAME_ID.fetch_add(1, Ordering::Relaxed), width, height, time, display: (width, height), rgba: rgba.into() }
    }

    pub fn byte_size(&self) -> usize {
        self.rgba.len()
    }
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoFrame")
            .field("id", &self.id)
            .field("size", &(self.width, self.height))
            .field("time", &self.time)
            .finish()
    }
}

/// 開いた映像ストリーム。1 つのデコーダ状態を持つ(シーク位置を覚えている)。
pub trait VideoSource: Send {
    /// `secs` 秒の時点で表示されるフレームを返す。連続した前方アクセスはシークせずに高速に処理する。
    fn frame_at(&mut self, secs: f64) -> Result<VideoFrame, MediaError>;
}

pub trait MediaBackend: Send + Sync {
    fn probe(&self, path: &Path) -> Result<MediaInfo, MediaError>;
    fn open_video(&self, path: &Path) -> Result<Box<dyn VideoSource>, MediaError>;
    /// 音声ストリームを先頭から最後までデコードし、`rate` Hz・ステレオ・f32(LRLR…)に変換して
    /// 少しずつ `sink` に渡す。`sink` が false を返したら中断する。
    fn decode_audio(&self, path: &Path, rate: u32, sink: &mut dyn FnMut(&[f32]) -> bool) -> Result<(), MediaError>;
}

/// 何もしないバックエンド(`ffmpeg` feature 無効時)
pub struct NullBackend;

impl MediaBackend for NullBackend {
    fn probe(&self, _path: &Path) -> Result<MediaInfo, MediaError> {
        Err(MediaError::Unsupported)
    }
    fn open_video(&self, _path: &Path) -> Result<Box<dyn VideoSource>, MediaError> {
        Err(MediaError::Unsupported)
    }
    fn decode_audio(&self, _path: &Path, _rate: u32, _sink: &mut dyn FnMut(&[f32]) -> bool) -> Result<(), MediaError> {
        Err(MediaError::Unsupported)
    }
}

/// 利用可能な最良のバックエンド
pub fn default_backend() -> Arc<dyn MediaBackend> {
    #[cfg(feature = "ffmpeg")]
    {
        match ffmpeg::FfmpegBackend::new() {
            Ok(b) => return Arc::new(b),
            Err(e) => eprintln!("FFmpeg の初期化に失敗しました: {e}"),
        }
    }
    Arc::new(NullBackend)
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
