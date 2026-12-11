//! プロキシを作り、元の動画と同じ時刻で同じ絵が得られるかを確かめる。
#![cfg(feature = "ffmpeg")]

use std::path::PathBuf;
use std::process::Command;
use utl_media::proxy::{create_proxy, find_proxy, proxy_file_name};

fn tmp(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// 赤成分 = フレーム番号 * 4 の 1280x720・2 秒の動画。`extra` で形式を変える
fn make_clip(name: &str, extra: &[&str]) -> Option<PathBuf> {
    let path = tmp(name);
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=1280x720:r=30:d=2,format=rgb24,geq=r='N*4':g=0:b=0"])
        .args(["-c:v", "libx264", "-g", "30", "-bf", "2", "-pix_fmt", "yuv420p", "-crf", "10"])
        .args(extra)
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

fn check(name: &str, extra: &[&str]) {
    let Some(src) = make_clip(name, extra) else {
        eprintln!("ffmpeg コマンドが無いためスキップ");
        return;
    };
    let dir = tmp("proxies");
    let dst = dir.join(proxy_file_name(&src).unwrap());
    let _ = std::fs::remove_file(&dst);
    let mut last = 0.0;
    create_proxy(&src, &dst, 540, &mut |r| {
        assert!(r >= last, "進捗が戻った");
        last = r;
        true
    })
    .unwrap();
    assert_eq!(last, 1.0);
    assert_eq!(find_proxy(&dir, &src), Some(dst.clone()));
    assert!(!dst.with_extension("part").exists());

    let backend = utl_media::default_backend();
    let info = backend.probe(&dst).unwrap();
    assert_eq!((info.width, info.height), (960, 540));
    assert!(!info.has_audio);
    let mut a = backend.open_video(&src).unwrap();
    let mut b = backend.open_video(&dst).unwrap();
    // 前方・後方・飛び飛びのアクセスで、同じ時刻の絵が一致すること
    for k in [0u32, 1, 29, 30, 45, 59, 10, 3, 50] {
        let t = k as f64 / 30.0;
        let (fa, fb) = (a.frame_at(t).unwrap(), b.frame_at(t).unwrap());
        assert!((fa.time - fb.time).abs() < 1e-3, "{name} {k}: 時刻 {} != {}", fa.time, fb.time);
        assert!((red_of(&fa) - red_of(&fb)).abs() <= 6, "{name} {k}: 赤 {} != {}", red_of(&fa), red_of(&fb));
    }
}

#[test]
fn proxy_matches_source_mp4() {
    check("proxy_src.mp4", &[]);
}

/// 先頭の時刻が 0 でない素材(MPEG-TS)
#[test]
fn proxy_matches_source_ts() {
    check("proxy_src.ts", &[]);
}

#[test]
fn cancel_leaves_nothing() {
    let Some(src) = make_clip("proxy_cancel.mp4", &[]) else { return };
    let dst = tmp("proxies").join("cancelled.mp4");
    let r = create_proxy(&src, &dst, 540, &mut |r| r < 0.3);
    assert!(r.is_err());
    assert!(!dst.exists() && !dst.with_extension("part").exists());
}

/// 回転情報(display matrix)付きの素材: 縦横を入れ替えて読み、プロキシにも回転を引き継ぐ
#[test]
fn rotated_source_and_proxy() {
    let Some(plain) = make_clip("rot_plain.mp4", &[]) else { return };
    let src = tmp("rot_src.mp4");
    let ok = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-display_rotation", "90", "-i"])
        .arg(&plain)
        .args(["-c", "copy"])
        .arg(&src)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg が -display_rotation に対応していないためスキップ");
        return;
    }
    let backend = utl_media::default_backend();
    let info = backend.probe(&src).unwrap();
    assert_eq!((info.width, info.height), (720, 1280));
    let f = backend.open_video(&src).unwrap().frame_at(0.5).unwrap();
    assert_eq!((f.width, f.height), (720, 1280));

    let dst = tmp("proxies").join(proxy_file_name(&src).unwrap());
    let _ = std::fs::remove_file(&dst);
    create_proxy(&src, &dst, 540, &mut |_| true).unwrap();
    let info = backend.probe(&dst).unwrap();
    assert_eq!((info.width, info.height), (540, 960), "プロキシに回転が引き継がれていない");
    let f = backend.open_video(&dst).unwrap().frame_at(0.5).unwrap();
    assert_eq!((f.width, f.height), (540, 960));
}
