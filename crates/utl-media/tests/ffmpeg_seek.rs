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

/// 44.1kHz モノラルの 1 秒の正弦波を、48kHz ステレオで取り出せること
#[test]
fn decode_audio_resampled() {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_sine.m4a");
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=44100:duration=1", "-ac", "1", "-c:a", "aac"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return;
    }
    let backend = utl_media::default_backend();
    let mut samples = Vec::new();
    backend
        .decode_audio(&path, 48000, &mut |chunk| {
            samples.extend_from_slice(chunk);
            true
        })
        .unwrap();
    let frames = samples.len() / 2;
    assert!((frames as i64 - 48000).abs() < 2048, "frames={frames}");
    // 左右が同じで、振幅がある(sine は振幅 1/8。モノラル→ステレオで -3dB され約 0.088)
    let mid = &samples[48000..48000 + 2000];
    let peak = mid.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - 0.0884).abs() < 0.01, "peak={peak}");
    assert!(mid.chunks_exact(2).all(|lr| (lr[0] - lr[1]).abs() < 1e-4));
}

/// 先読みしたフレームがキャッシュに入り、次の要求で即座に返ること
#[test]
fn frame_server_prefetch() {
    let Some(clip) = make_clip() else { return };
    let server = utl_media::FrameServer::new(utl_media::default_backend());
    let upcoming: Vec<f64> = (1..=10).map(|k| k as f64 / 30.0).collect();
    server.get_with_prefetch(7, &clip, 0.0, &upcoming);
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        // 要求していない先のフレームが、先読みでキャッシュに入っている
        if let Some(f) = server.peek(&clip, 10.0 / 30.0)
            && (red_of(&f) - 20).abs() <= 3
        {
            return;
        }
    }
    panic!("先読みされませんでした");
}
