//! mp4(H.264 + AAC)書き出し。
//!
//! 映像は RGBA8(sRGB)を 1 フレームずつ、音声はステレオ f32(LRLR…)を任意の長さで渡す。
//! 色変換は BT.709・リミテッドレンジで行い、ストリームにも色情報を書き込む。

use crate::MediaError;
use ffmpeg_next as ff;
use std::path::Path;
use utl_core::FrameRate;

#[derive(Clone, Debug)]
pub struct EncodeSettings {
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    /// 0 なら音声トラックを作らない
    pub audio_rate: u32,
    /// x264 の CRF(小さいほど高画質。18〜23 が目安)
    pub crf: u8,
    /// x264 のプリセット(ultrafast 〜 veryslow)
    pub preset: String,
    pub audio_bitrate: usize,
}

impl Default for EncodeSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            rate: FrameRate::new(30, 1),
            audio_rate: 48000,
            crf: 20,
            preset: "medium".into(),
            audio_bitrate: 192_000,
        }
    }
}

fn err(context: &str) -> impl Fn(ff::Error) -> MediaError + '_ {
    move |e| MediaError::Decode(format!("{context}: {e}"))
}

/// SwsContext を別スレッドへ移せるようにする(同時に複数スレッドから触らない)
struct Scaler(ff::software::scaling::Context);
// SAFETY: Mp4Writer は &mut 経由でのみ使われ、SwsContext を共有しない
unsafe impl Send for Scaler {}

struct AudioOut {
    encoder: ff::encoder::Audio,
    stream: usize,
    time_base: ff::Rational,
    frame_size: usize,
    /// エンコーダの 1 フレーム分に満たない音声(LRLR…)
    pending: Vec<f32>,
    /// 次に送るフレームの pts(サンプル数)
    pts: i64,
}

pub struct Mp4Writer {
    octx: ff::format::context::Output,
    video: ff::encoder::Video,
    video_stream: usize,
    video_tb: ff::Rational,
    scaler: Scaler,
    yuv: ff::frame::Video,
    rgba: ff::frame::Video,
    frame_index: i64,
    audio: Option<AudioOut>,
    encoder_name: String,
}

// SAFETY: 出力コンテキスト・エンコーダは Mp4Writer が単独で所有し、&mut 経由でのみ使う
unsafe impl Send for Mp4Writer {}

/// 優先順に H.264 エンコーダを探す
fn find_h264() -> Option<ff::Codec> {
    ["libx264", "libopenh264"]
        .iter()
        .find_map(|n| ff::encoder::find_by_name(n))
        .or_else(|| ff::encoder::find(ff::codec::Id::H264))
}

impl Mp4Writer {
    pub fn create(path: &Path, s: &EncodeSettings) -> Result<Self, MediaError> {
        ff::init().map_err(err("FFmpeg の初期化"))?;
        if !s.width.is_multiple_of(2) || !s.height.is_multiple_of(2) {
            return Err(MediaError::Open(format!("画像サイズは縦横とも偶数にしてください({}x{})", s.width, s.height)));
        }
        let mut octx = ff::format::output(path).map_err(|e| MediaError::Open(format!("{}: {e}", path.display())))?;
        let global_header = octx.format().flags().contains(ff::format::Flags::GLOBAL_HEADER);

        // ---- 映像 ----
        let codec = find_h264().ok_or_else(|| MediaError::Open("H.264 エンコーダが見つかりません".into()))?;
        let encoder_name = codec.name().to_string();
        let video_tb = ff::Rational::new(s.rate.scale as i32, s.rate.rate as i32);
        let video_stream = {
            let ost = octx.add_stream(codec).map_err(err("映像ストリームの追加"))?;
            ost.index()
        };
        let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().video().map_err(err("映像エンコーダ"))?;
        enc.set_width(s.width);
        enc.set_height(s.height);
        enc.set_format(ff::format::Pixel::YUV420P);
        enc.set_time_base(video_tb);
        enc.set_frame_rate(Some(ff::Rational::new(s.rate.rate as i32, s.rate.scale as i32)));
        if global_header {
            enc.set_flags(ff::codec::Flags::GLOBAL_HEADER);
        }
        // SAFETY: 未オープンのエンコーダコンテキストへの色情報の設定
        unsafe {
            let p = enc.as_mut_ptr();
            (*p).color_primaries = ff::ffi::AVColorPrimaries::AVCOL_PRI_BT709;
            (*p).color_trc = ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            (*p).colorspace = ff::ffi::AVColorSpace::AVCOL_SPC_BT709;
            (*p).color_range = ff::ffi::AVColorRange::AVCOL_RANGE_MPEG;
        }
        let mut opts = ff::Dictionary::new();
        if encoder_name == "libx264" {
            opts.set("crf", &s.crf.to_string());
            opts.set("preset", &s.preset);
        } else {
            enc.set_bit_rate((s.width as usize * s.height as usize * 4).max(2_000_000));
        }
        let video = enc.open_with(opts).map_err(err("映像エンコーダのオープン"))?;
        {
            let mut ost = octx.stream_mut(video_stream).unwrap();
            ost.set_parameters(&video);
            ost.set_time_base(video_tb);
            ost.set_avg_frame_rate(ff::Rational::new(s.rate.rate as i32, s.rate.scale as i32));
        }

        // ---- 音声 ----
        let mut audio_cfg = None;
        if s.audio_rate > 0 {
            let codec = ff::encoder::find(ff::codec::Id::AAC).ok_or_else(|| MediaError::Open("AAC エンコーダが見つかりません".into()))?;
            let stream = octx.add_stream(codec).map_err(err("音声ストリームの追加"))?.index();
            let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().audio().map_err(err("音声エンコーダ"))?;
            enc.set_rate(s.audio_rate as i32);
            enc.set_channel_layout(ff::ChannelLayout::default(2));
            enc.set_format(ff::format::Sample::F32(ff::format::sample::Type::Planar));
            enc.set_bit_rate(s.audio_bitrate);
            let time_base = ff::Rational::new(1, s.audio_rate as i32);
            enc.set_time_base(time_base);
            if global_header {
                enc.set_flags(ff::codec::Flags::GLOBAL_HEADER);
            }
            let encoder = enc.open_with(ff::Dictionary::new()).map_err(err("音声エンコーダのオープン"))?;
            let frame_size = (encoder.frame_size() as usize).max(1024);
            {
                let mut ost = octx.stream_mut(stream).unwrap();
                ost.set_parameters(&encoder);
                ost.set_time_base(time_base);
            }
            audio_cfg = Some(AudioOut { encoder, stream, time_base, frame_size, pending: Vec::new(), pts: 0 });
        }

        octx.write_header().map_err(err("ヘッダの書き込み"))?;

        // RGBA(フルレンジ) → YUV420P(BT.709・リミテッドレンジ)
        let scaler = ff::software::scaling::Context::get(
            ff::format::Pixel::RGBA,
            s.width,
            s.height,
            ff::format::Pixel::YUV420P,
            s.width,
            s.height,
            ff::software::scaling::Flags::BICUBIC,
        )
        .map_err(err("色変換の初期化"))?;
        // SAFETY: 有効な SwsContext に BT.709 の係数を設定する
        unsafe {
            let coef = ff::ffi::sws_getCoefficients(ff::ffi::SWS_CS_ITU709);
            ff::ffi::sws_setColorspaceDetails(scaler.as_ptr() as *mut _, coef, 1, coef, 0, 0, 1 << 16, 1 << 16);
        }

        Ok(Self {
            octx,
            video,
            video_stream,
            video_tb,
            scaler: Scaler(scaler),
            yuv: ff::frame::Video::new(ff::format::Pixel::YUV420P, s.width, s.height),
            rgba: ff::frame::Video::new(ff::format::Pixel::RGBA, s.width, s.height),
            frame_index: 0,
            audio: audio_cfg,
            encoder_name,
        })
    }

    /// 使っている映像エンコーダ名(libx264 など)
    pub fn video_encoder_name(&self) -> &str {
        &self.encoder_name
    }

    /// 次の 1 フレームを書き込む(RGBA8、行の詰め物なし)
    pub fn write_video(&mut self, rgba: &[u8]) -> Result<(), MediaError> {
        let (w, h) = (self.rgba.width() as usize, self.rgba.height() as usize);
        if rgba.len() != w * h * 4 {
            return Err(MediaError::Decode(format!("フレームサイズが一致しません({} バイト)", rgba.len())));
        }
        let stride = self.rgba.stride(0);
        let data = self.rgba.data_mut(0);
        for y in 0..h {
            data[y * stride..y * stride + w * 4].copy_from_slice(&rgba[y * w * 4..(y + 1) * w * 4]);
        }
        self.scaler.0.run(&self.rgba, &mut self.yuv).map_err(err("色変換"))?;
        // SAFETY: フレームに色情報を設定する
        unsafe {
            let p = self.yuv.as_mut_ptr();
            (*p).color_primaries = ff::ffi::AVColorPrimaries::AVCOL_PRI_BT709;
            (*p).color_trc = ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            (*p).colorspace = ff::ffi::AVColorSpace::AVCOL_SPC_BT709;
            (*p).color_range = ff::ffi::AVColorRange::AVCOL_RANGE_MPEG;
        }
        self.yuv.set_pts(Some(self.frame_index));
        self.frame_index += 1;
        self.video.send_frame(&self.yuv).map_err(err("映像のエンコード"))?;
        self.drain_video()
    }

    fn drain_video(&mut self) -> Result<(), MediaError> {
        let mut pkt = ff::Packet::empty();
        while self.video.receive_packet(&mut pkt).is_ok() {
            pkt.set_stream(self.video_stream);
            // 1 フレーム分の長さ(付けないと最終フレームの長さが 0 になり、尺と fps がずれる)
            pkt.set_duration(1);
            let ost_tb = self.octx.stream(self.video_stream).unwrap().time_base();
            pkt.rescale_ts(self.video_tb, ost_tb);
            pkt.write_interleaved(&mut self.octx).map_err(err("映像の書き込み"))?;
        }
        Ok(())
    }

    /// 音声を書き込む(ステレオ f32 LRLR…、長さは任意)
    pub fn write_audio(&mut self, samples: &[f32]) -> Result<(), MediaError> {
        let Some(a) = self.audio.as_mut() else { return Ok(()) };
        a.pending.extend_from_slice(samples);
        while a.pending.len() >= a.frame_size * 2 {
            let chunk: Vec<f32> = a.pending.drain(..a.frame_size * 2).collect();
            Self::encode_audio_frame(&mut self.octx, a, &chunk)?;
        }
        Ok(())
    }

    fn encode_audio_frame(octx: &mut ff::format::context::Output, a: &mut AudioOut, chunk: &[f32]) -> Result<(), MediaError> {
        let n = chunk.len() / 2;
        let mut frame = ff::frame::Audio::new(ff::format::Sample::F32(ff::format::sample::Type::Planar), n, ff::ChannelLayout::default(2));
        frame.set_rate(a.time_base.denominator() as u32);
        for ch in 0..2 {
            let plane = frame.plane_mut::<f32>(ch);
            for (i, s) in plane.iter_mut().take(n).enumerate() {
                *s = chunk[i * 2 + ch];
            }
        }
        frame.set_pts(Some(a.pts));
        a.pts += n as i64;
        a.encoder.send_frame(&frame).map_err(err("音声のエンコード"))?;
        Self::drain_audio(octx, a)
    }

    fn drain_audio(octx: &mut ff::format::context::Output, a: &mut AudioOut) -> Result<(), MediaError> {
        let mut pkt = ff::Packet::empty();
        while a.encoder.receive_packet(&mut pkt).is_ok() {
            pkt.set_stream(a.stream);
            let ost_tb = octx.stream(a.stream).unwrap().time_base();
            pkt.rescale_ts(a.time_base, ost_tb);
            pkt.write_interleaved(octx).map_err(err("音声の書き込み"))?;
        }
        Ok(())
    }

    /// 残りを書き出してファイルを閉じる
    pub fn finish(mut self) -> Result<(), MediaError> {
        self.video.send_eof().map_err(err("映像の終端"))?;
        self.drain_video()?;
        if let Some(mut a) = self.audio.take() {
            if !a.pending.is_empty() {
                let rest = std::mem::take(&mut a.pending);
                Self::encode_audio_frame(&mut self.octx, &mut a, &rest)?;
            }
            a.encoder.send_eof().map_err(err("音声の終端"))?;
            Self::drain_audio(&mut self.octx, &mut a)?;
        }
        self.octx.write_trailer().map_err(err("トレーラの書き込み"))?;
        Ok(())
    }
}
