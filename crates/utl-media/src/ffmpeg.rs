//! FFmpeg (libavformat / libavcodec / libswscale) バックエンド。

use crate::{MediaBackend, MediaError, MediaInfo, VideoFrame, VideoSource};
use ffmpeg_next as ff;
use std::path::Path;
use utl_core::FrameRate;

/// 前方に向かってデコードを続ける上限(秒)。これより先へはシークする
const MAX_FORWARD_DECODE_SECS: f64 = 3.0;

pub struct FfmpegBackend;

impl FfmpegBackend {
    pub fn new() -> Result<Self, MediaError> {
        ff::init().map_err(|e| MediaError::Open(e.to_string()))?;
        ff::util::log::set_level(ff::util::log::Level::Error);
        Ok(Self)
    }
}

fn open_input(path: &Path) -> Result<ff::format::context::Input, MediaError> {
    ff::format::input(path).map_err(|e| MediaError::Open(format!("{}: {e}", path.display())))
}

fn rational_to_rate(r: ff::Rational) -> Option<FrameRate> {
    (r.numerator() > 0 && r.denominator() > 0).then(|| FrameRate::new(r.numerator() as u32, r.denominator() as u32))
}

impl MediaBackend for FfmpegBackend {
    fn probe(&self, path: &Path) -> Result<MediaInfo, MediaError> {
        let ictx = open_input(path)?;
        let duration = ictx.duration();
        let duration_secs = (duration > 0).then(|| duration as f64 / f64::from(ff::ffi::AV_TIME_BASE));
        let video = ictx.streams().best(ff::media::Type::Video);
        let (width, height, frame_rate) = match &video {
            Some(s) => {
                let params = s.parameters();
                // SAFETY: AVCodecParameters へのポインタは stream の生存期間中有効
                let (w, h) = unsafe { ((*params.as_ptr()).width, (*params.as_ptr()).height) };
                (w.max(0) as u32, h.max(0) as u32, rational_to_rate(s.avg_frame_rate()))
            }
            None => (0, 0, None),
        };
        Ok(MediaInfo {
            width,
            height,
            frame_rate,
            duration_secs,
            has_video: video.is_some(),
            has_audio: ictx.streams().best(ff::media::Type::Audio).is_some(),
        })
    }

    fn open_video(&self, path: &Path) -> Result<Box<dyn VideoSource>, MediaError> {
        Ok(Box::new(FfmpegVideo::open(path)?))
    }
}

/// SwsContext は Send でないが、1 スレッドからしか同時に触らないので移動は安全
struct Scaler(ff::software::scaling::Context, ff::format::Pixel, u32, u32);
// SAFETY: SwsContext はスレッドローカルな状態を持たず、FfmpegVideo は &mut 経由でのみ使われる
unsafe impl Send for Scaler {}

struct Decoded {
    pts_secs: f64,
    frame: VideoFrame,
}

pub struct FfmpegVideo {
    ictx: ff::format::context::Input,
    stream_index: usize,
    decoder: ff::decoder::Video,
    time_base: f64,
    /// 1 フレームの長さ(秒)
    frame_dur: f64,
    scaler: Option<Scaler>,
    /// 最後に返したフレーム
    last: Option<Decoded>,
    /// デコーダが最後に出力したフレームの時刻(返していないものも含む)
    cursor: Option<f64>,
    eof: bool,
}

impl FfmpegVideo {
    fn open(path: &Path) -> Result<Self, MediaError> {
        let ictx = open_input(path)?;
        let stream = ictx
            .streams()
            .best(ff::media::Type::Video)
            .ok_or_else(|| MediaError::Open(format!("{}: 映像ストリームがありません", path.display())))?;
        let stream_index = stream.index();
        let tb = stream.time_base();
        let time_base = f64::from(tb.numerator()) / f64::from(tb.denominator().max(1));
        let frame_dur = rational_to_rate(stream.avg_frame_rate()).map_or(1.0 / 30.0, |r| 1.0 / r.fps());

        let mut ctx = ff::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|e| MediaError::Open(e.to_string()))?;
        ctx.set_threading(ff::codec::threading::Config {
            kind: ff::codec::threading::Type::Frame,
            count: 0,
        });
        let decoder = ctx.decoder().video().map_err(|e| MediaError::Open(e.to_string()))?;
        Ok(Self {
            ictx,
            stream_index,
            decoder,
            time_base,
            frame_dur,
            scaler: None,
            last: None,
            cursor: None,
            eof: false,
        })
    }

    fn seek(&mut self, secs: f64) -> Result<(), MediaError> {
        let ts = (secs.max(0.0) * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        // ts 以前の最も近いキーフレームへ
        self.ictx.seek(ts, ..ts).map_err(|e| MediaError::Decode(format!("シーク失敗: {e}")))?;
        self.decoder.flush();
        self.cursor = None;
        self.eof = false;
        Ok(())
    }

    /// 次のフレームをデコードする(変換はしない)。終端なら None
    fn next_raw(&mut self) -> Result<Option<ff::frame::Video>, MediaError> {
        let mut frame = ff::frame::Video::empty();
        loop {
            if self.decoder.receive_frame(&mut frame).is_ok() {
                let ts = frame.timestamp().or(frame.pts()).unwrap_or(0);
                self.cursor = Some(ts as f64 * self.time_base);
                return Ok(Some(frame));
            }
            if self.eof {
                return Ok(None);
            }
            match self.ictx.packets().next() {
                Some((stream, packet)) => {
                    if stream.index() == self.stream_index {
                        // 壊れたパケットは読み飛ばす
                        let _ = self.decoder.send_packet(&packet);
                    }
                }
                None => {
                    let _ = self.decoder.send_eof();
                    self.eof = true;
                }
            }
        }
    }

    fn convert(&mut self, frame: &ff::frame::Video, pts_secs: f64) -> Result<VideoFrame, MediaError> {
        let (w, h, fmt) = (frame.width(), frame.height(), frame.format());
        let needs_new = !matches!(&self.scaler, Some(Scaler(_, f, sw, sh)) if *f == fmt && *sw == w && *sh == h);
        if needs_new {
            let ctx = ff::software::scaling::Context::get(
                fmt,
                w,
                h,
                ff::format::Pixel::RGBA,
                w,
                h,
                ff::software::scaling::Flags::BILINEAR,
            )
            .map_err(|e| MediaError::Decode(format!("色変換の初期化に失敗: {e}")))?;
            self.scaler = Some(Scaler(ctx, fmt, w, h));
        }
        let mut rgba = ff::frame::Video::empty();
        let Scaler(scaler, ..) = self.scaler.as_mut().unwrap();
        scaler.run(frame, &mut rgba).map_err(|e| MediaError::Decode(e.to_string()))?;

        // stride を詰めてコピー
        let stride = rgba.stride(0);
        let row = (w * 4) as usize;
        let data = rgba.data(0);
        let mut out = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            out.extend_from_slice(&data[y * stride..y * stride + row]);
        }
        Ok(VideoFrame::new(w, h, pts_secs, out))
    }
}

impl VideoSource for FfmpegVideo {
    fn frame_at(&mut self, secs: f64) -> Result<VideoFrame, MediaError> {
        let secs = secs.max(0.0);
        let half = self.frame_dur / 2.0;

        // 直前に返したフレームがそのまま使える
        if let Some(last) = &self.last
            && secs >= last.pts_secs - half
            && secs < last.pts_secs + self.frame_dur - half
        {
            return Ok(last.frame.clone());
        }

        // 前方の近い位置ならデコードを続ける。そうでなければシーク
        let can_continue = matches!(self.cursor, Some(c) if secs >= c - half && secs - c < MAX_FORWARD_DECODE_SECS);
        if !can_continue {
            self.seek(secs)?;
        }

        let mut prev: Option<(ff::frame::Video, f64)> = None;
        loop {
            match self.next_raw()? {
                Some(frame) => {
                    let pts = self.cursor.unwrap_or(0.0);
                    if pts + half >= secs {
                        // 目的時刻を表示しているフレーム
                        let out = self.convert(&frame, pts)?;
                        self.last = Some(Decoded { pts_secs: pts, frame: out.clone() });
                        return Ok(out);
                    }
                    prev = Some((frame, pts));
                }
                None => {
                    // 終端を越えた: 最後のフレームを返す
                    if let Some((frame, pts)) = prev {
                        let out = self.convert(&frame, pts)?;
                        self.last = Some(Decoded { pts_secs: pts, frame: out.clone() });
                        return Ok(out);
                    }
                    if let Some(last) = &self.last {
                        return Ok(last.frame.clone());
                    }
                    if secs > 0.0 {
                        // 終端より後ろを要求された場合は先頭付近から取り直す
                        self.seek(0.0)?;
                        return self.frame_at(0.0);
                    }
                    return Err(MediaError::Decode("フレームを取得できませんでした".into()));
                }
            }
        }
    }
}
