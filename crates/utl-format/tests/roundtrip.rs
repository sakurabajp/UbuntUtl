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
