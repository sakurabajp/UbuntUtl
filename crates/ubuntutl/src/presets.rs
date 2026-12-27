//! エイリアス: 装飾・加工を済ませたオブジェクト(複数可。字幕 + フィルタオブジェクトなど)を保存して使い回す。
//!
//! `~/.local/share/ubuntutl/presets/名前.utl` に、ふつうのプロジェクト形式で保存する
//! (先頭フレーム 0・一番上のレイヤー 0 にそろえる)。使い方は 2 通り:
//! - 追加: 位置関係を保ったまま、現在フレームの空いているレイヤーに置く
//! - 装飾を適用: 選択中の同じ種類のオブジェクトの、内容(テキスト・ファイル)・長さ・位置は残して、
//!   フィルタ・パラメータ(装飾や効果)を置き換える(1 つのオブジェクトのエイリアスのみ)

use std::path::{Path, PathBuf};
use utl_core::{ObjectId, ObjectKind, Project, ProjectSettings, TimelineObject, Value};
use utl_format::native;

/// 既定の保存場所(以前の presets フォルダがあれば aliases へ移す)
pub fn default_dir() -> PathBuf {
    let dir = crate::settings::data_dir().join("aliases");
    let old = crate::settings::data_dir().join("presets");
    if !dir.exists() && old.is_dir() {
        let _ = std::fs::rename(&old, &dir);
    }
    dir
}

/// AviUtl のエイリアス(.exa)を読み込み、`dir` にエイリアスとして保存する。保存した名前と警告を返す
pub fn import_exa(dir: &Path, path: &Path, opts: &utl_format::ExoOptions, settings: &ProjectSettings) -> Result<(String, Vec<String>), String> {
    let (obj, warnings) = utl_format::exa::import(path, opts).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path.file_stem().map_or_else(|| "エイリアス".into(), |s| s.to_string_lossy().into_owned());
    save(dir, &name, &[obj], settings)?;
    Ok((name, warnings))
}

/// 名前をファイル名に使える形にする(使えない文字は「_」に)
fn file_name(name: &str) -> String {
    let n: String = name.trim().chars().map(|c| if matches!(c, '/' | '\\' | '\0') || c.is_control() { '_' } else { c }).collect();
    let n = n.trim_start_matches('.').to_string();
    if n.is_empty() { "エイリアス".into() } else { n }
}

/// 保存済みのエイリアス(名前順)
pub fn list(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == native::EXTENSION))
                .filter_map(|p| Some((p.file_stem()?.to_string_lossy().into_owned(), p)))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|(n, _)| n.to_lowercase());
    v
}

/// `objs` をエイリアス `name` として保存する(同じ名前があれば上書き)
pub fn save(dir: &Path, name: &str, objs: &[TimelineObject], settings: &ProjectSettings) -> Result<PathBuf, String> {
    let base_start = objs.iter().map(|o| o.start).min().ok_or("オブジェクトを選んでください")?;
    let base_layer = objs.iter().map(|o| o.layer).min().unwrap_or(0);
    let mut p = Project::new(settings.clone());
    for o in objs {
        let mut n = o.clone();
        n.id = ObjectId(0);
        n.layer -= base_layer;
        n.move_to(o.start - base_start);
        p.add(n);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.{}", file_name(name), native::EXTENSION));
    native::save(&p, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// エイリアスのオブジェクト(先頭フレーム 0・一番上のレイヤー 0)
pub fn load(path: &Path, opts: &utl_format::ExoOptions) -> Result<Vec<TimelineObject>, String> {
    let loaded = native::load_with(path, opts).map_err(|e| format!("{}: {e}", path.display()))?;
    let objs = loaded.project.objects().to_vec();
    if objs.is_empty() {
        return Err(format!("{}: オブジェクトがありません", path.display()));
    }
    Ok(objs)
}

/// 本体のうち、オブジェクトごとの「内容」で、装飾の適用では置き換えないパラメータ
const CONTENT_KEYS: [&str; 2] = ["text", "file"];

/// `target` に、同じ種類の `preset` の装飾(フィルタ・パラメータ・クリッピングなど)を適用する。
/// 内容(テキスト・ファイル)・長さ・位置(レイヤー・フレーム)・中間点・グループはそのまま。適用したら true
pub fn apply_style(target: &mut TimelineObject, preset: &TimelineObject) -> bool {
    if target.kind() != preset.kind() || target.kind() == ObjectKind::Other {
        return false;
    }
    let mut filters = preset.filters.clone();
    // 本体の内容は元のものを残す
    if let (Some(new_src), Some(old_src)) = (filters.first_mut(), target.source()) {
        for key in CONTENT_KEYS {
            if let Some(v) = old_src.get(key) {
                new_src.set(key, v.clone());
            }
        }
    }
    // エイリアスの中間点の値は使えないので、各トラックは中間点なしの値として受け取る
    for f in &mut filters {
        for (_, v) in &mut f.params {
            if let Value::Track(t) = v {
                t.mids.clear();
                if t.motion == utl_core::Motion::Fixed {
                    t.end = t.start;
                }
            }
        }
    }
    target.filters = filters;
    target.clipping = preset.clipping;
    target.camera = preset.camera;
    target.normalize_tracks();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{Filter, Track};

    fn text(layer: u32, start: u64, end: u64, s: &str) -> TimelineObject {
        let mut o = TimelineObject::new(ObjectKind::Text, layer, start, end);
        o.source_mut().unwrap().set("text", Value::Text(s.into()));
        o
    }

    #[test]
    fn save_load_and_apply() {
        let dir = std::env::temp_dir().join(format!("utl-presets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // 装飾した字幕 + その下のフィルタオブジェクト(レイヤー 5・6、フレーム 100〜)
        let mut sub = text(5, 100, 189, "見本");
        let src = sub.source_mut().unwrap();
        src.set("type", Value::Int(3));
        src.set("color", Value::Color(utl_core::Color { r: 255, g: 200, b: 0 }));
        src.set("align", Value::Int(7));
        sub.filters.last_mut().unwrap().set("Y", Value::Track(Track::fixed(400.0)));
        sub.add_effect(Filter::new("縁取り").unwrap());
        let fo = TimelineObject::new_filter_object(Filter::new("ぼかし").unwrap(), 6, 100, 189);
        let settings = ProjectSettings::default();
        let path = save(&dir, "黄色い字幕/太縁", &[sub.clone(), fo], &settings).unwrap();
        assert_eq!(path.file_name().unwrap().to_string_lossy(), "黄色い字幕_太縁.utl");
        assert_eq!(list(&dir).len(), 1);
        assert_eq!(list(&dir)[0].0, "黄色い字幕_太縁");

        let objs = load(&path, &Default::default()).unwrap();
        assert_eq!(objs.len(), 2);
        assert_eq!(objs.iter().map(|o| (o.layer, o.start, o.end)).min(), Some((0, 0, 89)));
        assert!(objs.iter().any(|o| o.kind() == ObjectKind::FilterObject && o.layer == 1));
        let preset = objs.iter().find(|o| o.kind() == ObjectKind::Text).unwrap();

        // 別の字幕(中間点あり)に装飾だけを適用: 内容・位置・長さ・中間点は残る
        let mut other = text(2, 300, 359, "本文");
        other.add_midpoint(330);
        let before = other.clone();
        assert!(apply_style(&mut other, preset));
        let s = other.source().unwrap();
        assert_eq!(s.get("text"), Some(&Value::Text("本文".into())));
        assert_eq!(s.get("type"), Some(&Value::Int(3)));
        assert_eq!(s.get("align"), Some(&Value::Int(7)));
        assert_eq!((other.layer, other.start, other.end, other.midpoints.clone()), (before.layer, before.start, before.end, before.midpoints));
        assert!(other.filters.iter().any(|f| f.name == "縁取り"));
        assert!(matches!(other.filters.last().unwrap().get("Y"), Some(Value::Track(t)) if t.start == 400.0 && t.mids == [400.0]));
        // 種類が違えば適用しない
        let mut shape = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
        assert!(!apply_style(&mut shape, preset));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exa_import_becomes_alias() {
        let dir = std::env::temp_dir().join(format!("utl-alias-exa-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let o = text(3, 50, 79, "AviUtl から");
        let exa = dir.join("見出し.exa");
        utl_format::exa::export(&o, &ProjectSettings::default(), &exa, &Default::default()).unwrap();
        let store = dir.join("aliases");
        let (name, warnings) = import_exa(&store, &exa, &Default::default(), &ProjectSettings::default()).unwrap();
        assert_eq!(name, "見出し");
        assert!(warnings.is_empty());
        let objs = load(&list(&store)[0].1, &Default::default()).unwrap();
        assert_eq!((objs.len(), objs[0].start, objs[0].end), (1, 0, 29));
        assert_eq!(objs[0].source().unwrap().get("text"), Some(&Value::Text("AviUtl から".into())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
