//! 実際に mp4 を書き出し、それをデコードして中身を確かめる。
//! GPU アダプタや ffmpeg コマンドが無い環境ではスキップする。

use std::path::PathBuf;
use std::process::Command;
use utl_core::{Color, FrameRate, ObjectKind, Project, ProjectSettings, TimelineObject, Track, Value};
use utl_export::{export, ExportOptions, ExportProgress};

/// GPU デバイスは 1 つだけ作って共有し、テストは 1 つずつ実行する(headless.rs と同じ理由)
static GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn headless_gpu() -> Result<(utl_render::wgpu::Device, utl_render::wgpu::Queue), String> {
    static GPU: std::sync::OnceLock<Result<(utl_render::wgpu::Device, utl_render::wgpu::Queue), String>> = std::sync::OnceLock::new();
    GPU.get_or_init(utl_export::headless_gpu).clone()
}

fn serial() -> std::sync::MutexGuard<'static, ()> {
    GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn tmp(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

fn ffmpeg(args: &[&str], out: &PathBuf) -> bool {
    Command::new("ffmpeg").args(["-y", "-loglevel", "error"]).args(args).arg(out).status().is_ok_and(|s| s.success())
}

fn background(p: &mut Project, start: u64, end: u64, color: &str) {
    let mut o = TimelineObject::new(ObjectKind::Shape, 0, start, end);
    let src = o.source_mut().unwrap();
    src.set("type", Value::Int(0));
    src.set("color", Value::Color(Color::parse_hex(color).unwrap()));
    p.add(o);
}

fn center_rgb(f: &utl_media::VideoFrame) -> [i32; 3] {
    let i = ((f.width * (f.height / 2) + f.width / 2) * 4) as usize;
    [f.rgba[i] as i32, f.rgba[i + 1] as i32, f.rgba[i + 2] as i32]
}

fn near(a: [i32; 3], b: [i32; 3], tol: i32) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

#[test]
fn export_shapes_and_audio() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else {
        eprintln!("GPU が無いためスキップ");
        return;
    };
    let sine = tmp("export_sine.wav");
    if !ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2"], &sine) {
        eprintln!("ffmpeg コマンドが無いためスキップ");
        return;
    }

    // 1 秒(30 フレーム): 前半 赤、後半 青。音声は全体に 440Hz
    let mut p = Project::new(ProjectSettings { width: 128, height: 72, rate: FrameRate::new(30, 1), ..Default::default() });
    background(&mut p, 0, 14, "ff0000");
    background(&mut p, 15, 29, "0000ff");
    let mut a = TimelineObject::new(ObjectKind::Audio, 1, 0, 29);
    a.source_mut().unwrap().set("file", Value::Path(sine.to_string_lossy().into_owned()));
    p.add(a);

    let out = tmp("export_shapes.mp4");
    let progress = ExportProgress::default();
    let report = export(device, queue, &p, &out, &ExportOptions::whole(&p), &progress).unwrap();
    assert_eq!(report.frames, 30);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(progress.ratio(), 1.0);

    let backend = utl_media::default_backend();
    let info = backend.probe(&out).unwrap();
    assert_eq!((info.width, info.height), (128, 72));
    assert!((info.fps() - 30.0).abs() < 0.01);
    assert!(info.has_audio);
    assert!((info.duration_secs.unwrap() - 1.0).abs() < 0.1, "{:?}", info.duration_secs);

    let mut v = backend.open_video(&out).unwrap();
    assert!(near(center_rgb(&v.frame_at(5.0 / 30.0).unwrap()), [255, 0, 0], 12));
    assert!(near(center_rgb(&v.frame_at(14.0 / 30.0).unwrap()), [255, 0, 0], 12));
    assert!(near(center_rgb(&v.frame_at(15.0 / 30.0).unwrap()), [0, 0, 255], 12));

    let mut samples = Vec::new();
    backend.decode_audio(&out, 48000, &mut |c| {
        samples.extend_from_slice(c);
        true
    })
    .unwrap();
    let frames = samples.len() / 2;
    assert!((frames as i64 - 48000).abs() < 2048, "frames={frames}");
    let peak = samples[20000..40000].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(peak > 0.08, "peak={peak}");
}

/// 動画素材は、正確なフレームを待ってから合成されること
#[test]
fn export_video_frame_accurate() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    // 各フレームの赤成分 = フレーム番号 * 4(0〜236)
    let clip = tmp("export_src.mp4");
    if !ffmpeg(
        &["-f", "lavfi", "-i", "color=c=black:s=64x64:r=30:d=2,format=rgb24,geq=r='N*4':g=0:b=0", "-c:v", "libx264", "-g", "15", "-pix_fmt", "yuv444p", "-qp", "0"],
        &clip,
    ) {
        return;
    }
    let mut p = Project::new(ProjectSettings { width: 64, height: 64, rate: FrameRate::new(30, 1), ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Video, 0, 0, 59);
    o.source_mut().unwrap().set("file", Value::Path(clip.to_string_lossy().into_owned()));
    // 再生位置 11 フレーム目(10 / 30 秒)から
    o.source_mut().unwrap().set("再生位置", Value::Track(Track::fixed(10.0 / 30.0)));
    p.add(o);

    let out = tmp("export_video.mp4");
    let mut opts = ExportOptions::whole(&p);
    opts.audio = false;
    opts.crf = 0;
    opts.end = 39;
    export(device, queue, &p, &out, &opts, &ExportProgress::default()).unwrap();

    let backend = utl_media::default_backend();
    assert!(!backend.probe(&out).unwrap().has_audio);
    let mut v = backend.open_video(&out).unwrap();
    for k in [0u32, 1, 7, 20, 39] {
        let red = center_rgb(&v.frame_at(k as f64 / 30.0).unwrap())[0];
        let expect = ((k + 10) * 4) as i32;
        assert!((red - expect).abs() <= 8, "出力 {k} フレーム目: red={red} expect={expect}");
    }
}

#[test]
fn cancel_removes_partial_file() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    let mut p = Project::new(ProjectSettings { width: 64, height: 64, ..Default::default() });
    background(&mut p, 0, 299, "00ff00");
    let out = tmp("export_cancel.mp4");
    let _ = std::fs::remove_file(&out);
    let progress = ExportProgress::default();
    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let r = export(device, queue, &p, &out, &ExportOptions::whole(&p), &progress);
    assert!(r.is_err());
    assert!(!out.exists());
    assert!(!tmp(".export_cancel.part.mp4").exists());

    // 奇数サイズはエラーになる
    let (device, queue) = headless_gpu().unwrap();
    let p2 = {
        let mut p = Project::new(ProjectSettings { width: 63, height: 64, ..Default::default() });
        background(&mut p, 0, 9, "00ff00");
        p
    };
    let e = export(device, queue, &p2, &out, &ExportOptions::whole(&p2), &ExportProgress::default()).unwrap_err();
    assert!(e.contains("偶数"), "{e}");
}

/// ハードウェアエンコーダを選んでも、使えない環境では x264 に戻って正しく書き出せること
#[test]
fn hardware_encoder_or_fallback() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    let mut p = Project::new(ProjectSettings { width: 128, height: 72, rate: FrameRate::new(30, 1), ..Default::default() });
    background(&mut p, 0, 14, "ff0000");
    background(&mut p, 15, 29, "0000ff");
    for enc in [utl_media::VideoEncoder::Vaapi, utl_media::VideoEncoder::Nvenc, utl_media::VideoEncoder::Auto] {
        let out = tmp(&format!("export_hw_{}.mp4", enc.key()));
        let mut opts = ExportOptions::whole(&p);
        opts.audio = false;
        opts.encoder = enc;
        let report = export(device.clone(), queue.clone(), &p, &out, &opts, &ExportProgress::default()).unwrap();
        eprintln!("{enc:?} → {} {:?}", report.video_encoder, report.warnings);
        let hw = report.video_encoder.contains("vaapi") || report.video_encoder.contains("nvenc");
        // 明示的に選んだハードウェアが使えなかったときだけ警告が出る
        let warned = report.warnings.iter().any(|w| w.contains("使えなかった"));
        assert_eq!(warned, !hw && enc != utl_media::VideoEncoder::Auto, "{:?}", report.warnings);

        let backend = utl_media::default_backend();
        let info = backend.probe(&out).unwrap();
        assert_eq!((info.width, info.height), (128, 72));
        assert!((info.duration_secs.unwrap() - 1.0).abs() < 0.1);
        let mut v = backend.open_video(&out).unwrap();
        assert!(near(center_rgb(&v.frame_at(5.0 / 30.0).unwrap()), [255, 0, 0], 16));
        assert!(near(center_rgb(&v.frame_at(20.0 / 30.0).unwrap()), [0, 0, 255], 16));
    }
}

/// 別のシーンを編集中でも、出力は Root(シーンオブジェクト経由で中身も描かれる)
#[test]
fn export_root_with_nested_scene() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    let mut p = Project::new(ProjectSettings { width: 128, height: 72, rate: FrameRate::new(30, 1), ..Default::default() });
    background(&mut p, 0, 9, "0000ff");
    let s1 = p.add_scene().unwrap();
    p.set_scene_info(s1, utl_core::SceneInfo { name: String::new(), width: 64, height: 36, alpha: false });
    p.switch_scene(s1);
    background(&mut p, 0, 9, "ff0000");
    p.switch_scene(0);
    p.add(TimelineObject::new(ObjectKind::Scene, 1, 0, 9));
    p.switch_scene(s1);

    let out = tmp("export_scene.mp4");
    let mut opts = ExportOptions::whole(&p.with_scene(0));
    opts.audio = false;
    let report = export(device, queue, &p, &out, &opts, &ExportProgress::default()).unwrap();
    assert_eq!(report.frames, 10);
    let backend = utl_media::default_backend();
    let info = backend.probe(&out).unwrap();
    assert_eq!((info.width, info.height), (128, 72));
    let f = backend.open_video(&out).unwrap().frame_at(0.0).unwrap();
    assert!(near(center_rgb(&f), [255, 0, 0], 16), "中央はシーン 1(赤)");
    let corner = [f.rgba[0] as i32, f.rgba[1] as i32, f.rgba[2] as i32];
    assert!(near(corner, [0, 0, 255], 16), "端は Root の背景(青) {corner:?}");
}

#[test]
fn still_png() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    let mut p = Project::new(ProjectSettings { width: 64, height: 32, ..Default::default() });
    background(&mut p, 0, 4, "ff0000");
    background(&mut p, 5, 9, "00ff00");
    let out = tmp("still.png");
    assert_eq!(utl_export::export_still(device, queue, &p, 6, &out, false).unwrap(), (64, 32));
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&out).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (64, 32));
    assert_eq!(&buf[..4], &[0, 255, 0, 255]);
}

/// 透過付きの書き出し(MOV / WebM / 連番 PNG)と、その動画を素材として読むときのアルファ
#[test]
fn transparent_outputs_and_video_alpha() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    // 背景なし。中央に赤い四角(32)
    let mut p = Project::new(ProjectSettings { width: 64, height: 64, rate: FrameRate::new(30, 1), ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
    let src = o.source_mut().unwrap();
    src.set("type", Value::Int(2));
    src.set("サイズ", Value::Track(Track::fixed(32.0)));
    src.set("color", Value::Color(Color::parse_hex("ff0000").unwrap()));
    p.add(o);
    let backend = utl_media::default_backend();
    let alpha_at = |f: &utl_media::VideoFrame, x: u32, y: u32| f.rgba[((y * f.width + x) * 4 + 3) as usize];

    for format in [utl_media::OutputFormat::MovProRes, utl_media::OutputFormat::WebmVp9] {
        let out = tmp(&format!("transparent.{}", format.extension()));
        let mut opts = ExportOptions::whole(&p);
        opts.format = format;
        opts.transparent = true;
        let report = export(device.clone(), queue.clone(), &p, &out, &opts, &ExportProgress::default()).unwrap();
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(backend.probe(&out).unwrap().has_audio, "{format:?} の音声");
        let f = backend.open_video(&out).unwrap().frame_at(0.1).unwrap();
        assert!(alpha_at(&f, 2, 2) < 10, "{format:?}: 背景は透明 {}", alpha_at(&f, 2, 2));
        assert!(alpha_at(&f, 32, 32) > 245, "{format:?}: 中央は不透明");
        assert!(near(center_rgb(&f), [255, 0, 0], 16), "{format:?}: {:?}", center_rgb(&f));
    }

    // 連番 PNG
    let out = tmp("seq.png");
    let mut opts = ExportOptions::whole(&p);
    opts.start = 2;
    opts.end = 4;
    opts.transparent = true;
    let report = export(device.clone(), queue.clone(), &p, &out, &opts, &ExportProgress::default()).unwrap();
    assert_eq!(report.frames, 3);
    for k in 3..=5 {
        assert!(tmp(&format!("seq_{k:05}.png")).exists());
    }
    let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(tmp("seq_00003.png")).unwrap())).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut buf).unwrap();
    assert_eq!(buf[3], 0, "透明");
    assert_eq!(&buf[((32 * 64 + 32) * 4) as usize..][..4], &[255, 0, 0, 255]);

    // 透過 WebM を青い背景の上に動画として置く。「アルファチャンネルを読み込む」で背景が透ける
    let webm = tmp("transparent.webm");
    let mut q = Project::new(ProjectSettings { width: 64, height: 64, rate: FrameRate::new(30, 1), ..Default::default() });
    background(&mut q, 0, 9, "0000ff");
    let mut v = TimelineObject::new(ObjectKind::Video, 1, 0, 9);
    v.source_mut().unwrap().set("file", Value::Path(webm.to_string_lossy().into_owned()));
    let vid = q.add(v);
    let corner = |q: &Project| {
        let out = tmp("alpha_still.png");
        utl_export::export_still(device.clone(), queue.clone(), q, 3, &out, false).unwrap();
        let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&out).unwrap())).read_info().unwrap();
        let mut b = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut b).unwrap();
        [b[0], b[1], b[2]]
    };
    assert_ne!(corner(&q), [0, 0, 255], "既定ではアルファを読まない(不透明)");
    q.get_mut(vid).unwrap().source_mut().unwrap().set("アルファチャンネルを読み込む", Value::Bool(true));
    assert_eq!(corner(&q), [0, 0, 255]);
}

/// 音声だけの書き出し(WAV)と、透過付きの一枚絵
#[test]
fn wav_and_transparent_still() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    let sine = tmp("wav_sine.wav");
    if !ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2"], &sine) {
        return;
    }
    let mut p = Project::new(ProjectSettings { width: 64, height: 64, rate: FrameRate::new(30, 1), ..Default::default() });
    let mut a = TimelineObject::new(ObjectKind::Audio, 0, 0, 59);
    a.source_mut().unwrap().set("file", Value::Path(sine.to_string_lossy().into_owned()));
    p.add(a);
    let out = tmp("audio_only.wav");
    let mut opts = ExportOptions::whole(&p);
    opts.start = 15;
    opts.end = 44;
    let report = export(device.clone(), queue.clone(), &p, &out, &opts, &ExportProgress::default()).unwrap();
    assert_eq!(report.frames, 30);
    // 1 秒(48000 サンプル)の 16bit ステレオ
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(bytes.len(), 44 + 48000 * 4);
    let info = utl_media::default_backend().probe(&out).unwrap();
    assert!(info.has_audio && !info.has_video);
    let peak = bytes[44..].chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap();
    assert!(peak > 2000, "peak={peak}");

    // 透過付きの一枚絵: 背景なしなら角は透明
    let mut q = Project::new(ProjectSettings { width: 64, height: 64, ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
    o.source_mut().unwrap().set("サイズ", Value::Track(Track::fixed(20.0)));
    q.add(o);
    let png_out = tmp("still_alpha.png");
    for (transparent, corner_alpha) in [(true, 0u8), (false, 255)] {
        utl_export::export_still(device.clone(), queue.clone(), &q, 0, &png_out, transparent).unwrap();
        let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&png_out).unwrap())).read_info().unwrap();
        let mut b = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut b).unwrap();
        assert_eq!(b[3], corner_alpha);
        assert_eq!(b[((32 * 64 + 32) * 4 + 3) as usize], 255);
    }
}

/// アニメーション GIF(透過あり・なし)と、ビットレート指定
#[test]
fn gif_and_bitrate() {
    let _gpu = serial();
    let Ok((device, queue)) = headless_gpu() else { return };
    // 0〜14 赤、15〜29 青の四角(背景なし)
    let mut p = Project::new(ProjectSettings { width: 64, height: 48, rate: FrameRate::new(30, 1), ..Default::default() });
    for (start, color) in [(0u64, "ff0000"), (15, "0000ff")] {
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, start, start + 14);
        o.source_mut().unwrap().set("type", Value::Int(2));
        o.source_mut().unwrap().set("サイズ", Value::Track(Track::fixed(24.0)));
        o.source_mut().unwrap().set("color", Value::Color(Color::parse_hex(color).unwrap()));
        p.add(o);
    }
    let backend = utl_media::default_backend();
    for transparent in [false, true] {
        let out = tmp(&format!("anim_{transparent}.gif"));
        let mut opts = ExportOptions::whole(&p);
        opts.transparent = transparent;
        let report = export(device.clone(), queue.clone(), &p, &out, &opts, &ExportProgress::default()).unwrap();
        assert_eq!((report.frames, report.video_encoder.as_str()), (30, "gif"));
        let info = backend.probe(&out).unwrap();
        assert_eq!((info.width, info.height), (64, 48));
        assert!((info.duration_secs.unwrap_or(0.0) - 1.0).abs() < 0.1, "{:?}", info.duration_secs);
        let mut v = backend.open_video(&out).unwrap();
        let a = v.frame_at(0.2).unwrap();
        let b = v.frame_at(0.8).unwrap();
        assert!(near(center_rgb(&a), [255, 0, 0], 8), "{:?}", center_rgb(&a));
        assert!(near(center_rgb(&b), [0, 0, 255], 8), "{:?}", center_rgb(&b));
        let corner_alpha = a.rgba[3];
        assert_eq!(corner_alpha == 0, transparent, "corner alpha {corner_alpha}");
    }

    // ビットレート指定(素材が単純なので目標より小さくなるが、極端に大きくはならない)
    let clip = tmp("bitrate_src.mp4");
    if !ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=2", "-pix_fmt", "yuv420p"], &clip) {
        return;
    }
    let mut q = Project::new(ProjectSettings { width: 320, height: 240, rate: FrameRate::new(30, 1), ..Default::default() });
    let mut v = TimelineObject::new(ObjectKind::Video, 0, 0, 59);
    v.source_mut().unwrap().set("file", Value::Path(clip.to_string_lossy().into_owned()));
    q.add(v);
    for format in [utl_media::OutputFormat::Mp4, utl_media::OutputFormat::WebmVp9] {
        let out = tmp(&format!("bitrate.{}", format.extension()));
        let mut opts = ExportOptions::whole(&q);
        opts.audio = false;
        opts.format = format;
        opts.bitrate_kbps = Some(150);
        export(device.clone(), queue.clone(), &q, &out, &opts, &ExportProgress::default()).unwrap();
        let bytes = std::fs::metadata(&out).unwrap().len();
        // 2 秒 × 150kbps ≈ 37KB
        assert!(bytes < 80_000, "{format:?}: {bytes} bytes");
        assert!(backend.open_video(&out).unwrap().frame_at(1.0).is_ok());
    }
}
