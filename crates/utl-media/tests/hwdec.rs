//! ハードウェアデコードの設定ごとに、正しいフレームが得られること。
//! ハードウェアが使えない環境では、ソフトウェアへ戻ることを確かめる。
//! (設定はプロセス全体に効くので、このファイルのテストは 1 つにまとめる)
#![cfg(feature = "ffmpeg")]

use std::path::PathBuf;
use std::process::Command;
use utl_media::{hw_decode_status, hw_decoded_frames, set_hw_decode, HwDecode};

fn red_of(f: &utl_media::VideoFrame) -> i32 {
    let c = (f.width * (f.height / 2) + f.width / 2) as usize * 4;
    f.rgba[c] as i32
}

#[test]
fn every_mode_decodes_correct_frames() {
    // ハードウェアが対応しやすい 4:2:0・8bit の H.264(赤 = フレーム番号 * 4)
    let clip = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_hwdec.mp4");
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=320x240:r=30:d=2,format=rgb24,geq=r='N*4':g=0:b=0",
            "-c:v", "libx264", "-g", "15", "-pix_fmt", "yuv420p", "-crf", "8"])
        .arg(&clip)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return;
    }
    for mode in [HwDecode::Auto, HwDecode::Vulkan, HwDecode::Off] {
        set_hw_decode(mode);
        eprintln!("{mode:?}: {}", hw_decode_status());
        let before = hw_decoded_frames();
        let backend = utl_media::default_backend();
        let mut v = backend.open_video(&clip).unwrap();
        for k in [0u32, 1, 2, 40, 41, 20, 59, 5] {
            let f = v.frame_at(k as f64 / 30.0).unwrap();
            assert_eq!((f.width, f.height), (320, 240));
            let red = red_of(&f);
            assert!((red - (k * 4) as i32).abs() <= 6, "{mode:?} {k}: red={red}");
        }
        eprintln!("  ハードウェアでデコードしたフレーム: {}", hw_decoded_frames() - before);
        if mode == HwDecode::Off {
            assert_eq!(hw_decoded_frames(), before);
        }
    }
    set_hw_decode(HwDecode::Auto);
}
