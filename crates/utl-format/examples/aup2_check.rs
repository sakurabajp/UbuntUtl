//! .aup2 を読み込んで、読み込めたオブジェクトと警告を表示する(確認用)
fn main() {
    let path = std::env::args().nth(1).expect("ファイルを指定してください");
    let loaded = utl_format::aup2::import(std::path::Path::new(&path), &Default::default()).unwrap();
    let p = &loaded.project;
    let mut kinds = std::collections::BTreeMap::new();
    for o in p.objects() {
        *kinds.entry(o.kind().label()).or_insert(0) += 1;
    }
    println!("{}x{} {}fps 長さ {} フレーム, オブジェクト {}", p.settings.width, p.settings.height, p.settings.rate.rate, p.objects().iter().map(|o| o.end + 1).max().unwrap_or(0), p.objects().len());
    println!("{kinds:?}");
    for w in &loaded.warnings {
        println!("警告: {w}");
    }
    if let Some(out) = std::env::args().nth(2) {
        let mut q = loaded.project.clone();
        let media: Vec<_> = q.objects().iter().filter(|o| matches!(o.kind(), utl_core::ObjectKind::Video | utl_core::ObjectKind::Image | utl_core::ObjectKind::Audio)).map(|o| o.id).collect();
        for id in media {
            q.remove(id);
        }
        utl_format::native::save(&q, std::path::Path::new(&out)).unwrap();
    }
}

