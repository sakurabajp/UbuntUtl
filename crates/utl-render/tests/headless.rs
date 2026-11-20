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

/// 白い四角(サイズ 100)を 1 つ置き、描画オプションを `f` で設定して、横一列の白い範囲 (左端, 右端) を返す
fn white_span(setup: impl FnOnce(&mut Project, &mut TimelineObject)) -> Option<(Option<u32>, Option<u32>, Vec<u8>)> {
    let mut p = Project::new(ProjectSettings { width: 400, height: 200, ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Shape, 2, 0, 9);
    let src = o.source_mut().unwrap();
    src.set("type", Value::Int(2));
    src.set("サイズ", Value::Track(utl_core::Track::fixed(100.0)));
    src.set("color", Value::Color(Color::parse_hex("ffffff").unwrap()));
    setup(&mut p, &mut o);
    p.add(o);
    let img = render_pixels(&p)?;
    let white = |x: u32| px400(&img, x, 100)[0] > 128;
    Some(((0..400).find(|&x| white(x)), (0..400).rev().find(|&x| white(x)), img))
}

fn px400(img: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * 400 + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2]]
}

fn track(v: f64) -> Value {
    Value::Track(utl_core::Track::fixed(v))
}

#[test]
fn depth_camera_and_3d_rotation() {
    let _gpu = serial();
    // 基準: 中央に幅 100(x = 150〜249)
    let Some((l, r, _)) = white_span(|_, _| {}) else { return };
    assert_eq!((l, r), (Some(150), Some(249)));

    // Z = 1024 は既定のカメラから 2 倍遠いので半分の大きさ(x = 175〜224)
    let (l, r, _) = white_span(|_, o| o.filters.last_mut().unwrap().set("Z", track(1024.0))).unwrap();
    assert!(l.unwrap().abs_diff(175) <= 1 && r.unwrap().abs_diff(224) <= 1, "{l:?} {r:?}");

    // カメラ制御: 右へ 100 動いたカメラでは、カメラ制御の対象のオブジェクトが左へ 100 ずれる
    let camera = |p: &mut Project| {
        let mut c = TimelineObject::new(ObjectKind::Camera, 0, 0, 9);
        let s = c.source_mut().unwrap();
        s.set("X", track(100.0));
        s.set("目標X", track(100.0));
        p.add(c);
    };
    let (l, r, _) = white_span(|p, o| {
        camera(p);
        o.camera = true;
    })
    .unwrap();
    assert_eq!((l, r), (Some(50), Some(149)));
    // 対象でなければ動かない
    let (l, _, _) = white_span(|p, _| camera(p)).unwrap();
    assert_eq!(l, Some(150));

    // 拡張描画の Y 軸回転 60 度: 横幅がおよそ半分になり、遠近で左右非対称になる
    let ext = |o: &mut TimelineObject, ry: f64, cull: bool| {
        let mut f = utl_core::Filter::new(utl_core::registry::EXTENDED_DRAW).unwrap();
        f.set("Y軸回転", track(ry));
        f.set("裏面を表示しない", Value::Bool(cull));
        *o.filters.last_mut().unwrap() = f;
    };
    let (l, r, img) = white_span(|_, o| ext(o, 60.0, false)).unwrap();
    let w = r.unwrap() - l.unwrap() + 1;
    assert!((45..=56).contains(&w), "幅 {w}");
    // 手前に来た辺(背が高い)と奥の辺(背が低い)
    let height = |x: u32| (0..200).filter(|&y| px400(&img, x, y)[0] > 128).count();
    assert_ne!(height(l.unwrap() + 1), height(r.unwrap() - 1));

    // 180 度回して裏を向けると、「裏面を表示しない」なら描かれない
    let (l, _, _) = white_span(|_, o| ext(o, 180.0, false)).unwrap();
    assert!(l.is_some());
    let (l, _, _) = white_span(|_, o| ext(o, 180.0, true)).unwrap();
    assert_eq!(l, None);
}

/// 横 320x180 の Root に、160x90 のシーン 1 をシーンオブジェクトとして置く
fn scene_project(alpha: bool) -> Project {
    let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
    // Root: 青い背景
    let mut bg = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
    bg.source_mut().unwrap().set("type", Value::Int(0));
    bg.source_mut().unwrap().set("color", Value::Color(Color::parse_hex("0000ff").unwrap()));
    p.add(bg);
    let s1 = p.add_scene().unwrap();
    p.set_scene_info(s1, utl_core::SceneInfo { name: "子".into(), width: 160, height: 90, alpha });
    p.switch_scene(s1);
    // シーン 1: 0〜4 フレームは赤、5〜9 フレームは緑の四角(40)
    for (start, color) in [(0, "ff0000"), (5, "00ff00")] {
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, start, start + 4);
        let src = o.source_mut().unwrap();
        src.set("type", Value::Int(2));
        src.set("サイズ", track(40.0));
        src.set("color", Value::Color(Color::parse_hex(color).unwrap()));
        p.add(o);
    }
    p.switch_scene(0);
    let mut so = TimelineObject::new(ObjectKind::Scene, 1, 0, 9);
    so.filters.last_mut().unwrap().set("X", track(80.0));
    p.add(so);
    p
}

fn render_at(p: &Project, frame: u64) -> Option<(Vec<u8>, utl_render::RenderReport)> {
    let (device, queue) = gpu()?;
    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    let report = comp.render(p, frame, &media);
    Some((comp.read_output(), report))
}

fn px320(img: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * 320 + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2]]
}

#[test]
fn nested_scene_object() {
    let _gpu = serial();
    // シーンの中心は (240, 90)、範囲は x 160〜319
    let p = scene_project(false);
    let Some((img, report)) = render_at(&p, 0) else { return };
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(px320(&img, 240, 90), [255, 0, 0], "シーンの中身(赤)");
    assert_eq!(px320(&img, 175, 90), [0, 0, 0], "透明でないシーンの背景は黒");
    assert_eq!(px320(&img, 100, 90), [0, 0, 255], "シーンの外は Root の背景");
    let (img, _) = render_at(&p, 7).unwrap();
    assert_eq!(px320(&img, 240, 90), [0, 255, 0], "シーン内の時間も進む");

    // 再生位置 6 フレーム目からなら、最初から緑
    let mut p2 = p.clone();
    let id = p2.objects().iter().find(|o| o.kind() == ObjectKind::Scene).unwrap().id;
    p2.get_mut(id).unwrap().source_mut().unwrap().set("再生位置", track(6.0));
    let (img, _) = render_at(&p2, 0).unwrap();
    assert_eq!(px320(&img, 240, 90), [0, 255, 0]);

    // 背景が透明なシーン
    let (img, _) = render_at(&scene_project(true), 0).unwrap();
    assert_eq!(px320(&img, 175, 90), [0, 0, 255], "透明なシーンの背景は下が透ける");
    assert_eq!(px320(&img, 240, 90), [255, 0, 0]);

    // シーン 1 の編集中は、シーン 1 だけが 160x90 で描かれる
    let (img, report) = render_at(&p.with_scene(1), 0).unwrap();
    assert_eq!(img.len(), 160 * 90 * 4);
    assert_eq!(report.bounds.len(), 1);

    // 自分自身を含むシーンは描かずにエラーを報告する
    let mut p3 = p.clone();
    p3.switch_scene(1);
    p3.add(TimelineObject::new(ObjectKind::Scene, 3, 0, 9));
    p3.switch_scene(0);
    let (_, report) = render_at(&p3, 0).unwrap();
    assert!(report.errors.iter().any(|e| e.contains("自分自身")), "{:?}", report.errors);
}

#[test]
fn basic_effects() {
    let _gpu = serial();
    let t = |v: f64| Value::Track(utl_core::Track::fixed(v));
    // 四角形は x, y = 60〜99
    // クリッピング: 左 20 を切り取る。中心の位置を変更すると、残り(80〜99)が中央(70〜89)へ来る
    let Some(img) = render_effect(2, "ffffff", "クリッピング", &[("左", t(20.0))]) else { return };
    assert!(px(&img, 70, 80)[0] < 5 && px(&img, 90, 80)[0] > 240);
    let img = render_effect(2, "ffffff", "クリッピング", &[("左", t(20.0)), ("中心の位置を変更", Value::Bool(true))]).unwrap();
    assert!(px(&img, 72, 80)[0] > 240 && px(&img, 95, 80)[0] < 5, "{:?} {:?}", px(&img, 72, 80), px(&img, 95, 80));

    // グラデーション: 上が赤、下が青
    let img = render_effect(
        2,
        "ffffff",
        "グラデーション",
        &[("幅", t(40.0)), ("color", Value::Color(Color::parse_hex("ff0000").unwrap())), ("color2", Value::Color(Color::parse_hex("0000ff").unwrap()))],
    )
    .unwrap();
    let (top, bottom) = (px(&img, 80, 62), px(&img, 80, 97));
    assert!(top[0] > 200 && top[2] < 60 && bottom[2] > 200 && bottom[0] < 60, "{top:?} {bottom:?}");

    // 方向ブラー 90 度(横): 左右にはみ出し、上下にははみ出さない
    let img = render_effect(2, "ffffff", "方向ブラー", &[("範囲", t(20.0)), ("角度", t(90.0))]).unwrap();
    assert!(px(&img, 56, 80)[0] > 20, "{:?}", px(&img, 56, 80));
    assert!(px(&img, 80, 56)[0] < 5);

    // 放射ブラー: 円(半径 20)の外側の斜め(中心から約 22.6)に、中心方向の白がにじむ
    let plain = render_effect(1, "ffffff", "放射ブラー", &[("範囲", t(0.0))]).unwrap();
    let img = render_effect(1, "ffffff", "放射ブラー", &[("範囲", t(50.0))]).unwrap();
    assert!(plain[((64 * 160 + 64) * 4) as usize] < 5);
    assert!(px(&img, 80, 80)[0] > 240 && px(&img, 64, 64)[0] > 20, "{:?}", px(&img, 64, 64));

    // 色ずれ: 白の左端の外側に赤だけ、右端の外側に青だけが出る(またはその逆)
    let img = render_effect(2, "ffffff", "色ずれ", &[("ずれ幅", t(5.0))]).unwrap();
    let (l, r) = (px(&img, 57, 80), px(&img, 102, 80));
    assert!(l[1] < 5 && r[1] < 5 && (l[0] > 200) != (l[2] > 200) && (r[0] > 200) != (r[2] > 200), "{l:?} {r:?}");
    assert_eq!(px(&img, 80, 80), [255, 255, 255]);

    // クロマキー: 緑の四角は消え、赤の四角は残る
    let key = ("color", Value::Color(Color::parse_hex("00ff00").unwrap()));
    let img = render_effect(2, "00ff00", "クロマキー", std::slice::from_ref(&key)).unwrap();
    assert!(px(&img, 80, 80)[1] < 5, "{:?}", px(&img, 80, 80));
    let img = render_effect(2, "ff0000", "クロマキー", std::slice::from_ref(&key)).unwrap();
    assert!(px(&img, 80, 80)[0] > 240);

    // ルミナンスキー(暗い部分を透過): 暗い灰色は消え、白は残る
    let img = render_effect(2, "202020", "ルミナンスキー", &[]).unwrap();
    assert!(px(&img, 80, 80)[0] < 3);
    let img = render_effect(2, "ffffff", "ルミナンスキー", &[]).unwrap();
    assert!(px(&img, 80, 80)[0] > 240);
}

#[test]
fn fade_in_out() {
    let _gpu = serial();
    let Some((device, queue)) = gpu() else { return };
    // 30fps、0〜59 フレーム。イン・アウトとも 0.5 秒(15 フレーム)
    let mut p = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
    let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 59);
    o.source_mut().unwrap().set("type", Value::Int(0));
    o.add_effect(utl_core::Filter::new("フェード").unwrap());
    p.add(o);
    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    let mut level = |f: u64| {
        comp.render(&p, f, &media);
        px(&comp.read_output(), 80, 80)[0]
    };
    assert_eq!(level(0), 0, "最初のフレームは透明");
    let mid = level(7);
    assert!(mid > 100 && mid < 250, "途中 {mid}");
    assert_eq!(level(15), 255);
    assert_eq!(level(44), 255);
    assert!(level(52) < 250);
    assert_eq!(level(59), 0, "最後のフレームは透明");
}

#[test]
fn radial_blur_expands() {
    let _gpu = serial();
    let t = |v: f64| Value::Track(utl_core::Track::fixed(v));
    let Some(img) = render_effect(2, "ffffff", "放射ブラー", &[("範囲", t(40.0))]) else { return };
    // 四角形(60〜99)の外側 10px にも、中心から外へ向かってにじむ
    let row: Vec<u8> = (40..60).map(|x| px(&img, x, 80)[0]).collect();
    assert!(px(&img, 52, 80)[0] > 20, "{row:?}");
    // サイズ固定なら広がらない
    let img = render_effect(2, "ffffff", "放射ブラー", &[("範囲", t(40.0)), ("サイズ固定", Value::Bool(true))]).unwrap();
    assert!(px(&img, 52, 80)[0] < 3);
}

/// フィルタオブジェクトは、それより上のレイヤーまでの合成結果にだけ効く
#[test]
fn filter_object() {
    let _gpu = serial();
    let mut p = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
    // レイヤー 0: 白い四角(中央)、レイヤー 1: 単色化(青)、レイヤー 2: 白い四角(右下)
    let square = |p: &mut Project, layer: u32, x: f64| {
        let mut o = TimelineObject::new(ObjectKind::Shape, layer, 0, 9);
        let src = o.source_mut().unwrap();
        src.set("type", Value::Int(2));
        src.set("サイズ", track(30.0));
        src.set("color", Value::Color(Color::parse_hex("ffffff").unwrap()));
        o.filters.last_mut().unwrap().set("X", track(x));
        o.filters.last_mut().unwrap().set("Y", track(x));
        p.add(o);
    };
    square(&mut p, 0, 0.0);
    let mut mono = utl_core::Filter::new("単色化").unwrap();
    mono.set("color", Value::Color(Color::parse_hex("0000ff").unwrap()));
    mono.set("輝度を保持する", Value::Bool(false));
    let fo = TimelineObject::new_filter_object(mono, 1, 0, 9);
    assert_eq!(fo.kind(), ObjectKind::FilterObject);
    p.add(fo);
    square(&mut p, 2, 50.0);
    let Some(img) = render_pixels(&p) else { return };
    assert_eq!(px(&img, 80, 80), [0, 0, 255], "フィルタより上は青に");
    assert_eq!(px(&img, 130, 130), [255, 255, 255], "フィルタより下のレイヤーは影響を受けない");
    assert_eq!(px(&img, 5, 5), [0, 0, 0]);

    // ぼかしのフィルタオブジェクト: 縁がぼける。保存・読み込み後もフィルタオブジェクトのまま
    let mut q = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
    square(&mut q, 0, 0.0);
    let mut blur = utl_core::Filter::new("ぼかし").unwrap();
    blur.set("範囲", track(8.0));
    q.add(TimelineObject::new_filter_object(blur, 1, 0, 9));
    let img = render_pixels(&q).unwrap();
    let edge = px(&img, 97, 80)[0];
    assert!(edge > 10 && edge < 200, "edge={edge}");
    let text = utl_format::native::to_string(&q);
    let back = utl_format::native::from_str(&text).unwrap().project;
    assert_eq!(back.objects().iter().filter(|o| o.kind() == ObjectKind::FilterObject).count(), 1);
}

/// シーンチェンジ: 上のレイヤーの、直前(赤)と直後(青)の絵を切り替える。下のレイヤーはそのまま
#[test]
fn scene_change() {
    let _gpu = serial();
    let make = |kind: i64| {
        let mut p = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
        for (start, color) in [(0u64, "ff0000"), (20, "0000ff")] {
            let mut o = TimelineObject::new(ObjectKind::Shape, 0, start, start + 9);
            o.source_mut().unwrap().set("type", Value::Int(0));
            o.source_mut().unwrap().set("color", Value::Color(Color::parse_hex(color).unwrap()));
            p.add(o);
        }
        let mut sc = TimelineObject::new(ObjectKind::SceneChange, 1, 10, 19);
        sc.source_mut().unwrap().set("type", Value::Int(kind));
        p.add(sc);
        // 下のレイヤーの白い四角(中央、20)は切り替えの影響を受けない
        let mut w = TimelineObject::new(ObjectKind::Shape, 2, 0, 29);
        w.source_mut().unwrap().set("type", Value::Int(2));
        w.source_mut().unwrap().set("サイズ", track(20.0));
        p.add(w);
        p
    };
    let Some((device, queue)) = gpu() else { return };
    let media = FrameServer::new(Arc::new(NullBackend));
    let mut comp = Compositor::new(device, queue);
    let mut at = |p: &Project, f: u64, x: u32| at_y(&mut comp, &media, p, f, x, 40);
    // クロスフェード
    let p = make(0);
    let first = at(&p, 10, 40);
    let mid = at(&p, 14, 40);
    let last = at(&p, 19, 40);
    assert!(first[0] > 200 && first[2] < 120, "{first:?}");
    assert!(mid[0] > 80 && mid[2] > 80, "{mid:?}");
    assert!(last[2] > 200 && last[0] < 120, "{last:?}");
    let mid_white = at(&p, 14, 80);
    assert!(mid_white[0] > 80 && mid_white[2] > 80, "(80, 40) は白い四角の外 {mid_white:?}");

    // スライド(左へ): 途中では、左に前の絵(赤)、右に後の絵(青)
    let p = make(2);
    let (l, r) = (at(&p, 14, 5), at(&p, 14, 155));
    assert!(l[0] > 200 && l[2] < 10 && r[2] > 200 && r[0] < 10, "{l:?} {r:?}");
    // 下のレイヤー(中央の白い四角)は切り替えの影響を受けない
    assert_eq!(at_y(&mut comp, &media, &make(0), 14, 80, 80), [255, 255, 255]);

    // ワイプ(左から): 途中では、左が後の絵(青)、右が前の絵(赤)。マスク自体は描かれない
    let p = make(5);
    let (l, r) = (at_y(&mut comp, &media, &p, 14, 10, 40), at_y(&mut comp, &media, &p, 14, 150, 40));
    assert!(l[2] > 200 && l[0] < 10 && r[0] > 200 && r[2] < 10, "{l:?} {r:?}");
    // ワイプ(上から)
    let p = make(6);
    let (top, bottom) = (at_y(&mut comp, &media, &p, 14, 40, 5), at_y(&mut comp, &media, &p, 14, 40, 155));
    assert!(top[2] > 200 && bottom[0] > 200, "{top:?} {bottom:?}");
    // ワイプ(円): 中心付近は後の絵、角は前の絵
    let p = make(7);
    let (c, corner) = (at_y(&mut comp, &media, &p, 14, 60, 60), at_y(&mut comp, &media, &p, 14, 2, 2));
    assert!(c[2] > 200 && corner[0] > 200, "{c:?} {corner:?}");
    // ブラインド: 同じ縞の中で、上の部分は後の絵、下の部分は前の絵
    let p = make(8);
    let (stripe_top, stripe_bottom) = (at_y(&mut comp, &media, &p, 14, 40, 1), at_y(&mut comp, &media, &p, 14, 40, 15));
    assert!(stripe_top[2] > 200 && stripe_bottom[0] > 200, "{stripe_top:?} {stripe_bottom:?}");
    // 反転したワイプ(左から): 前の絵が左に縮み、右から後の絵が見える
    let mut p = make(5);
    let sc = p.objects().iter().find(|o| o.kind() == ObjectKind::SceneChange).unwrap().id;
    p.get_mut(sc).unwrap().source_mut().unwrap().set("反転", Value::Bool(true));
    let (l, r) = (at_y(&mut comp, &media, &p, 14, 10, 40), at_y(&mut comp, &media, &p, 14, 150, 40));
    assert!(l[0] > 200 && r[2] > 200, "{l:?} {r:?}");
}

fn at_y(comp: &mut Compositor, media: &FrameServer, p: &Project, f: u64, x: u32, y: u32) -> [u8; 3] {
    let r = comp.render(p, f, media);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    px(&comp.read_output(), x, y)
}

/// 直前オブジェクト(1 つ上のレイヤーにだけ効果を足す)と、部分フィルタ(形の中だけ効果)
#[test]
fn prev_object_and_partial_filter() {
    let _gpu = serial();
    let mut p = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
    let square = |p: &mut Project, layer: u32, x: f64, color: &str| {
        let mut o = TimelineObject::new(ObjectKind::Shape, layer, 0, 9);
        let src = o.source_mut().unwrap();
        src.set("type", Value::Int(2));
        src.set("サイズ", track(40.0));
        src.set("color", Value::Color(Color::parse_hex(color).unwrap()));
        o.filters.last_mut().unwrap().set("X", track(x));
        p.add(o);
    };
    // レイヤー 0: 左の白、レイヤー 1: 右の白、レイヤー 2: 直前オブジェクト(反転 = 輝度反転)
    square(&mut p, 0, -40.0, "ffffff");
    square(&mut p, 1, 40.0, "ffffff");
    let mut prev = TimelineObject::new(ObjectKind::PrevObject, 2, 0, 9);
    let mut inv = utl_core::Filter::new("反転").unwrap();
    inv.set("輝度反転", Value::Bool(true));
    prev.add_effect(inv);
    p.add(prev);
    let Some(img) = render_pixels(&p) else { return };
    assert_eq!(px(&img, 40, 80), [255, 255, 255], "2 つ上のレイヤーには効かない");
    assert!(px(&img, 120, 80)[0] < 10, "1 つ上のレイヤーは反転して黒に {:?}", px(&img, 120, 80));

    // 部分フィルタ: 赤い背景の中央の円(直径 60)だけ単色化(青)。反転なら円の外だけ
    for invert in [false, true] {
        let mut q = Project::new(ProjectSettings { width: 160, height: 160, ..Default::default() });
        let mut bg = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
        bg.source_mut().unwrap().set("type", Value::Int(0));
        bg.source_mut().unwrap().set("color", Value::Color(Color::parse_hex("ff0000").unwrap()));
        q.add(bg);
        let mut pf = TimelineObject::new(ObjectKind::PartialFilter, 1, 0, 9);
        pf.source_mut().unwrap().set("サイズ", track(60.0));
        pf.source_mut().unwrap().set("マスクの反転", Value::Bool(invert));
        let mut mono = utl_core::Filter::new("単色化").unwrap();
        mono.set("color", Value::Color(Color::parse_hex("0000ff").unwrap()));
        mono.set("輝度を保持する", Value::Bool(false));
        pf.add_effect(mono);
        q.add(pf);
        let img = render_pixels(&q).unwrap();
        let (center, corner) = (px(&img, 80, 80), px(&img, 5, 5));
        if invert {
            assert!(center[0] > 240 && corner[2] > 240, "反転: {center:?} {corner:?}");
        } else {
            assert!(center[2] > 240 && center[0] < 10 && corner[0] > 240, "{center:?} {corner:?}");
        }
    }
}

/// 文字毎に個別オブジェクト: 回転が文字ごとに効く(並びは横のまま)
#[test]
fn per_char_objects() {
    let _gpu = serial();
    let text = |per_char: bool, rot: f64, vib: bool| {
        let mut p = Project::new(ProjectSettings { width: 320, height: 320, ..Default::default() });
        let mut o = TimelineObject::new(ObjectKind::Text, 0, 0, 9);
        let src = o.source_mut().unwrap();
        src.set("text", Value::Text("あいうえ".into()));
        src.set("サイズ", track(40.0));
        src.set("align", Value::Int(4));
        src.set("文字毎に個別オブジェクト", Value::Bool(per_char));
        o.filters.last_mut().unwrap().set("回転", track(rot));
        if vib {
            let mut f = utl_core::Filter::new("振動").unwrap();
            f.set("X", track(0.0));
            f.set("Y", track(30.0));
            o.add_effect(f);
        }
        p.add(o);
        render_pixels(&p)
    };
    let bbox = |img: &[u8]| {
        let ink: Vec<(u32, u32)> = (0..320u32).flat_map(|y| (0..320u32).map(move |x| (x, y))).filter(|&(x, y)| img[((y * 320 + x) * 4) as usize] > 128).collect();
        let (x0, x1) = (ink.iter().map(|p| p.0).min().unwrap(), ink.iter().map(|p| p.0).max().unwrap());
        let (y0, y1) = (ink.iter().map(|p| p.1).min().unwrap(), ink.iter().map(|p| p.1).max().unwrap());
        (x1 - x0, y1 - y0)
    };
    let Some(whole) = text(false, 90.0, false) else { return };
    let (ww, wh) = bbox(&whole);
    assert!(wh > ww * 2, "全体の回転は縦長: {ww}x{wh}");
    let per = text(true, 90.0, false).unwrap();
    let (pw, ph) = bbox(&per);
    assert!(pw > ph * 2, "文字ごとの回転は横に並んだまま: {pw}x{ph}");
    // 回転なしなら、文字毎でも見た目はほぼ同じ
    let (a, b) = (bbox(&text(false, 0.0, false).unwrap()), bbox(&text(true, 0.0, false).unwrap()));
    assert!(a.0.abs_diff(b.0) <= 3 && a.1.abs_diff(b.1) <= 3, "{a:?} {b:?}");
    // 振動は文字ごとに違う(全体の振動なら高さは変わらないが、文字ごとならばらつく)
    let (_, vh_whole) = bbox(&text(false, 0.0, true).unwrap());
    let (_, vh_per) = bbox(&text(true, 0.0, true).unwrap());
    assert!(vh_per >= vh_whole + 3, "{vh_whole} → {vh_per}");
}
