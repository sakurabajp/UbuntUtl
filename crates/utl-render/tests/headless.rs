//! 画面なしで GPU 合成を行い、ピクセル値を検証する。GPU アダプタが無い環境ではスキップ。

use std::sync::Arc;
use utl_core::{Color, ObjectKind, Project, ProjectSettings, TimelineObject, Value};
use utl_media::{FrameServer, NullBackend};
use utl_render::{wgpu, Compositor};

fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}

fn shape(p: &mut Project, layer: u32, kind: i64, color: &str, x: f64, opacity_pct: f64, blend: i64) {
    let mut o = TimelineObject::new(ObjectKind::Shape, layer, 0, 9);
    let src = o.source_mut().unwrap();
    src.set("type", Value::Int(kind));
    src.set("color", Value::Color(Color::parse_hex(color).unwrap()));
    let draw = o.filters.last_mut().unwrap();
    draw.set("X", Value::Track(utl_core::Track::fixed(x)));
    draw.set("透明度", Value::Track(utl_core::Track::fixed(opacity_pct)));
    draw.set("blend", Value::Int(blend));
    p.add(o);
}

#[test]
fn composite_pixels() {
    let Some((device, queue)) = gpu() else {
        eprintln!("GPU アダプタが無いためスキップ");
        return;
    };
    let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
    shape(&mut p, 0, 0, "ff0000", 0.0, 0.0, 0); // 背景: 赤
    shape(&mut p, 1, 1, "0000ff", 0.0, 0.0, 0); // 中央: 青い円
    shape(&mut p, 2, 2, "00ff00", -120.0, 50.0, 0); // 左: 緑の四角(半透明)
    shape(&mut p, 3, 2, "00ff00", 120.0, 0.0, 1); // 右: 緑の四角(加算)

    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    let report = comp.render(&p, 0, &media);
    assert_eq!(report.bounds.len(), 4);
    let px = comp.read_output();
    let at = |x: u32, y: u32| {
        let i = ((y * 320 + x) * 4) as usize;
        [px[i] as i32, px[i + 1] as i32, px[i + 2] as i32]
    };
    let near = |a: [i32; 3], b: [i32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 3);

    assert!(near(at(5, 5), [255, 0, 0]), "背景 {:?}", at(5, 5));
    assert!(near(at(160, 90), [0, 0, 255]), "円 {:?}", at(160, 90));
    // リニア空間で 50% 合成 → sRGB で約 188
    assert!(near(at(40, 90), [188, 188, 0]), "半透明 {:?}", at(40, 90));
    assert!(near(at(280, 90), [255, 255, 0]), "加算 {:?}", at(280, 90));
}

/// FFmpeg でデコードした動画フレームが、正しい時刻で合成されること
#[test]
fn video_composited_at_correct_time() {
    let Some((device, queue)) = gpu() else { return };
    let clip = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utl_render_clip.mp4");
    // 各フレームの赤成分 = フレーム番号 * 2
    let ok = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=64x64:r=30:d=4,format=rgb24,geq=r='N*2':g=0:b=0",
            "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv444p", "-qp", "0"])
        .arg(&clip)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg コマンドが無いためスキップ");
        return;
    }

    let mut p = Project::new(ProjectSettings { width: 64, height: 64, ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Video, 0, 10, 200);
    o.source_mut().unwrap().set("file", Value::Path(clip.to_string_lossy().into_owned()));
    p.add(o);

    let media = FrameServer::new(utl_media::default_backend());
    let mut comp = Compositor::new(device, queue);
    // プロジェクトの 55 フレーム目 = 動画の 45 フレーム目
    for _ in 0..300 {
        let report = comp.render(&p, 55, &media);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        if !report.waiting && media.is_idle() {
            let px = comp.read_output();
            let red = px[((32 * 64 + 32) * 4) as usize] as i32;
            assert!((red - 90).abs() <= 3, "red={red}");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("デコードが完了しませんでした");
}
