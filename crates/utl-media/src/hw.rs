//! ハードウェアデコード(VA-API など)のデバイス管理。
//!
//! デバイスはプロセスで 1 つだけ作り、全デコーダで共有する。作れなければソフトウェアデコードに戻る。
//! デコーダがハードウェアに対応していない形式(4:4:4 など)の場合も、FFmpeg が自動的にソフトウェアへ戻す。

use crate::HwDecode;
use ffmpeg_next as ff;
use ff::ffi;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// av_hwdevice_ctx_create で作ったデバイス(プロセス終了まで保持する)
struct Device(*mut ffi::AVBufferRef);
// SAFETY: AVHWDeviceContext はスレッド間で共有できる(参照カウントで管理され、FFmpeg 側で排他される)
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Vaapi,
    Vulkan,
}

impl Kind {
    fn device_type(self) -> ffi::AVHWDeviceType {
        match self {
            Kind::Vaapi => ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            Kind::Vulkan => ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN,
        }
    }

    pub(crate) fn pix_fmt(self) -> ffi::AVPixelFormat {
        match self {
            Kind::Vaapi => ffi::AVPixelFormat::AV_PIX_FMT_VAAPI,
            Kind::Vulkan => ffi::AVPixelFormat::AV_PIX_FMT_VULKAN,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Kind::Vaapi => "VA-API",
            Kind::Vulkan => "Vulkan",
        }
    }

    pub(crate) fn of(mode: HwDecode) -> Option<Kind> {
        match mode {
            HwDecode::Off => None,
            HwDecode::Auto => Some(Kind::Vaapi),
            HwDecode::Vulkan => Some(Kind::Vulkan),
        }
    }
}

fn devices() -> &'static Mutex<HashMap<Kind, Result<Device, String>>> {
    static DEVICES: OnceLock<Mutex<HashMap<Kind, Result<Device, String>>>> = OnceLock::new();
    DEVICES.get_or_init(Default::default)
}

/// デバイスへの新しい参照(呼び出し側が所有する)。作れなければエラー文
pub(crate) fn device_ref(kind: Kind) -> Result<*mut ffi::AVBufferRef, String> {
    let mut map = devices().lock().unwrap();
    let entry = map.entry(kind).or_insert_with(|| create(kind));
    match entry {
        // SAFETY: 有効なデバイスの参照カウントを増やす
        Ok(d) => {
            let r = unsafe { ffi::av_buffer_ref(d.0) };
            if r.is_null() { Err("メモリ不足".into()) } else { Ok(r) }
        }
        Err(e) => Err(e.clone()),
    }
}

/// デバイスの状態(設定画面の表示用)。まだ作っていなければ作ってみる
pub(crate) fn status(kind: Kind) -> Result<(), String> {
    device_ref(kind).map(|r| {
        let mut r = r;
        // SAFETY: device_ref が返した参照を手放す
        unsafe { ffi::av_buffer_unref(&mut r) };
    })
}

fn create(kind: Kind) -> Result<Device, String> {
    // 使う描画デバイスを環境変数で指定できる(例: /dev/dri/renderD129)
    let path = (kind == Kind::Vaapi).then(|| std::env::var("UTL_VAAPI_DEVICE").ok()).flatten();
    let cpath = path.as_deref().map(std::ffi::CString::new).transpose().map_err(|e| e.to_string())?;
    let mut buf: *mut ffi::AVBufferRef = std::ptr::null_mut();
    // SAFETY: 出力ポインタとデバイス名(NULL 可)を渡す
    let r = unsafe {
        ffi::av_hwdevice_ctx_create(
            &mut buf,
            kind.device_type(),
            cpath.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            std::ptr::null_mut(),
            0,
        )
    };
    if r < 0 || buf.is_null() {
        return Err(format!("{} デバイスを初期化できません({})", kind.label(), ff::Error::from(r)));
    }
    Ok(Device(buf))
}

/// コーデックが、このデバイス種別でのデコードに対応しているか
pub(crate) fn codec_supports(codec: *const ffi::AVCodec, kind: Kind) -> bool {
    for i in 0.. {
        // SAFETY: 範囲外なら NULL が返る
        let cfg = unsafe { ffi::avcodec_get_hw_config(codec, i) };
        if cfg.is_null() {
            return false;
        }
        // SAFETY: NULL でない設定を読む
        let cfg = unsafe { &*cfg };
        if cfg.device_type == kind.device_type() && (cfg.methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32) != 0 {
            return true;
        }
    }
    false
}

/// デコーダの出力形式の選択。`opaque` に入れたハードウェア形式があれば選び、なければ既定(ソフトウェア)。
/// ハードウェアの初期化に失敗した場合、FFmpeg はその形式を除いて再びこれを呼ぶ
pub(crate) unsafe extern "C" fn get_format(ctx: *mut ffi::AVCodecContext, fmts: *const ffi::AVPixelFormat) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg から渡される、AV_PIX_FMT_NONE で終わる配列と有効なコンテキスト
    unsafe {
        let wanted = (*ctx).opaque as usize as i32;
        let mut p = fmts;
        while *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p as i32 == wanted {
                return *p;
            }
            p = p.add(1);
        }
        ffi::avcodec_default_get_format(ctx, fmts)
    }
}

/// ハードウェア上のフレームを CPU 側(NV12 など)へ写す。ソフトウェアのフレームならそのまま返す
pub(crate) fn download(frame: ff::frame::Video) -> Result<ff::frame::Video, String> {
    // SAFETY: 有効なフレームの hw_frames_ctx を確かめる
    let on_gpu = unsafe { !(*frame.as_ptr()).hw_frames_ctx.is_null() };
    if !on_gpu {
        return Ok(frame);
    }
    let mut sw = ff::frame::Video::empty();
    // SAFETY: 空のフレームへ転送し、時刻・色情報などをコピーする
    unsafe {
        let r = ffi::av_hwframe_transfer_data(sw.as_mut_ptr(), frame.as_ptr(), 0);
        if r < 0 {
            return Err(format!("GPU からの転送に失敗: {}", ff::Error::from(r)));
        }
        ffi::av_frame_copy_props(sw.as_mut_ptr(), frame.as_ptr());
    }
    Ok(sw)
}
