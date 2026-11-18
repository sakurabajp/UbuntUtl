//! 実際に FFmpeg で動画を生成し、フレーム精度でシークできるか確認する。
//! `ffmpeg` コマンドが無い環境ではスキップする。
#![cfg(feature = "ffmpeg")]

use std::path::PathBuf;
use std::process::Command;

/// 各フレームの赤成分 = フレーム番号 * 2 となる 4 秒・30fps の動画(GOP 30)
fn make_clip() -> Option<PathBuf> {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_seek_test.mp4");
    if path.exists() {
        return Some(path);
    }
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=64x64:r=30:d=4,format=rgb24,geq=r='N*2':g=0:b=0",
            "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv444p", "-qp", "0"])
        .arg(&path)
        .status()
        .ok()?
        .success();
    ok.then_some(path)
}

fn red_of(f: &utl_media::VideoFrame) -> i32 {
    let c = (f.width * (f.height / 2) + f.width / 2) as usize * 4;
    f.rgba[c] as i32
}

#[test]
fn frame_accurate_seek() {
    let Some(clip) = make_clip() else {
        eprintln!("ffmpeg コマンドが無いためスキップ");
        return;
    };
    let backend = utl_media::default_backend();
    let info = backend.probe(&clip).unwrap();
    assert_eq!((info.width, info.height), (64, 64));
    assert!((info.fps() - 30.0).abs() < 0.01);
    assert!((info.duration_secs.unwrap() - 4.0).abs() < 0.1);

    let mut v = backend.open_video(&clip).unwrap();
    // ランダムアクセス(前後に飛ぶ)・連続アクセス・キーフレーム直前
    for n in [0u32, 1, 2, 59, 29, 30, 31, 100, 5, 6, 7, 8, 119] {
        let f = v.frame_at(n as f64 / 30.0).unwrap();
        let expect = (n * 2) as i32;
        assert!((red_of(&f) - expect).abs() <= 3, "frame {n}: red={} expect={expect}", red_of(&f));
    }
    // 終端を越えたら最後のフレーム
    let f = v.frame_at(10.0).unwrap();
    assert!((red_of(&f) - 238).abs() <= 3);
}

#[test]
fn frame_server_delivers() {
    let Some(clip) = make_clip() else { return };
    let server = utl_media::FrameServer::new(utl_media::default_backend());
    assert!(server.get(1, &clip, 1.0).is_none());
    for _ in 0..200 {
        if let Some(f) = server.get(1, &clip, 1.0) {
            assert!((red_of(&f) - 60).abs() <= 3);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("フレームが届きませんでした");
}
