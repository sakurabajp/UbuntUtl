//! 動画ファイルの書き出し(MP4: H.264 + AAC / MOV: ProRes + AAC / WebM: VP9 + Opus)。
//!
//! 映像は RGBA8(sRGB)を 1 フレームずつ、音声はステレオ f32(LRLR…)を任意の長さで渡す。
//! 色変換は BT.709・リミテッドレンジで行い、ストリームにも色情報を書き込む。
//!
//! 映像エンコーダは x264(ソフトウェア)のほか、VA-API・NVENC(ハードウェア)を選べる。
//! ハードウェアが使えなければ x264 に戻り、その旨を [`Mp4Writer::fallback_note`] で知らせる。

use crate::hw;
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
    /// x264 のプリセット(ultrafast 〜 veryslow)。NVENC では近い速度のプリセットに読み替える
    pub preset: String,
    pub audio_bitrate: usize,
    /// 映像エンコーダ(MP4 のときだけ使う)
    pub encoder: VideoEncoder,
    pub format: OutputFormat,
    /// 透過付きで書き出す(MOV / WebM のみ。`write_video` にはストレートアルファの RGBA を渡す)
    pub transparent: bool,
    /// 映像のビットレート(kbps)。指定すると CRF の代わりにこれを目安にする(ProRes は対象外)
    pub bitrate_kbps: Option<u32>,
}

/// 出力形式
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    /// MP4(H.264 + AAC)
    Mp4,
    /// MOV(ProRes 422 HQ / 透過なら 4444 + AAC)。編集ソフトへの受け渡し向け
    MovProRes,
    /// WebM(VP9 + Opus)。透過に対応
    WebmVp9,
}

impl OutputFormat {
    pub const ALL: [OutputFormat; 3] = [OutputFormat::Mp4, OutputFormat::MovProRes, OutputFormat::WebmVp9];

    pub fn label(self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "MP4(H.264)",
            OutputFormat::MovProRes => "MOV(ProRes・透過可)",
            OutputFormat::WebmVp9 => "WebM(VP9・透過可)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "mp4",
            OutputFormat::MovProRes => "mov",
            OutputFormat::WebmVp9 => "webm",
        }
    }

    pub fn key(self) -> &'static str {
        self.extension()
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.key() == s.trim().to_ascii_lowercase())
    }

    /// 拡張子から(mp4 / mov / webm)
    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension().and_then(|e| Self::parse(&e.to_string_lossy()))
    }

    pub fn supports_alpha(self) -> bool {
        self != OutputFormat::Mp4
    }

    /// 画質(CRF)・速度(プリセット)の指定が効くか(ProRes は固定)
    pub fn uses_crf(self) -> bool {
        self != OutputFormat::MovProRes
    }
}

/// 映像エンコーダの選択
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoEncoder {
    /// libx264(ソフトウェア。高画質・確実)
    X264,
    /// 使えるハードウェアを順に試す(NVENC → VA-API → x264)
    Auto,
    Vaapi,
    Nvenc,
}

impl VideoEncoder {
    pub const ALL: [VideoEncoder; 4] = [VideoEncoder::X264, VideoEncoder::Auto, VideoEncoder::Vaapi, VideoEncoder::Nvenc];

    pub fn label(self) -> &'static str {
        match self {
            VideoEncoder::X264 => "x264(ソフトウェア)",
            VideoEncoder::Auto => "自動(ハードウェア優先)",
            VideoEncoder::Vaapi => "VA-API(Intel/AMD)",
            VideoEncoder::Nvenc => "NVENC(NVIDIA)",
        }
    }

    /// 設定ファイル・コマンドライン用の名前
    pub fn key(self) -> &'static str {
        match self {
            VideoEncoder::X264 => "x264",
            VideoEncoder::Auto => "auto",
            VideoEncoder::Vaapi => "vaapi",
            VideoEncoder::Nvenc => "nvenc",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.key() == s.trim().to_ascii_lowercase())
    }

    /// 試す順
    fn candidates(self) -> &'static [VideoEncoder] {
        match self {
            VideoEncoder::X264 => &[VideoEncoder::X264],
            VideoEncoder::Auto => &[VideoEncoder::Nvenc, VideoEncoder::Vaapi, VideoEncoder::X264],
            VideoEncoder::Vaapi => &[VideoEncoder::Vaapi, VideoEncoder::X264],
            VideoEncoder::Nvenc => &[VideoEncoder::Nvenc, VideoEncoder::X264],
        }
    }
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
            encoder: VideoEncoder::X264,
            format: OutputFormat::Mp4,
            transparent: false,
            bitrate_kbps: None,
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
    /// エンコーダの入力が左右別々の面(AAC)か、交互(Opus)か
    planar: bool,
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
    /// VA-API のとき、エンコーダへ渡すフレームのプール
    hw_frames: Option<HwFrames>,
    /// 選んだハードウェアエンコーダが使えず、x264 に戻したときの説明
    fallback_note: Option<String>,
}

// SAFETY: 出力コンテキスト・エンコーダは Mp4Writer が単独で所有し、&mut 経由でのみ使う
unsafe impl Send for Mp4Writer {}

/// 優先順に H.264 ソフトウェアエンコーダを探す
fn find_h264() -> Option<ff::Codec> {
    ["libx264", "libopenh264"]
        .iter()
        .find_map(|n| ff::encoder::find_by_name(n))
        .or_else(|| ff::encoder::find(ff::codec::Id::H264))
}

/// VA-API のフレームプール(av_hwframe_ctx_alloc の参照を所有する)
struct HwFrames(*mut ff::ffi::AVBufferRef);
// SAFETY: 参照カウントで管理されるバッファで、Mp4Writer からのみ使う
unsafe impl Send for HwFrames {}

impl Drop for HwFrames {
    fn drop(&mut self) {
        // SAFETY: 所有している参照を手放す
        unsafe { ff::ffi::av_buffer_unref(&mut self.0) };
    }
}

fn vaapi_frames(width: u32, height: u32) -> Result<HwFrames, String> {
    let mut dev = hw::device_ref(hw::Kind::Vaapi)?;
    // SAFETY: デバイス参照からフレームプールを作り、NV12 の VA サーフェスとして初期化する
    unsafe {
        let frames = ff::ffi::av_hwframe_ctx_alloc(dev);
        ff::ffi::av_buffer_unref(&mut dev);
        if frames.is_null() {
            return Err("フレームプールを作れません".into());
        }
        let frames = HwFrames(frames);
        let fc = (*frames.0).data as *mut ff::ffi::AVHWFramesContext;
        (*fc).format = ff::ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;
        (*fc).sw_format = ff::ffi::AVPixelFormat::AV_PIX_FMT_NV12;
        (*fc).width = width as i32;
        (*fc).height = height as i32;
        (*fc).initial_pool_size = 20;
        let r = ff::ffi::av_hwframe_ctx_init(frames.0);
        if r < 0 {
            return Err(format!("フレームプールを初期化できません({})", ff::Error::from(r)));
        }
        Ok(frames)
    }
}

/// x264 のプリセット名 → NVENC のプリセット(p1 = 最速 〜 p7 = 最高画質)
fn nvenc_preset(x264: &str) -> &'static str {
    match x264 {
        "ultrafast" | "superfast" => "p1",
        "veryfast" => "p2",
        "faster" | "fast" => "p3",
        "medium" => "p4",
        "slow" => "p5",
        "slower" => "p6",
        _ => "p7",
    }
}

struct OpenedVideo {
    encoder: ff::encoder::Video,
    codec: ff::Codec,
    /// RGBA から変換する先の形式(VA-API では NV12、それ以外は YUV420P)
    sw_format: ff::format::Pixel,
    hw_frames: Option<HwFrames>,
}

/// x264 のプリセット名 → libvpx-vp9 の cpu-used(大きいほど速い)
fn vp9_speed(x264: &str) -> &'static str {
    match x264 {
        "ultrafast" | "superfast" | "veryfast" => "5",
        "faster" | "fast" => "4",
        "medium" => "2",
        "slow" => "1",
        _ => "0",
    }
}

fn open_video_encoder(kind: VideoEncoder, s: &EncodeSettings, global_header: bool) -> Result<OpenedVideo, String> {
    let codec = match (s.format, kind) {
        (OutputFormat::MovProRes, _) => ff::encoder::find_by_name("prores_ks"),
        (OutputFormat::WebmVp9, _) => ff::encoder::find_by_name("libvpx-vp9"),
        (OutputFormat::Mp4, VideoEncoder::X264 | VideoEncoder::Auto) => find_h264(),
        (OutputFormat::Mp4, VideoEncoder::Vaapi) => ff::encoder::find_by_name("h264_vaapi"),
        (OutputFormat::Mp4, VideoEncoder::Nvenc) => ff::encoder::find_by_name("h264_nvenc"),
    }
    .ok_or_else(|| "この FFmpeg には含まれていません".to_string())?;
    let name = codec.name().to_string();
    let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().video().map_err(|e| e.to_string())?;
    enc.set_width(s.width);
    enc.set_height(s.height);
    enc.set_time_base(ff::Rational::new(s.rate.scale as i32, s.rate.rate as i32));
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
    let mut sw_format = ff::format::Pixel::YUV420P;
    let mut hw_frames = None;
    let alpha = s.transparent && s.format.supports_alpha();
    match (s.format, kind) {
        (OutputFormat::MovProRes, _) => {
            sw_format = if alpha { ff::format::Pixel::YUVA444P10LE } else { ff::format::Pixel::YUV422P10LE };
            enc.set_format(sw_format);
            opts.set("profile", if alpha { "4444" } else { "hq" });
            opts.set("vendor", "apl0");
        }
        (OutputFormat::WebmVp9, _) => {
            sw_format = if alpha { ff::format::Pixel::YUVA420P } else { ff::format::Pixel::YUV420P };
            enc.set_format(sw_format);
            match s.bitrate_kbps {
                Some(b) => enc.set_bit_rate(b as usize * 1000),
                None => {
                    // CRF の範囲は 0〜63(x264 の 0〜51 から読み替える)
                    opts.set("crf", &((u32::from(s.crf) * 63 / 51).min(63)).to_string());
                    opts.set("b", "0");
                }
            }
            opts.set("row-mt", "1");
            opts.set("deadline", "good");
            opts.set("cpu-used", vp9_speed(&s.preset));
        }
        (OutputFormat::Mp4, VideoEncoder::X264 | VideoEncoder::Auto) => {
            enc.set_format(sw_format);
            if let Some(b) = s.bitrate_kbps {
                enc.set_bit_rate(b as usize * 1000);
                if name == "libx264" {
                    opts.set("preset", &s.preset);
                }
            } else if name == "libx264" {
                opts.set("crf", &s.crf.to_string());
                opts.set("preset", &s.preset);
            } else {
                enc.set_bit_rate((s.width as usize * s.height as usize * 4).max(2_000_000));
            }
        }
        (OutputFormat::Mp4, VideoEncoder::Nvenc) => {
            enc.set_format(sw_format);
            opts.set("preset", nvenc_preset(&s.preset));
            opts.set("rc", "vbr");
            match s.bitrate_kbps {
                Some(b) => enc.set_bit_rate(b as usize * 1000),
                None => {
                    // CRF に近い固定品質(cq)。0 だと自動になるので 1 以上にする
                    opts.set("cq", &s.crf.max(1).to_string());
                    opts.set("b", "0");
                }
            }
        }
        (OutputFormat::Mp4, VideoEncoder::Vaapi) => {
            let frames = vaapi_frames(s.width, s.height)?;
            enc.set_format(ff::format::Pixel::VAAPI);
            // CRF と同じくらいの画質になる固定 QP(x264 の CRF より少し大きめの値が釣り合う)
            let qp = (i32::from(s.crf) + 2).clamp(1, 51);
            // SAFETY: フレームプールへの新しい参照をエンコーダに渡す
            unsafe {
                let p = enc.as_mut_ptr();
                (*p).hw_frames_ctx = ff::ffi::av_buffer_ref(frames.0);
                (*p).global_quality = qp;
            }
            match s.bitrate_kbps {
                Some(b) => {
                    enc.set_bit_rate(b as usize * 1000);
                    opts.set("rc_mode", "VBR");
                }
                None => {
                    opts.set("rc_mode", "CQP");
                    opts.set("qp", &qp.to_string());
                }
            }
            sw_format = ff::format::Pixel::NV12;
            hw_frames = Some(frames);
        }
    }
    let encoder = enc.open_with(opts).map_err(|e| match kind {
        VideoEncoder::Nvenc if s.format == OutputFormat::Mp4 => format!("{e}。NVIDIA の GPU とドライバ(libcuda)が必要です"),
        _ => e.to_string(),
    })?;
    Ok(OpenedVideo { encoder, codec, sw_format, hw_frames })
}

impl Mp4Writer {
    pub fn create(path: &Path, s: &EncodeSettings) -> Result<Self, MediaError> {
        ff::init().map_err(err("FFmpeg の初期化"))?;
        if !s.width.is_multiple_of(2) || !s.height.is_multiple_of(2) {
            return Err(MediaError::Open(format!("画像サイズは縦横とも偶数にしてください({}x{})", s.width, s.height)));
        }
        let mut octx = ff::format::output(path).map_err(|e| MediaError::Open(format!("{}: {e}", path.display())))?;
        let global_header = octx.format().flags().contains(ff::format::Flags::GLOBAL_HEADER);

        // ---- 映像 ----(使えるものを順に試す)
        let mut failures = Vec::new();
        let mut opened = None;
        let candidates = if s.format == OutputFormat::Mp4 { s.encoder.candidates() } else { &[VideoEncoder::X264] };
        for &cand in candidates {
            match open_video_encoder(cand, s, global_header) {
                Ok(o) => {
                    opened = Some(o);
                    break;
                }
                Err(e) => failures.push(format!("{}: {e}", cand.label())),
            }
        }
        let OpenedVideo { encoder: video, codec, sw_format, hw_frames } =
            opened.ok_or_else(|| MediaError::Open(format!("映像エンコーダを開けません({})", failures.join(" / "))))?;
        let encoder_name = codec.name().to_string();
        // 明示的に選んだハードウェアが使えなかったときだけ知らせる(自動では想定内)
        let fallback_note = (s.format == OutputFormat::Mp4 && s.encoder != VideoEncoder::Auto && !failures.is_empty())
            .then(|| format!("{} を使えなかったため {encoder_name} で書き出しました({})", s.encoder.label(), failures.join(" / ")));
        let video_tb = ff::Rational::new(s.rate.scale as i32, s.rate.rate as i32);
        let video_stream = {
            let mut ost = octx.add_stream(codec).map_err(err("映像ストリームの追加"))?;
            ost.set_parameters(&video);
            ost.set_time_base(video_tb);
            ost.set_avg_frame_rate(ff::Rational::new(s.rate.rate as i32, s.rate.scale as i32));
            ost.index()
        };

        // ---- 音声 ----
        let mut audio_cfg = None;
        if s.audio_rate > 0 {
            // WebM は Opus(48kHz 固定)、それ以外は AAC
            let opus = s.format == OutputFormat::WebmVp9;
            let codec = if opus {
                if s.audio_rate != 48000 {
                    return Err(MediaError::Open("WebM の音声(Opus)は 48000Hz のみ対応です(プロジェクト設定で変更するか、音声なしで出力してください)".into()));
                }
                ff::encoder::find_by_name("libopus").ok_or_else(|| MediaError::Open("Opus エンコーダが見つかりません".into()))?
            } else {
                ff::encoder::find(ff::codec::Id::AAC).ok_or_else(|| MediaError::Open("AAC エンコーダが見つかりません".into()))?
            };
            let planar = !opus;
            let stream = octx.add_stream(codec).map_err(err("音声ストリームの追加"))?.index();
            let mut enc = ff::codec::context::Context::new_with_codec(codec).encoder().audio().map_err(err("音声エンコーダ"))?;
            enc.set_rate(s.audio_rate as i32);
            enc.set_channel_layout(ff::ChannelLayout::default(2));
            enc.set_format(ff::format::Sample::F32(if planar { ff::format::sample::Type::Planar } else { ff::format::sample::Type::Packed }));
            enc.set_bit_rate(s.audio_bitrate);
            let time_base = ff::Rational::new(1, s.audio_rate as i32);
            enc.set_time_base(time_base);
            if global_header {
                enc.set_flags(ff::codec::Flags::GLOBAL_HEADER);
            }
            let encoder = enc.open_with(ff::Dictionary::new()).map_err(err("音声エンコーダのオープン"))?;
            let frame_size = match encoder.frame_size() as usize {
                0 => 1024,
                n => n,
            };
            {
                let mut ost = octx.stream_mut(stream).unwrap();
                ost.set_parameters(&encoder);
                ost.set_time_base(time_base);
            }
            audio_cfg = Some(AudioOut { encoder, stream, time_base, frame_size, planar, pending: Vec::new(), pts: 0 });
        }

        octx.write_header().map_err(err("ヘッダの書き込み"))?;

        // RGBA(フルレンジ) → YUV420P / NV12(BT.709・リミテッドレンジ)
        let scaler = ff::software::scaling::Context::get(
            ff::format::Pixel::RGBA,
            s.width,
            s.height,
            sw_format,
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
            yuv: ff::frame::Video::new(sw_format, s.width, s.height),
            rgba: ff::frame::Video::new(ff::format::Pixel::RGBA, s.width, s.height),
            frame_index: 0,
            audio: audio_cfg,
            encoder_name,
            hw_frames,
            fallback_note,
        })
    }

    /// 使っている映像エンコーダ名(libx264 / h264_vaapi / h264_nvenc など)
    pub fn video_encoder_name(&self) -> &str {
        &self.encoder_name
    }

    /// 選んだハードウェアエンコーダが使えず、別のもので書き出しているときの説明
    pub fn fallback_note(&self) -> Option<&str> {
        self.fallback_note.as_deref()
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
        match &self.hw_frames {
            None => self.video.send_frame(&self.yuv).map_err(err("映像のエンコード"))?,
            Some(frames) => {
                // VA-API: プールから GPU 上のフレームを取り、NV12 を転送して渡す
                let mut hw = ff::frame::Video::empty();
                // SAFETY: 有効なプールと、同じ大きさ・形式の CPU フレームを使う
                unsafe {
                    let r = ff::ffi::av_hwframe_get_buffer(frames.0, hw.as_mut_ptr(), 0);
                    if r < 0 {
                        return Err(MediaError::Decode(format!("GPU フレームの確保に失敗: {}", ff::Error::from(r))));
                    }
                    let r = ff::ffi::av_hwframe_transfer_data(hw.as_mut_ptr(), self.yuv.as_ptr(), 0);
                    if r < 0 {
                        return Err(MediaError::Decode(format!("GPU への転送に失敗: {}", ff::Error::from(r))));
                    }
                    ff::ffi::av_frame_copy_props(hw.as_mut_ptr(), self.yuv.as_ptr());
                }
                self.video.send_frame(&hw).map_err(err("映像のエンコード"))?;
            }
        }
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
        let kind = if a.planar { ff::format::sample::Type::Planar } else { ff::format::sample::Type::Packed };
        let mut frame = ff::frame::Audio::new(ff::format::Sample::F32(kind), n, ff::ChannelLayout::default(2));
        frame.set_rate(a.time_base.denominator() as u32);
        if a.planar {
            for ch in 0..2 {
                let plane = frame.plane_mut::<f32>(ch);
                for (i, s) in plane.iter_mut().take(n).enumerate() {
                    *s = chunk[i * 2 + ch];
                }
            }
        } else {
            // 交互(LRLR…)のまま 1 面に入れる
            let data = frame.data_mut(0);
            for (i, v) in chunk.iter().enumerate() {
                data[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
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
