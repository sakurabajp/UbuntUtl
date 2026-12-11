//! プロキシ(編集用の軽い代替ファイル)の作成。
//!
//! 元の動画を縮小し、全フレームをキーフレームにした H.264 に変換する。
//! どの位置へのシークもフレーム 1 枚のデコードで済むため、タイムライン上の移動が速くなる。
//! 時刻(pts)は元の動画と同じにするので、同じ秒数で同じ絵が得られる。音声は含めない。

use crate::ffmpeg::{yuv_colorspace, FfmpegVideo};
use crate::MediaError;
use ffmpeg_next as ff;
use std::path::{Path, PathBuf};

/// プロキシの高さの既定値
pub const DEFAULT_HEIGHT: u32 = 540;

fn err(context: &str) -> impl Fn(ff::Error) -> MediaError + '_ {
    move |e| MediaError::Decode(format!("{context}: {e}"))
}

/// 元ファイルに対応するプロキシのファイル名。パス・大きさ・更新日時から決まり、
/// 元ファイルが書き換わると別の名前になる(古いプロキシは使われなくなる)
pub fn proxy_file_name(src: &Path) -> Option<String> {
    let meta = std::fs::metadata(src).ok()?;
    let abs = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    // ビルドが変わっても同じ値になるよう、ハッシュは自前(FNV-1a 64bit)で計算する
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    // v2: 回転(display matrix)を引き継ぐようにしたので、それ以前のプロキシは使わない
    let key = format!("{}\0{}\0{}\0v2", abs.to_string_lossy(), meta.len(), mtime);
    for b in key.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let stem: String = src
        .file_stem()
        .map(|s| s.to_string_lossy().chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_')).take(40).collect())
        .unwrap_or_default();
    Some(format!("{stem}-{h:016x}.mp4"))
}

/// プロキシの置き場所 `dir` にある、`src` のプロキシ(作成済みなら)
pub fn find_proxy(dir: &Path, src: &Path) -> Option<PathBuf> {
    let p = dir.join(proxy_file_name(src)?);
    p.is_file().then_some(p)
}

/// プロキシの大きさ。高さを `max_height` 以下にし、縦横とも偶数にする
fn proxy_size(w: u32, h: u32, max_height: u32) -> (u32, u32) {
    let even = |v: f64| ((v / 2.0).round() as u32).max(1) * 2;
    if h <= max_height {
        return (even(w as f64), even(h as f64));
    }
    let k = max_height as f64 / h as f64;
    (even(w as f64 * k), even(max_height as f64))
}

/// swscale の係数番号 → ストリームに書く色空間
fn color_space_of(coef: i32) -> ff::ffi::AVColorSpace {
    use ff::ffi::AVColorSpace as S;
    match coef {
        c if c == ff::ffi::SWS_CS_ITU709 => S::AVCOL_SPC_BT709,
        c if c == ff::ffi::SWS_CS_SMPTE240M => S::AVCOL_SPC_SMPTE240M,
        c if c == ff::ffi::SWS_CS_BT2020 => S::AVCOL_SPC_BT2020_NCL,
        _ => S::AVCOL_SPC_SMPTE170M,
    }
}

struct Scaler(ff::software::scaling::Context);
// SAFETY: 作成したスレッド内でしか使わないが、呼び出し側がスレッドを移すことがあるため
unsafe impl Send for Scaler {}

struct Writer {
    octx: ff::format::context::Output,
    encoder: ff::encoder::Video,
    stream: usize,
    tb: ff::Rational,
    scaler: Scaler,
    out: ff::frame::Video,
    /// 1 フレームの長さ(タイムベース単位)
    duration: i64,
    last_pts: Option<i64>,
}

impl Writer {
    fn open(dst: &Path, src: &FfmpegVideo, first: &ff::frame::Video, max_height: u32) -> Result<Self, MediaError> {
        let (w, h) = proxy_size(first.width(), first.height(), max_height);
        let (coef, limited) = yuv_colorspace(first);
        let mut octx = ff::format::output_as(dst, "mp4").map_err(|e| MediaError::Open(format!("{}: {e}", dst.display())))?;
        let global_header = octx.format().flags().contains(ff::format::Flags::GLOBAL_HEADER);
        let codec = ff::encoder::find_by_name("libx264")
            .or_else(|| ff::encoder::find(ff::codec::Id::H264))
            .ok_or_else(|| MediaError::Open("H.264 エンコーダが見つかりません".into()))?;
        let tb = src.stream_tb;
        let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().video().map_err(err("エンコーダ"))?;
        enc.set_width(w);
        enc.set_height(h);
        enc.set_format(ff::format::Pixel::YUV420P);
        enc.set_time_base(tb);
        // フレームレートを伝えないと、x264 はタイムベースから fps を見積もってレベルを誤る
        enc.set_frame_rate(Some(ff::Rational::from(1.0 / src.frame_dur)));
        // 全フレームをキーフレームにする(どこへでも 1 枚のデコードでシークできる)
        enc.set_gop(1);
        if global_header {
            enc.set_flags(ff::codec::Flags::GLOBAL_HEADER);
        }
        // SAFETY: 未オープンのエンコーダに色情報を設定する。範囲は常にリミテッドで出力する。
        // HDR・広色域の素材は伝達特性と色域も引き継ぐ(プロキシでも同じように SDR へ変換されるように)
        unsafe {
            let p = enc.as_mut_ptr();
            (*p).colorspace = color_space_of(coef);
            (*p).color_range = ff::ffi::AVColorRange::AVCOL_RANGE_MPEG;
            (*p).color_trc = (*first.as_ptr()).color_trc;
            (*p).color_primaries = (*first.as_ptr()).color_primaries;
        }
        let mut opts = ff::Dictionary::new();
        if codec.name() == "libx264" {
            opts.set("preset", "veryfast");
            opts.set("tune", "fastdecode");
            opts.set("crf", "23");
        } else {
            enc.set_bit_rate((w as usize * h as usize * 30).max(1_000_000));
        }
        let encoder = enc.open_with(opts).map_err(err("エンコーダのオープン"))?;
        let stream = {
            let mut ost = octx.add_stream(codec).map_err(err("ストリームの追加"))?;
            ost.set_parameters(&encoder);
            ost.set_time_base(tb);
            // 元の回転(display matrix)を引き継ぐ。プロキシも元と同じ向きで表示されるように
            if let Some(ist) = src.ictx.stream(src.stream_index) {
                // SAFETY: どちらの codecpar もコンテキストの生存期間中有効。write_header の前に設定する
                unsafe { copy_display_matrix((*ist.as_ptr()).codecpar, (*ost.as_mut_ptr()).codecpar) };
            }
            ost.index()
        };
        octx.write_header().map_err(err("ヘッダの書き込み"))?;

        let scaler = ff::software::scaling::Context::get(
            first.format(),
            first.width(),
            first.height(),
            ff::format::Pixel::YUV420P,
            w,
            h,
            ff::software::scaling::Flags::BILINEAR,
        )
        .map_err(err("縮小の初期化"))?;
        // SAFETY: 有効な SwsContext に、元と同じ係数・出力はリミテッドレンジを設定する
        unsafe {
            let c = ff::ffi::sws_getCoefficients(coef);
            ff::ffi::sws_setColorspaceDetails(scaler.as_ptr() as *mut _, c, i32::from(!limited), c, 0, 0, 1 << 16, 1 << 16);
        }
        let duration = ((src.frame_dur / src.time_base).round() as i64).max(1);
        Ok(Self {
            octx,
            encoder,
            stream,
            tb,
            scaler: Scaler(scaler),
            out: ff::frame::Video::new(ff::format::Pixel::YUV420P, w, h),
            duration,
            last_pts: None,
        })
    }

    fn write(&mut self, frame: &ff::frame::Video) -> Result<(), MediaError> {
        self.scaler.0.run(frame, &mut self.out).map_err(err("縮小"))?;
        // 時刻は元のまま。欠けている・戻っている場合だけ 1 フレーム分進める
        let pts = frame.timestamp().or(frame.pts());
        let pts = match (pts, self.last_pts) {
            (Some(p), Some(last)) if p <= last => last + self.duration,
            (Some(p), _) => p,
            (None, Some(last)) => last + self.duration,
            (None, None) => 0,
        };
        self.last_pts = Some(pts);
        self.out.set_pts(Some(pts));
        self.encoder.send_frame(&self.out).map_err(err("エンコード"))?;
        self.drain()
    }

    fn drain(&mut self) -> Result<(), MediaError> {
        let mut pkt = ff::Packet::empty();
        while self.encoder.receive_packet(&mut pkt).is_ok() {
            pkt.set_stream(self.stream);
            pkt.set_duration(self.duration);
            let ost_tb = self.octx.stream(self.stream).unwrap().time_base();
            pkt.rescale_ts(self.tb, ost_tb);
            pkt.write_interleaved(&mut self.octx).map_err(err("書き込み"))?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), MediaError> {
        self.encoder.send_eof().map_err(err("終端"))?;
        self.drain()?;
        self.octx.write_trailer().map_err(err("トレーラの書き込み"))
    }
}

/// display matrix(回転)のサイドデータを from から to へ写す(無ければ何もしない)
///
/// # Safety
/// from / to は有効な AVCodecParameters(または null)であること
unsafe fn copy_display_matrix(from: *const ff::ffi::AVCodecParameters, to: *mut ff::ffi::AVCodecParameters) {
    if from.is_null() || to.is_null() {
        return;
    }
    let ty = ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX;
    unsafe {
        let sd = ff::ffi::av_packet_side_data_get((*from).coded_side_data, (*from).nb_coded_side_data, ty);
        if sd.is_null() || (*sd).size == 0 {
            return;
        }
        let size = (*sd).size;
        let dst = ff::ffi::av_packet_side_data_new(&mut (*to).coded_side_data, &mut (*to).nb_coded_side_data, ty, size, 0);
        if !dst.is_null() {
            std::ptr::copy_nonoverlapping((*sd).data, (*dst).data, size);
        }
    }
}

/// `src` のプロキシを `dst` に作る。`progress(0.0〜1.0)` が false を返したら中断する。
/// 作成中は一時ファイルに書き、完了したら `dst` に置き換える(失敗・中断時は残さない)
pub fn create_proxy(src: &Path, dst: &Path, max_height: u32, progress: &mut dyn FnMut(f32) -> bool) -> Result<(), MediaError> {
    ff::init().map_err(err("FFmpeg の初期化"))?;
    ff::util::log::set_level(ff::util::log::Level::Error);
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir).map_err(|e| MediaError::Open(format!("{}: {e}", dir.display())))?;
    }
    let tmp = dst.with_extension("part");
    let result = (|| {
        let mut video = FfmpegVideo::open(src)?;
        let duration = video.ictx.duration();
        let total_secs = (duration > 0).then(|| duration as f64 / f64::from(ff::ffi::AV_TIME_BASE));
        let mut writer: Option<Writer> = None;
        while let Some(frame) = video.next_raw()? {
            if writer.is_none() {
                writer = Some(Writer::open(&tmp, &video, &frame, max_height)?);
            }
            writer.as_mut().unwrap().write(&frame)?;
            let ratio = match (total_secs, video.cursor) {
                (Some(t), Some(c)) if t > 0.0 => (c / t).clamp(0.0, 1.0) as f32,
                _ => 0.0,
            };
            if !progress(ratio) {
                return Err(MediaError::Decode("中断しました".into()));
            }
        }
        writer.ok_or_else(|| MediaError::Decode("映像フレームがありません".into()))?.finish()?;
        progress(1.0);
        Ok(())
    })();
    match result {
        Ok(()) => std::fs::rename(&tmp, dst).map_err(|e| MediaError::Open(format!("{}: {e}", dst.display()))),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(proxy_size(3840, 2160, 540), (960, 540));
        assert_eq!(proxy_size(1440, 1080, 540), (720, 540));
        assert_eq!(proxy_size(640, 360, 540), (640, 360));
        assert_eq!(proxy_size(1001, 1001, 540), (540, 540));
    }

    #[test]
    fn file_name_changes_with_content() {
        let dir = std::env::temp_dir().join(format!("utl-proxy-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("proxy name test.mp4");
        std::fs::write(&f, b"a").unwrap();
        let a = proxy_file_name(&f).unwrap();
        assert!(a.starts_with("proxynametest-") && a.ends_with(".mp4"), "{a}");
        std::fs::write(&f, b"bb").unwrap();
        assert_ne!(a, proxy_file_name(&f).unwrap());
        assert!(proxy_file_name(&dir.join("does-not-exist.mp4")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
