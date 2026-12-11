//! FFmpeg (libavformat / libavcodec / libswscale) バックエンド。

use crate::hw;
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

/// 映像ストリームの表示用の回転(時計回りの度数: 0 / 90 / 180 / 270)。
/// スマートフォンの縦撮り・逆さ撮りは、画素はセンサーの向きのまま、回転を display matrix で持つ
pub(crate) fn stream_rotation(stream: &ff::format::stream::Stream) -> u32 {
    // SAFETY: stream と codecpar は ictx の生存期間中有効。サイドデータは読むだけ
    unsafe {
        let par = (*stream.as_ptr()).codecpar;
        if par.is_null() {
            return 0;
        }
        let sd = ff::ffi::av_packet_side_data_get(
            (*par).coded_side_data,
            (*par).nb_coded_side_data,
            ff::ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if sd.is_null() || (*sd).size < 36 {
            return 0;
        }
        rotation_cw(ff::ffi::av_display_rotation_get((*sd).data as *const i32))
    }
}

/// av_display_rotation_get の角度(反時計回り)→ 表示のために時計回りに回す角度(90 度単位)
pub(crate) fn rotation_cw(ccw_degrees: f64) -> u32 {
    if !ccw_degrees.is_finite() {
        return 0;
    }
    let cw = (-ccw_degrees).rem_euclid(360.0);
    ((cw / 90.0).round() as u32 % 4) * 90
}

/// RGBA の画像を時計回りに 90 / 180 / 270 度回す。戻り値は (幅, 高さ, 画素)
pub(crate) fn rotate_rgba(w: u32, h: u32, src: Vec<u8>, rotation: u32) -> (u32, u32, Vec<u8>) {
    if !matches!(rotation, 90 | 180 | 270) || w == 0 || h == 0 {
        return (w, h, src);
    }
    let (w, h) = (w as usize, h as usize);
    let (nw, nh) = if rotation == 180 { (w, h) } else { (h, w) };
    let mut dst = vec![0u8; src.len()];
    for y in 0..h {
        let row = &src[y * w * 4..(y + 1) * w * 4];
        for (x, px) in row.chunks_exact(4).enumerate() {
            let (nx, ny) = match rotation {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let i = (ny * nw + nx) * 4;
            dst[i..i + 4].copy_from_slice(px);
        }
    }
    (nw as u32, nh as u32, dst)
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
                let (w, h) = (w.max(0) as u32, h.max(0) as u32);
                // 90 / 270 度回して表示する素材は、縦横を入れ替えた大きさになる
                let (w, h) = if stream_rotation(s) % 180 == 90 { (h, w) } else { (w, h) };
                (w, h, rational_to_rate(s.avg_frame_rate()))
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

    fn decode_audio(&self, path: &Path, rate: u32, sink: &mut dyn FnMut(&[f32]) -> bool) -> Result<(), MediaError> {
        let mut ictx = open_input(path)?;
        let stream = ictx
            .streams()
            .best(ff::media::Type::Audio)
            .ok_or_else(|| MediaError::Open(format!("{}: 音声ストリームがありません", path.display())))?;
        let index = stream.index();
        let ctx = ff::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|e| MediaError::Open(e.to_string()))?;
        let mut decoder = ctx.decoder().audio().map_err(|e| MediaError::Open(e.to_string()))?;
        let mut conv = AudioConverter { rate, ctx: None, buf: Vec::new() };
        let mut frame = ff::frame::Audio::empty();

        for (s, packet) in ictx.packets() {
            if s.index() != index {
                continue;
            }
            // 壊れたパケットは読み飛ばす
            let _ = decoder.send_packet(&packet);
            while decoder.receive_frame(&mut frame).is_ok() {
                if !conv.push(&mut frame, sink)? {
                    return Ok(());
                }
            }
        }
        let _ = decoder.send_eof();
        while decoder.receive_frame(&mut frame).is_ok() {
            if !conv.push(&mut frame, sink)? {
                return Ok(());
            }
        }
        conv.flush(sink)
    }
}

/// デコードした音声フレームを、ステレオ・f32 packed・指定サンプルレートに変換する
struct AudioConverter {
    rate: u32,
    /// (リサンプラ, 入力フォーマット, 入力チャンネル数, 入力サンプルレート)
    ctx: Option<(ff::software::resampling::Context, ff::format::Sample, i32, u32)>,
    buf: Vec<f32>,
}

impl AudioConverter {
    fn emit(&mut self, out: &ff::frame::Audio, sink: &mut dyn FnMut(&[f32]) -> bool) -> bool {
        let n = out.samples() * 2;
        if n == 0 {
            return true;
        }
        self.buf.clear();
        self.buf.extend(out.data(0)[..n * 4].chunks_exact(4).map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]])));
        sink(&self.buf)
    }

    fn push(&mut self, frame: &mut ff::frame::Audio, sink: &mut dyn FnMut(&[f32]) -> bool) -> Result<bool, MediaError> {
        // チャンネル配置が不明・並び順未指定のフレーム(WAV など)は、チャンネル数から既定の配置を補う。
        // そのままだと swresample が内部で既定配置に置き換え、"Input changed" で失敗する
        let layout = frame.channel_layout();
        if layout.channels() == 0 || layout.0.order == ff::ffi::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC {
            let n = if layout.channels() > 0 { layout.channels() } else { i32::from(frame.channels()) };
            frame.set_channel_layout(ff::ChannelLayout::default(n));
        }
        let (fmt, ch, rate) = (frame.format(), frame.channel_layout().channels(), frame.rate());
        let reuse = matches!(&self.ctx, Some((_, f, c, r)) if *f == fmt && *c == ch && *r == rate);
        if !reuse {
            let ctx = ff::software::resampling::Context::get(
                fmt,
                frame.channel_layout(),
                rate,
                ff::format::Sample::F32(ff::format::sample::Type::Packed),
                ff::ChannelLayout::default(2),
                self.rate,
            )
            .map_err(|e| MediaError::Decode(format!("リサンプラの初期化に失敗: {e}")))?;
            self.ctx = Some((ctx, fmt, ch, rate));
        }
        // 出力フレームはリサンプラと同じ形式で、変換後のサンプル数が収まる大きさを確保しておく
        let capacity = frame.samples() * self.rate as usize / rate.max(1) as usize + 256;
        let mut out = self.output_frame(capacity);
        let (ctx, ..) = self.ctx.as_mut().unwrap();
        ctx.run(frame, &mut out).map_err(|e| MediaError::Decode(e.to_string()))?;
        Ok(self.emit(&out, sink))
    }

    fn output_frame(&self, samples: usize) -> ff::frame::Audio {
        let mut out = ff::frame::Audio::new(
            ff::format::Sample::F32(ff::format::sample::Type::Packed),
            samples,
            ff::ChannelLayout::default(2),
        );
        out.set_rate(self.rate);
        out
    }

    fn flush(&mut self, sink: &mut dyn FnMut(&[f32]) -> bool) -> Result<(), MediaError> {
        loop {
            if self.ctx.is_none() {
                return Ok(());
            }
            let mut out = self.output_frame(4096);
            let (ctx, ..) = self.ctx.as_mut().unwrap();
            ctx.flush(&mut out).map_err(|e| MediaError::Decode(e.to_string()))?;
            if out.samples() == 0 || !self.emit(&out, sink) {
                return Ok(());
            }
        }
    }
}

/// SwsContext は Send でないが、1 スレッドからしか同時に触らないので移動は安全
/// (変換器, 入力フォーマット, 幅, 高さ, 色空間の係数, リミテッドレンジか)
/// (変換器, 入力フォーマット, 幅, 高さ, 色空間の係数, リミテッドレンジか, 出力フォーマット)
struct Scaler(ff::software::scaling::Context, ff::format::Pixel, u32, u32, i32, bool, ff::format::Pixel);
// SAFETY: SwsContext はスレッドローカルな状態を持たず、FfmpegVideo は &mut 経由でのみ使われる
unsafe impl Send for Scaler {}

struct Decoded {
    pts_secs: f64,
    frame: VideoFrame,
}

pub struct FfmpegVideo {
    pub(crate) ictx: ff::format::context::Input,
    pub(crate) stream_index: usize,
    /// 表示用の回転(時計回り 0 / 90 / 180 / 270)。変換したフレームに適用する
    pub(crate) rotation: u32,
    decoder: ff::decoder::Video,
    pub(crate) time_base: f64,
    /// ストリームのタイムベース(time_base の元の分数)
    pub(crate) stream_tb: ff::Rational,
    /// 1 フレームの長さ(秒)
    pub(crate) frame_dur: f64,
    scaler: Option<Scaler>,
    /// HDR / 広色域の素材を SDR にする変換器(必要になったら作る)
    hdr: Option<crate::hdr::HdrConverter>,
    /// 最後に返したフレーム
    last: Option<Decoded>,
    /// デコーダが最後に出力したフレームの時刻(返していないものも含む)
    pub(crate) cursor: Option<f64>,
    eof: bool,
    /// 試しにデコードして戻したフレーム(次の next_raw で返す)と、その時刻
    peeked: Option<(ff::frame::Video, f64)>,
    /// ハードウェアデコードを設定したデバイス種別(実際に使われるかは形式による)
    hw: Option<hw::Kind>,
}

/// ハードウェアでデコードしたフレームの累計(動作確認用)
static HW_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn hw_decoded_frames() -> u64 {
    HW_FRAMES.load(std::sync::atomic::Ordering::Relaxed)
}

impl FfmpegVideo {
    /// 動画を開く。ハードウェアデコードが有効なら試し、最初のフレームを取れなければソフトウェアで開き直す
    pub(crate) fn open(path: &Path) -> Result<Self, MediaError> {
        if let Some(kind) = hw::Kind::of(crate::hw_decode()) {
            match Self::open_with(path, Some(kind)) {
                Ok(mut v) if v.hw.is_some() => match v.next_raw() {
                    Ok(Some(frame)) => {
                        v.peeked = Some((frame, v.cursor.unwrap_or(0.0)));
                        return Ok(v);
                    }
                    Ok(None) => return Ok(v),
                    Err(e) => eprintln!("{}: ハードウェアデコードに失敗したためソフトウェアで開き直します: {e}", path.display()),
                },
                Ok(v) => return Ok(v),
                Err(e) => eprintln!("{}: ハードウェアデコードを使えません: {e}", path.display()),
            }
        }
        Self::open_with(path, None)
    }

    fn open_with(path: &Path, hw_kind: Option<hw::Kind>) -> Result<Self, MediaError> {
        let ictx = open_input(path)?;
        let stream = ictx
            .streams()
            .best(ff::media::Type::Video)
            .ok_or_else(|| MediaError::Open(format!("{}: 映像ストリームがありません", path.display())))?;
        let stream_index = stream.index();
        let rotation = stream_rotation(&stream);
        let tb = stream.time_base();
        let time_base = f64::from(tb.numerator()) / f64::from(tb.denominator().max(1));
        let frame_dur = rational_to_rate(stream.avg_frame_rate()).map_or(1.0 / 30.0, |r| 1.0 / r.fps());
        // 透過付きの VP8/VP9(WebM の alpha_mode=1)は、FFmpeg 内蔵のデコーダだとアルファが失われるので libvpx を使う
        let alpha_vpx = stream.metadata().get("alpha_mode").is_some_and(|v| v.trim() == "1");
        let codec_id = stream.parameters().id();
        let vpx = match codec_id {
            ff::codec::Id::VP9 if alpha_vpx => ff::decoder::find_by_name("libvpx-vp9"),
            ff::codec::Id::VP8 if alpha_vpx => ff::decoder::find_by_name("libvpx"),
            _ => None,
        };
        let hw_kind = if vpx.is_some() { None } else { hw_kind };

        let mut ctx = ff::codec::context::Context::from_parameters(stream.parameters())
            .map_err(|e| MediaError::Open(e.to_string()))?;
        ctx.set_threading(ff::codec::threading::Config {
            kind: ff::codec::threading::Type::Frame,
            count: 0,
        });
        // ハードウェアデコード: デバイスと出力形式の選択を設定する(対応しないコーデックでは何もしない)
        let mut hw_used = None;
        if let Some(kind) = hw_kind
            && let Some(codec) = ff::decoder::find(ctx.id())
            // SAFETY: 見つかったコーデックへのポインタは静的に有効
            && hw::codec_supports(unsafe { codec.as_ptr() }, kind)
        {
            // デバイスを作れない環境では黙ってソフトウェアにする(理由は設定画面に表示する)
            if let Ok(dev) = hw::device_ref(kind) {
                // SAFETY: 未オープンのコンテキストに、所有権ごとデバイス参照と選択関数を渡す
                unsafe {
                    let p = ctx.as_mut_ptr();
                    (*p).hw_device_ctx = dev;
                    (*p).opaque = kind.pix_fmt() as i32 as usize as *mut std::ffi::c_void;
                    (*p).get_format = Some(hw::get_format);
                }
                hw_used = Some(kind);
            }
        }
        let decoder = match vpx {
            Some(codec) => ctx.decoder().open_as(codec).and_then(|d| d.video()),
            None => ctx.decoder().video(),
        }
        .map_err(|e| MediaError::Open(e.to_string()))?;
        Ok(Self {
            ictx,
            stream_index,
            rotation,
            decoder,
            time_base,
            stream_tb: tb,
            frame_dur,
            scaler: None,
            hdr: None,
            last: None,
            cursor: None,
            eof: false,
            peeked: None,
            hw: hw_used,
        })
    }

    fn seek(&mut self, secs: f64) -> Result<(), MediaError> {
        let ts = (secs.max(0.0) * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        // ts 以前の最も近いキーフレームへ
        self.ictx.seek(ts, ..ts).map_err(|e| MediaError::Decode(format!("シーク失敗: {e}")))?;
        self.decoder.flush();
        self.cursor = None;
        self.eof = false;
        self.peeked = None;
        Ok(())
    }

    /// 次のフレームをデコードする(変換はしない)。終端なら None
    pub(crate) fn next_raw(&mut self) -> Result<Option<ff::frame::Video>, MediaError> {
        if let Some((frame, cursor)) = self.peeked.take() {
            self.cursor = Some(cursor);
            return Ok(Some(frame));
        }
        let mut frame = ff::frame::Video::empty();
        loop {
            if self.decoder.receive_frame(&mut frame).is_ok() {
                let ts = frame.timestamp().or(frame.pts()).unwrap_or(0);
                self.cursor = Some(ts as f64 * self.time_base);
                if matches!(frame.format(), ff::format::Pixel::VAAPI | ff::format::Pixel::VULKAN) {
                    HW_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                // GPU 上のフレームなら CPU へ写す
                return hw::download(frame).map(Some).map_err(MediaError::Decode);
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
        let (coef, limited) = yuv_colorspace(frame);
        // HDR(PQ・HLG)や広色域(BT.2020)は、16bit の RGB にしてから SDR に変換する
        let hdr = hdr_kind(frame);
        let target = if hdr.is_some() { ff::format::Pixel::RGB48LE } else { ff::format::Pixel::RGBA };
        let needs_new = !matches!(&self.scaler, Some(Scaler(_, f, sw, sh, c, l, t)) if *f == fmt && *sw == w && *sh == h && *c == coef && *l == limited && *t == target);
        if needs_new {
            let ctx = ff::software::scaling::Context::get(fmt, w, h, target, w, h, ff::software::scaling::Flags::BILINEAR)
                .map_err(|e| MediaError::Decode(format!("色変換の初期化に失敗: {e}")))?;
            // 既定の BT.601 ではなく、素材の色空間・レンジで RGB(フルレンジ)に変換する
            // SAFETY: 有効な SwsContext に係数を設定する
            unsafe {
                let c = ff::ffi::sws_getCoefficients(coef);
                ff::ffi::sws_setColorspaceDetails(ctx.as_ptr() as *mut _, c, i32::from(!limited), c, 1, 0, 1 << 16, 1 << 16);
            }
            self.scaler = Some(Scaler(ctx, fmt, w, h, coef, limited, target));
        }
        let mut rgb = ff::frame::Video::empty();
        let Scaler(scaler, ..) = self.scaler.as_mut().unwrap();
        scaler.run(frame, &mut rgb).map_err(|e| MediaError::Decode(e.to_string()))?;

        let stride = rgb.stride(0);
        let data = rgb.data(0);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        match hdr {
            None => {
                // stride を詰めてコピー
                let row = (w * 4) as usize;
                for y in 0..h as usize {
                    out.extend_from_slice(&data[y * stride..y * stride + row]);
                }
            }
            Some((transfer, wide)) => {
                if !self.hdr.as_ref().is_some_and(|c| c.transfer() == transfer && c.wide() == wide) {
                    self.hdr = Some(crate::hdr::HdrConverter::new(transfer, wide));
                }
                let conv = self.hdr.as_ref().unwrap();
                for y in 0..h as usize {
                    let line = &data[y * stride..y * stride + w as usize * 6];
                    for px in line.chunks_exact(6) {
                        let c = |i: usize| u16::from_le_bytes([px[i], px[i + 1]]);
                        let [r, g, b] = conv.pixel(c(0), c(2), c(4));
                        out.extend_from_slice(&[r, g, b, 255]);
                    }
                }
            }
        }
        let (w, h, out) = rotate_rgba(w, h, out, self.rotation);
        Ok(VideoFrame::new(w, h, pts_secs, out))
    }
}

/// HDR / 広色域の素材なら (伝達特性, BT.2020 か)。普通の SDR(BT.709 / 601)なら None
fn hdr_kind(frame: &ff::frame::Video) -> Option<(crate::hdr::Transfer, bool)> {
    use crate::hdr::Transfer;
    use ff::color::{Primaries, TransferCharacteristic as Trc};
    let wide = frame.color_primaries() == Primaries::BT2020;
    let transfer = match frame.color_transfer_characteristic() {
        Trc::SMPTE2084 => Transfer::Pq,
        Trc::ARIB_STD_B67 => Transfer::Hlg,
        _ if wide => Transfer::Sdr,
        _ => return None,
    };
    Some((transfer, wide))
}

/// YUV フレームの色空間(swscale の係数番号)と、リミテッドレンジかどうか。
/// 指定が無い場合は、HD 以上なら BT.709、それ未満なら BT.601 とみなす(一般的な慣習)
pub(crate) fn yuv_colorspace(frame: &ff::frame::Video) -> (i32, bool) {
    use ff::color::{Range, Space};
    let coef = match frame.color_space() {
        Space::BT709 => ff::ffi::SWS_CS_ITU709,
        Space::BT470BG | Space::SMPTE170M => ff::ffi::SWS_CS_ITU601,
        Space::SMPTE240M => ff::ffi::SWS_CS_SMPTE240M,
        Space::BT2020NCL | Space::BT2020CL => ff::ffi::SWS_CS_BT2020,
        _ if frame.height() >= 720 => ff::ffi::SWS_CS_ITU709,
        _ => ff::ffi::SWS_CS_ITU601,
    };
    // JPEG 系のピクセル形式(yuvj420p など)はフルレンジ
    let jpeg_fmt = matches!(
        frame.format(),
        ff::format::Pixel::YUVJ420P | ff::format::Pixel::YUVJ422P | ff::format::Pixel::YUVJ444P | ff::format::Pixel::YUVJ440P
    );
    (coef, frame.color_range() != Range::JPEG && !jpeg_fmt)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_from_display_matrix_angle() {
        // av_display_rotation_get は反時計回り。ffprobe の rotation=90 は時計回りに 270 度回して表示する
        assert_eq!(rotation_cw(0.0), 0);
        assert_eq!(rotation_cw(90.0), 270);
        assert_eq!(rotation_cw(-90.0), 90);
        assert_eq!(rotation_cw(180.0), 180);
        assert_eq!(rotation_cw(-180.0), 180);
        assert_eq!(rotation_cw(-89.9), 90);
        assert_eq!(rotation_cw(f64::NAN), 0);
    }

    #[test]
    fn rotates_rgba() {
        // 2x1: [A B] の各画素を R 成分で区別する
        let px = |r: u8| [r, 0, 0, 255];
        let src: Vec<u8> = [px(1), px(2)].concat();
        // 時計回り 90 度: 縦 [A; B]
        assert_eq!(rotate_rgba(2, 1, src.clone(), 90), (1, 2, [px(1), px(2)].concat()));
        // 180 度: [B A]
        assert_eq!(rotate_rgba(2, 1, src.clone(), 180), (2, 1, [px(2), px(1)].concat()));
        // 270 度: 縦 [B; A]
        assert_eq!(rotate_rgba(2, 1, src.clone(), 270), (1, 2, [px(2), px(1)].concat()));
        assert_eq!(rotate_rgba(2, 1, src.clone(), 0), (2, 1, src.clone()));

        // 3x2 を 90 度: 左下の画素が左上に来る
        //  1 2 3      4 1
        //  4 5 6  →   5 2
        //             6 3
        let src: Vec<u8> = (1..=6).flat_map(px).collect();
        let (w, h, out) = rotate_rgba(3, 2, src, 90);
        assert_eq!((w, h), (2, 3));
        let r: Vec<u8> = out.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(r, vec![4, 1, 5, 2, 6, 3]);
    }
}
