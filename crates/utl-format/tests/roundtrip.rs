use utl_core::{Motion, ObjectKind, Project, ProjectSettings, TimelineObject, Track, Value};
use utl_format::{exo, native, ExoOptions};

fn sample_project() -> Project {
    let mut p = Project::new(ProjectSettings::default());

    let mut text = TimelineObject::new(ObjectKind::Text, 0, 0, 89);
    text.source_mut().unwrap().set("text", Value::Text("こんにちは\n世界 \\ test".into()));
    text.filters
        .last_mut()
        .unwrap()
        .set("X", Value::Track(Track::new(-100.0, 100.0, Motion::Linear)));
    text.add_effect(utl_core::Filter::new("縁取り").unwrap());
    p.add(text);

    // 中間点つきの図形(X: -200 → 0 → 200, 透明度は移動無し)
    let mut shape = TimelineObject::new(ObjectKind::Shape, 3, 0, 59);
    shape.filters.last_mut().unwrap().set("X", Value::Track(Track::new(-200.0, 200.0, Motion::Linear)));
    shape.normalize_tracks();
    shape.add_midpoint(30);
    if let Some(Value::Track(t)) = shape.filters.last_mut().unwrap().get_mut("X") {
        // 追加直後は補間値が入る。保存時は小数 1 桁に丸められるので、きりの良い値にしておく
        *t.point_mut(1) = 0.0;
    }
    p.add(shape);

    p.update_layer(3, |l| {
        l.hidden = true;
        l.name = "背景\nレイヤー".into();
    });
    p.update_layer(1, |l| l.locked = true);

    let mut video = TimelineObject::new(ObjectKind::Video, 1, 30, 119);
    video.source_mut().unwrap().set("file", Value::Path("/home/user/動画/素材.mp4".into()));
    video.group = Some(1);
    p.add(video);

    let mut audio = TimelineObject::new(ObjectKind::Audio, 2, 30, 119);
    audio.source_mut().unwrap().set("file", Value::Path("/home/user/動画/素材.mp4".into()));
    audio.group = Some(1);
    p.add(audio);
    p
}

/// ID の振り直しを無視して比較する
fn normalized(p: &Project) -> Vec<TimelineObject> {
    let mut v: Vec<_> = p.objects().to_vec();
    v.sort_by_key(|o| (o.start, o.layer));
    for o in &mut v {
        o.id = utl_core::ObjectId(0);
    }
    v
}

#[test]
fn native_roundtrip() {
    let p = sample_project();
    let text = native::to_string(&p);
    assert!(text.starts_with("[utl]\nversion=1\n[exedit]\n"));
    assert!(text.contains("text=こんにちは\\n世界 \\\\ test"));
    let loaded = native::from_str(&text).unwrap();
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(normalized(&loaded.project), normalized(&p));
    assert_eq!(loaded.project.settings, p.settings);
    assert_eq!(loaded.project.layers, p.layers);
}

#[test]
fn exo_roundtrip() {
    let p = sample_project();
    let opts = ExoOptions::default();
    let (bytes, warnings) = exo::to_bytes(&p, &opts);
    // 非表示レイヤーは .exo に保存できない旨の警告だけが出る
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("非表示"));

    let text = encoding_rs::SHIFT_JIS.decode(&bytes).0;
    assert!(text.starts_with("[exedit]\r\nwidth=1920\r\n"));
    assert!(text.contains("[0]\r\nstart=1\r\nend=90\r\nlayer=1\r\n"));
    assert!(text.contains("_name=テキスト\r\n"));
    assert!(text.contains("X=-100.0,100.0,1\r\n"));
    assert!(text.contains("file=Z:\\home\\user\\動画\\素材.mp4\r\n"));
    assert!(text.contains("audio=1\r\n"));
    // 中間点は chain=1 の区間に分かれる
    assert!(text.contains("start=31\r\nend=60\r\nlayer=4\r\noverlay=1\r\ncamera=0\r\nchain=1\r\n"), "{text}");
    assert!(text.contains("X=-200.0,0.0,1\r\n") && text.contains("X=0.0,200.0,1\r\n"));

    let loaded = exo::from_bytes(&bytes, &opts).unwrap();
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(normalized(&loaded.project), normalized(&p));
}

/// AviUtl が出力する形式の .exo を読めること(未知のフィルタは保持される)
#[test]
fn import_aviutl_style_exo() {
    let src = "[exedit]\r\nwidth=1280\r\nheight=720\r\nrate=30\r\nscale=1\r\nlength=60\r\naudio_rate=44100\r\naudio_ch=2\r\n\
[0]\r\nstart=1\r\nend=60\r\nlayer=1\r\noverlay=1\r\ncamera=0\r\n\
[0.0]\r\n_name=図形\r\nサイズ=100\r\n縦横比=0.0\r\nライン幅=4000\r\ntype=1\r\ncolor=ff0000\r\nname=\r\n\
[0.1]\r\n_name=未知のフィルタ\r\nfoo=1,2,3\r\n\
[0.2]\r\n_name=標準描画\r\nX=0.0\r\nY=0.0\r\nZ=0.0\r\n拡大率=100.00\r\n透明度=0.0\r\n回転=0.00\r\nblend=0\r\n";
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(src);
    let loaded = exo::from_bytes(&bytes, &ExoOptions::default()).unwrap();
    let p = &loaded.project;
    assert_eq!(p.settings.width, 1280);
    assert_eq!(p.objects().len(), 1);
    let o = &p.objects()[0];
    assert_eq!((o.start, o.end, o.layer), (0, 59, 0));
    assert_eq!(o.kind(), ObjectKind::Shape);
    assert_eq!(o.filters[1].get("foo"), Some(&Value::Raw("1,2,3".into())));

    // 書き戻しても同じ内容になる
    let (out, _) = exo::to_bytes(p, &ExoOptions::default());
    let out = encoding_rs::SHIFT_JIS.decode(&out).0.into_owned();
    assert_eq!(out, src);
}

/// シーン・カメラ制御・拡張描画を含むプロジェクトが .utl で保存・復元できること
#[test]
fn scenes_and_3d_roundtrip() {
    let mut p = sample_project();
    let mut cam = TimelineObject::new(ObjectKind::Camera, 10, 0, 59);
    cam.source_mut().unwrap().set("Z", Value::Track(Track::new(-1024.0, -2048.0, Motion::Linear)));
    p.add(cam);
    let s1 = p.add_scene().unwrap();
    let s3 = 3;
    p.set_scene_info(s1, utl_core::SceneInfo { name: "オープ\nニング".into(), width: 640, height: 360, alpha: true });
    p.set_scene_info(s3, utl_core::SceneInfo { name: String::new(), width: 100, height: 50, alpha: false });
    p.switch_scene(s1);
    let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 29);
    o.camera = true;
    o.toggle_extended_draw();
    o.filters.last_mut().unwrap().set("Y軸回転", Value::Track(Track::new(0.0, 360.0, Motion::Linear)));
    p.add(o);
    p.update_layer(0, |l| l.locked = true);
    p.switch_scene(0);
    let mut so = TimelineObject::new(ObjectKind::Scene, 11, 0, 29);
    so.source_mut().unwrap().set("scene", Value::Int(1));
    p.add(so);
    p.add(TimelineObject::new(ObjectKind::SceneAudio, 12, 0, 29));
    // シーン 1 を編集中の状態で保存する
    p.switch_scene(s1);
    p.toggle_marker(0);
    p.markers.insert(299, "サビ\n前".into());

    let text = native::to_string(&p);
    assert!(text.contains("[utl]\nversion=1\nscene=1\n"));
    assert!(text.contains("[scene.1]\nname=オープ\\nニング\nwidth=640\nheight=360\nalpha=1\n"), "{text}");
    assert!(text.contains("[scene.1.layer.1]\nlocked=1\n"));
    assert!(text.contains("[scene.1.0.1]\n_name=拡張描画\n"));
    let loaded = native::from_str(&text).unwrap();
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let q = loaded.project;
    assert_eq!(q.current_scene(), 1);
    assert_eq!(q.scene_ids(), vec![0, 1, 3]);
    assert_eq!(q.scene_name(1), "オープ\nニング");
    assert_eq!(q.scene_info(3), p.scene_info(3));
    assert_eq!(q.markers, p.markers);
    for index in [0, 1, 3] {
        let (a, b) = (p.with_scene(index), q.with_scene(index));
        assert_eq!(normalized(&a), normalized(&b), "シーン {index}");
        assert_eq!(a.layers, b.layers);
    }

    // .exo には編集中のシーンだけが、そのシーンの大きさで入る
    let (bytes, _) = exo::to_bytes(&p, &ExoOptions::default());
    let text = encoding_rs::SHIFT_JIS.decode(&bytes).0.into_owned();
    assert!(text.starts_with("[exedit]\r\nwidth=640\r\nheight=360\r\n"));
    assert_eq!(text.matches("_name=").count(), 2);
    // Root のシーンオブジェクトは .exo に入れると注意が出る
    let (_, warnings) = exo::to_bytes(&p.with_scene(0), &ExoOptions::default());
    assert!(warnings.iter().any(|w| w.contains("シーンオブジェクト")), "{warnings:?}");
}
