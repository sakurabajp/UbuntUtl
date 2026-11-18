//! 画面なしで GPU 合成を行い、ピクセル値を検証する。GPU アダプタが無い環境ではスキップ。

use std::sync::Arc;
use utl_core::{Color, ObjectKind, Project, ProjectSettings, TimelineObject, Value};
use utl_media::{FrameServer, NullBackend};
use utl_render::{wgpu, Compositor};

/// GPU デバイスは 1 つだけ作って全テストで共有し、GPU を使うテストは 1 つずつ実行する
/// (デバイスの生成・破棄を並列に繰り返すと、ドライバによっては異常終了するため)
static GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    static GPU: std::sync::OnceLock<Option<(wgpu::Device, wgpu::Queue)>> = std::sync::OnceLock::new();
    GPU.get_or_init(|| {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
    })
    .clone()
}

fn serial() -> std::sync::MutexGuard<'static, ()> {
    GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
    let _gpu = serial();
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
    let _gpu = serial();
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

/// 160x160 の黒いキャンバス中央に、サイズ 40 の図形を置き、フィルタ効果をかけて合成する
fn render_effect(kind: i64, color: &str, effect: &str, params: &[(&str, Value)]) -> Option<Vec<u8>> {
    let (device, queue) = gpu()?;
    let mut p = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
    let src = o.source_mut().unwrap();
    src.set("type", Value::Int(kind));
    src.set("サイズ", Value::Track(utl_core::Track::fixed(40.0)));
    src.set("color", Value::Color(Color::parse_hex(color).unwrap()));
    let mut f = utl_core::Filter::new(effect).unwrap();
    for (k, v) in params {
        f.set(k, v.clone());
    }
    o.add_effect(f);
    p.add(o);
    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    comp.render(&p, 0, &media);
    Some(comp.read_output())
}

fn px(img: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * 160 + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2]]
}

#[test]
fn effect_blur() {
    let _gpu = serial();
    let t = |v: f64| Value::Track(utl_core::Track::fixed(v));
    let Some(img) = render_effect(2, "ffffff", "ぼかし", &[("範囲", t(10.0))]) else { return };
    // 四角形は x=60..100。中心は白のまま、縁の外側 5px はぼけて中間の明るさ、30px 外は黒
    assert!(px(&img, 80, 80)[0] > 240, "{:?}", px(&img, 80, 80));
    let edge = px(&img, 104, 80)[0];
    assert!(edge > 20 && edge < 200, "edge={edge}");
    assert!(px(&img, 130, 80)[0] < 5);
}

#[test]
fn effect_outline() {
    let _gpu = serial();
    let t = |v: f64| Value::Track(utl_core::Track::fixed(v));
    let red = Value::Color(Color::parse_hex("ff0000").unwrap());
    let Some(img) = render_effect(1, "ffffff", "縁取り", &[("サイズ", t(10.0)), ("ぼかし", t(0.0)), ("color", red)]) else { return };
    // 円は半径 20。中心は白、半径 25 は赤い縁、半径 35 は黒(縁は丸い: 斜め方向も同じ距離で止まる)
    assert_eq!(px(&img, 80, 80), [255, 255, 255]);
    assert!(px(&img, 105, 80)[0] > 240 && px(&img, 105, 80)[1] < 10, "{:?}", px(&img, 105, 80));
    assert!(px(&img, 115, 80)[0] < 10);
    let d = (25.0f32 / 2f32.sqrt()) as u32;
    assert!(px(&img, 80 + d, 80 + d)[0] > 240, "斜め {:?}", px(&img, 80 + d, 80 + d));
    let d = (35.0f32 / 2f32.sqrt()) as u32;
    assert!(px(&img, 80 + d, 80 + d)[0] < 10, "斜め外 {:?}", px(&img, 80 + d, 80 + d));
}

#[test]
fn effect_color() {
    let _gpu = serial();
    let t = |v: f64| Value::Track(utl_core::Track::fixed(v));
    // 赤の色相を 120° 回すと緑
    let Some(img) = render_effect(2, "ff0000", "色調補正", &[("色相", t(120.0))]) else { return };
    let c = px(&img, 80, 80);
    assert!(c[1] > 200 && c[0] < 30 && c[2] < 30, "{c:?}");
    // 明るさ 0 で黒
    let img = render_effect(2, "ff0000", "色調補正", &[("明るさ", t(0.0))]).unwrap();
    assert!(px(&img, 80, 80).iter().all(|&v| v < 5));
    // 彩度 0 で灰色
    let img = render_effect(2, "ff0000", "色調補正", &[("彩度", t(0.0))]).unwrap();
    let c = px(&img, 80, 80);
    assert!(c[0] == c[1] && c[1] == c[2] && c[0] > 50, "{c:?}");
}

/// プレビュー用の縮小合成: 出力が小さくなり、配置は相似で、報告する座標はプロジェクト座標のまま
#[test]
fn scaled_preview() {
    let _gpu = serial();
    let Some((device, queue)) = gpu() else { return };
    let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
    shape(&mut p, 0, 0, "ff0000", 0.0, 0.0, 0);
    shape(&mut p, 1, 1, "0000ff", 100.0, 0.0, 0); // 中心 (260, 90) の円(直径 100)
    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    let report = comp.render_scaled(&p, 0, &media, 0.5);
    assert_eq!(comp.size(), (160, 90));
    let px = comp.read_output();
    let at = |x: u32, y: u32| {
        let i = ((y * 160 + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2]]
    };
    assert_eq!(at(130, 45), [0, 0, 255]);
    assert_eq!(at(60, 45), [255, 0, 0]);
    let (_, c) = report.bounds[1];
    assert!((c[0][0] - 210.0).abs() < 0.5 && (c[2][0] - 310.0).abs() < 0.5, "{c:?}");
}

fn render_pixels(p: &Project) -> Option<Vec<u8>> {
    let (device, queue) = gpu()?;
    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    comp.render(p, 0, &media);
    Some(comp.read_output())
}

fn shape_sized(p: &mut Project, layer: u32, kind: i64, color: &str, size: f64, blend: i64, clipping: bool) {
    let mut o = TimelineObject::new(ObjectKind::Shape, layer, 0, 9);
    let src = o.source_mut().unwrap();
    src.set("type", Value::Int(kind));
    src.set("サイズ", Value::Track(utl_core::Track::fixed(size)));
    src.set("color", Value::Color(Color::parse_hex(color).unwrap()));
    o.filters.last_mut().unwrap().set("blend", Value::Int(blend));
    o.clipping = clipping;
    p.add(o);
}

#[test]
fn clipping_by_upper_object() {
    let _gpu = serial();
    // 上: 白い円(直径 100)、下: 青い四角(200)を「上のオブジェクトでクリッピング」
    let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
    shape_sized(&mut p, 0, 1, "ffffff", 100.0, 0, false);
    shape_sized(&mut p, 1, 2, "0000ff", 200.0, 0, true);
    let Some(px) = render_pixels(&p) else { return };
    let at = |x: u32, y: u32| {
        let i = ((y * 320 + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2]]
    };
    assert_eq!(at(160, 90), [0, 0, 255], "円の内側は青");
    assert_eq!(at(160 + 70, 90), [0, 0, 0], "円の外(四角の内側)は描かれない");

    // クリッピング無しなら四角全体が青
    let mut p2 = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
    shape_sized(&mut p2, 0, 1, "ffffff", 100.0, 0, false);
    shape_sized(&mut p2, 1, 2, "0000ff", 200.0, 0, false);
    let px2 = render_pixels(&p2).unwrap();
    let i = ((90 * 320 + 230) * 4) as usize;
    assert_eq!(&px2[i..i + 3], &[0, 0, 255]);
}

#[test]
fn backdrop_blend_modes() {
    let _gpu = serial();
    // 背景(白 or 灰)の上に赤い四角を各モードで重ねる
    let run = |bg: &str, blend: i64| -> Option<[u8; 3]> {
        let mut p = Project::new(ProjectSettings { width: 64, height: 64, ..Default::default() });
        shape_sized(&mut p, 0, 0, bg, 64.0, 0, false);
        shape_sized(&mut p, 1, 2, "ff0000", 40.0, blend, false);
        let px = render_pixels(&p)?;
        let i = ((32 * 64 + 32) * 4) as usize;
        Some([px[i], px[i + 1], px[i + 2]])
    };
    let Some(diff) = run("ffffff", 12) else { return };
    assert_eq!(diff, [0, 255, 255], "差分: 白 - 赤 = シアン");
    let overlay = run("808080", 5).unwrap();
    assert!(overlay[0] > 240 && overlay[1] < 20, "オーバーレイ {overlay:?}");
    // 輝度: 下地(灰)の色味に赤の明るさ → 無彩色で、灰より暗い
    let lumi = run("808080", 8).unwrap();
    assert!(lumi[0] == lumi[1] && lumi[1] == lumi[2] && lumi[0] < 128, "輝度 {lumi:?}");
    // 色差: 赤の色味に下地の明るさ → 赤系
    let color = run("808080", 9).unwrap();
    assert!(color[0] > color[1] + 50, "色差 {color:?}");
    // 四角の外(背景だけの所)は変わらない
    let mut p = Project::new(ProjectSettings { width: 64, height: 64, ..Default::default() });
    shape_sized(&mut p, 0, 0, "ffffff", 64.0, 0, false);
    shape_sized(&mut p, 1, 2, "ff0000", 40.0, 12, false);
    let px = render_pixels(&p).unwrap();
    assert_eq!(&px[0..3], &[255, 255, 255]);
}

#[test]
fn more_effects() {
    let _gpu = serial();
    let t = |v: f64| Value::Track(utl_core::Track::fixed(v));
    let b = Value::Bool;
    let col = |h: &str| Value::Color(Color::parse_hex(h).unwrap());

    // シャドー: 四角(x=60..100)の右 20px に赤い影
    let Some(img) = render_effect(2, "ffffff", "シャドー", &[("X", t(20.0)), ("Y", t(0.0)), ("濃さ", t(100.0)), ("拡散", t(0.0)), ("color", col("ff0000"))]) else { return };
    assert_eq!(px(&img, 85, 80), [255, 255, 255], "本体は影の上");
    assert!(px(&img, 110, 80)[0] > 240 && px(&img, 110, 80)[1] < 10, "影 {:?}", px(&img, 110, 80));
    assert!(px(&img, 55, 80)[0] < 5, "左側に影は無い");

    // モザイク: 円の外接四角の角も、ブロック平均で色が付く
    let img = render_effect(1, "ff0000", "モザイク", &[("サイズ", t(20.0))]).unwrap();
    assert!(px(&img, 61, 61)[0] > 20, "角のブロック {:?}", px(&img, 61, 61));
    let plain = render_effect(1, "ff0000", "反転", &[]).unwrap();
    assert!(px(&plain, 61, 61)[0] < 5, "モザイク無しなら角は黒");

    // 単色化: 赤 → 緑
    let img = render_effect(2, "ff0000", "単色化", &[("強さ", t(100.0)), ("輝度を保持する", b(false)), ("color", col("00ff00"))]).unwrap();
    assert_eq!(px(&img, 80, 80), [0, 255, 0]);

    // 反転: 輝度反転で赤が明るいピンクに、透明度反転で四角が消える
    let img = render_effect(2, "ff0000", "反転", &[("輝度反転", b(true))]).unwrap();
    let c = px(&img, 80, 80);
    assert!(c[0] > 240 && c[1] > 60 && c[1] < 140 && c[1] == c[2], "輝度反転 {c:?}");
    let img = render_effect(2, "ff0000", "反転", &[("透明度反転", b(true))]).unwrap();
    assert!(px(&img, 80, 80).iter().all(|&v| v < 5));

    // 発光: 円の外側にも光がにじむ
    let img = render_effect(1, "ffffff", "発光", &[("強さ", t(100.0)), ("拡散", t(50.0)), ("しきい値", t(50.0))]).unwrap();
    assert!(px(&img, 105, 80)[0] > 10, "発光 {:?}", px(&img, 105, 80));
}

/// プロキシ(縮小版)から読んだフレームも、元の大きさで描かれること
#[test]
fn proxy_drawn_at_original_size() {
    let _gpu = serial();
    let Some((device, queue)) = gpu() else { return };
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let clip = dir.join("utl_render_proxy_src.mp4");
    // 左半分が赤、右半分が青の 128x72
    let ok = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i",
            "color=c=black:s=128x72:r=30:d=1,format=rgb24,geq=r='if(lt(X,64),255,0)':g=0:b='if(lt(X,64),0,255)'",
            "-c:v", "libx264", "-pix_fmt", "yuv444p", "-qp", "0"])
        .arg(&clip)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return;
    }
    let proxy = dir.join("utl_render_proxy.mp4");
    utl_media::proxy::create_proxy(&clip, &proxy, 36, &mut |_| true).unwrap();

    let mut p = Project::new(ProjectSettings { width: 128, height: 72, ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Video, 0, 0, 20);
    o.source_mut().unwrap().set("file", Value::Path(clip.to_string_lossy().into_owned()));
    p.add(o);

    let media = FrameServer::new(utl_media::default_backend());
    media.set_proxy(&clip, Some(proxy));
    let mut comp = Compositor::new(device, queue);
    for _ in 0..300 {
        let report = comp.render(&p, 5, &media);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        if !report.waiting && media.is_idle() {
            let img = comp.read_output();
            let left = px(&img, 4, 36);
            let right = px(&img, 123, 36);
            assert!(left[0] > 200 && left[2] < 60, "左端 {left:?}");
            assert!(right[2] > 200 && right[0] < 60, "右端 {right:?}");
            // 選択枠も元の大きさ
            let b = report.bounds[0].1;
            assert!((b[0][0] - 0.0).abs() < 0.5 && (b[2][0] - 128.0).abs() < 0.5, "{b:?}");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("デコードが完了しませんでした");
}
