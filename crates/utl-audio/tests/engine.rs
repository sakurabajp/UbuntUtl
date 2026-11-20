//! 実際の出力デバイスで、再生位置(基準クロック)が実時間どおりに進むこと。
//! 無音のプロジェクトを再生するので音は出ない。デバイスが無い環境ではスキップ。

use std::sync::Arc;
use std::time::{Duration, Instant};
use utl_audio::{AudioEngine, AudioLibrary};
use utl_core::{Project, ProjectSettings};

#[test]
fn clock_advances_in_real_time() {
    let lib = Arc::new(AudioLibrary::new(Arc::new(utl_media::NullBackend), 48000));
    let engine = match AudioEngine::new(lib) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("音声デバイスが無いためスキップ: {e}");
            return;
        }
    };
    let project = Arc::new(Project::new(ProjectSettings::default()));
    engine.play(project, 10.0);
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(600));
    let elapsed = t0.elapsed().as_secs_f64();
    let pos = engine.position_secs();
    engine.stop();
    // 出力遅延の分だけ遅れるが、実時間から大きくずれない
    assert!(pos >= 10.0 && (pos - 10.0 - elapsed).abs() < 0.25, "pos={pos} elapsed={elapsed}");

    // 位置を移動して再生し直せる
    engine.play(Arc::new(Project::new(ProjectSettings::default())), 3.0);
    std::thread::sleep(Duration::from_millis(200));
    let pos = engine.position_secs();
    assert!((3.0..3.5).contains(&pos), "pos={pos}");
}

/// FFmpeg で音声ファイルをデコードし、プロジェクトの音声オブジェクトとしてミックスできること
#[test]
fn decode_and_mix_file() {
    use utl_core::{ObjectKind, TimelineObject, Value};
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_mix_sine.wav");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=500:sample_rate=48000:duration=2"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return;
    }
    let lib = Arc::new(AudioLibrary::new(utl_media::default_backend(), 48000));
    let clip = lib.clip(&path);
    let t0 = Instant::now();
    while !clip.is_complete() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(clip.error().is_none(), "{:?}", clip.error());
    assert!((clip.duration_secs() - 2.0).abs() < 0.05);

    let mut p = Project::new(ProjectSettings::default());
    let mut o = TimelineObject::new(ObjectKind::Audio, 0, 30, 89); // 1 秒目から 2 秒間
    o.source_mut().unwrap().set("file", Value::Path(path.to_string_lossy().into_owned()));
    p.add(o);

    let mut out = vec![0.0f32; 4800 * 2];
    utl_audio::mix(&p, &lib, 0.5, 48000, &mut out, true);
    assert!(out.iter().all(|s| *s == 0.0), "開始前は無音");
    utl_audio::mix(&p, &lib, 1.5, 48000, &mut out, true);
    let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(peak > 0.05, "peak={peak}");
}

/// 長い素材はディスクのキャッシュ(i16)に置き、メモリ上と同じ音になる。2 回目はデコードせずに使う
#[test]
fn long_audio_disk_cache() {
    use utl_core::{ObjectKind, TimelineObject, Value};
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_audio_cache");
    let _ = std::fs::remove_dir_all(&dir);
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_long_sine.wav");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=3"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return;
    }
    let wait = |c: &utl_audio::AudioClip| {
        let t0 = Instant::now();
        while !c.is_complete() && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // 1 秒より長いものをキャッシュに置く設定
    let cached = Arc::new(AudioLibrary::new(utl_media::default_backend(), 48000).with_disk_cache(1.0, Some(dir.clone())));
    let memory = Arc::new(AudioLibrary::new(utl_media::default_backend(), 48000).with_disk_cache(1e9, None));
    let (a, b) = (cached.clip(&path), memory.clip(&path));
    wait(&a);
    wait(&b);
    assert!(a.is_cached_on_disk() && !b.is_cached_on_disk());
    assert!((a.duration_secs() - 3.0).abs() < 0.05, "{}", a.duration_secs());
    assert!(dir.read_dir().unwrap().any(|e| e.unwrap().path().extension().is_some_and(|x| x == "done")));

    let mut p = Project::new(ProjectSettings::default());
    let mut o = TimelineObject::new(ObjectKind::Audio, 0, 0, 89);
    o.source_mut().unwrap().set("file", Value::Path(path.to_string_lossy().into_owned()));
    p.add(o);
    let mut x = vec![0.0f32; 4800 * 2];
    let mut y = vec![0.0f32; 4800 * 2];
    utl_audio::mix(&p, &cached, 1.2, 48000, &mut x, true);
    utl_audio::mix(&p, &memory, 1.2, 48000, &mut y, true);
    let diff = x.iter().zip(&y).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
    assert!(diff < 1e-3, "i16 にしても音は同じ: 差 {diff}");
    assert!(x.iter().fold(0.0f32, |m, v| m.max(v.abs())) > 0.05);
    assert_eq!(a.peaks().unwrap().len(), b.peaks().unwrap().len());

    // 別のライブラリ(=次に開いたとき): キャッシュがあれば、すぐに完成済み
    let again = Arc::new(AudioLibrary::new(utl_media::default_backend(), 48000).with_disk_cache(1.0, Some(dir.clone())));
    let c = again.clip(&path);
    assert!(c.is_complete() && c.is_cached_on_disk());
    assert!((c.duration_secs() - 3.0).abs() < 0.05);
    let mut z = vec![0.0f32; 4800 * 2];
    utl_audio::mix(&p, &again, 1.2, 48000, &mut z, true);
    assert_eq!(x, z);
    let _ = std::fs::remove_dir_all(&dir);
}
