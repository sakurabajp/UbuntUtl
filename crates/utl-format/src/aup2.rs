//! AviUtl ExEdit2 のプロジェクトファイル `.aup2` の読み込み(書き出しは未対応)。
//!
//! 形式(実物のファイルから読み取ったもの):
//! - UTF-8 テキスト・CRLF。`[project]`、`[scene.N]`(シーンの設定)、`[番号]`(オブジェクト)、`[番号.番号]`(フィルタ)
//! - オブジェクトは `layer`(0 始まり)と `frame=開始,終了`(0 始まり、終了を含む)。直前の `[scene.N]` に属する
//! - フィルタは `effect.name` と、日本語の項目名(画面の表示名)= 値。無効にしたフィルタは `effect.disable=1`
//! - トラックは `値` か `開始,終了,移動方法の名前,設定`(例: `-78,-60,直線移動,0`)
//! - 選択肢は名前で書く(`文字揃え=中央揃え[中]`、`合成モード=通常`)。色は 16 進、テキストは `\n` でエスケープ
//! - 動画・音声の「再生位置」は秒(`開始,終了,再生範囲,0`)
//! - 動画の音声は、別のオブジェクト(`動画ファイル` + `音声再生`)になっている
//!
//! 中間点の書き方は手元の実物に無かったため、`frame=開始,中間点…,終了` と
//! `値,値…,移動方法` の形を想定して読む(未確認。docs/DESIGN.md 参照)。

use crate::exedit::unescape_text;
use crate::ini::{Document, Section};
use crate::{ExoOptions, FormatError, Loaded};
use std::collections::BTreeMap;
use std::path::Path;
use utl_core::registry::{self, FilterRole, ParamKind};
use utl_core::{Filter, FrameRate, Motion, ObjectKind, Project, ProjectSettings, SceneInfo, TimelineObject, Track, Value};

pub const EXTENSION: &str = "aup2";

/// AviUtl ExEdit2 の合成モードの名前(番号は .exo の blend と同じ並び)
const BLEND_MODES: [&str; 13] = ["通常", "加算", "減算", "乗算", "スクリーン", "オーバーレイ", "比較(明)", "比較(暗)", "輝度", "色差", "陰影", "明暗", "差分"];

/// 画面の整理用など、読み込まなくてよい項目
const IGNORED_KEYS: [&str; 8] = ["Group", "Group2", "Group3", "Group4", "トラック", "音声付き", "YUV", "プリセット適用"];

pub fn import(path: &Path, opts: &ExoOptions) -> Result<Loaded, FormatError> {
    let bytes = std::fs::read(path)?;
    from_text(&String::from_utf8_lossy(&bytes), opts)
}

/// 読み込み中の状態(警告の集計など)
struct Ctx<'a> {
    opts: &'a ExoOptions,
    fps: f64,
    warnings: Vec<String>,
    /// 読み込めなかったフィルタ → 個数
    unsupported: BTreeMap<String, usize>,
    /// 読み込めなかった項目「フィルタ: 項目」 → 個数
    unknown_keys: BTreeMap<String, usize>,
    disabled: usize,
}

impl Ctx<'_> {
    fn note(&mut self, msg: String) {
        if !self.warnings.contains(&msg) {
            self.warnings.push(msg);
        }
    }
}

pub fn from_text(text: &str, opts: &ExoOptions) -> Result<Loaded, FormatError> {
    let doc = Document::parse(text);
    if doc.section("project").is_none() {
        return Err(FormatError::Invalid("[project] セクションがありません(.aup2 ではありません)".into()));
    }
    let scene0 = doc.section("scene.0").ok_or_else(|| FormatError::Invalid("[scene.0] セクションがありません".into()))?;
    let num = |sec: &Section, key: &str| sec.get(key).and_then(|v| v.trim().parse::<f64>().ok());
    let settings = ProjectSettings {
        width: num(scene0, "video.width").unwrap_or(1920.0).max(1.0) as u32,
        height: num(scene0, "video.height").unwrap_or(1080.0).max(1.0) as u32,
        rate: FrameRate::new(num(scene0, "video.rate").unwrap_or(30.0).max(1.0) as u32, num(scene0, "video.scale").unwrap_or(1.0).max(1.0) as u32),
        audio_rate: num(scene0, "audio.rate").unwrap_or(48000.0) as u32,
        audio_ch: 2,
    };
    let fps = settings.rate.rate as f64 / settings.rate.scale as f64;
    let mut project = Project::new(settings);
    let mut ctx = Ctx { opts, fps, warnings: Vec::new(), unsupported: BTreeMap::new(), unknown_keys: BTreeMap::new(), disabled: 0 };

    // セクションを順に読み、オブジェクトを直前のシーンに振り分ける
    let mut scene: Option<u32> = None;
    let mut objects: Vec<(u32, String, &Section, Vec<&Section>)> = Vec::new();
    for sec in &doc.sections {
        let name = sec.name.as_str();
        if let Some(n) = name.strip_prefix("scene.") {
            let Some(index) = n.trim().parse::<u32>().ok().filter(|i| *i < utl_core::MAX_SCENES) else {
                ctx.note(format!("[{name}] のシーン番号が範囲外のため、このシーンを読み込みませんでした"));
                scene = None;
                continue;
            };
            scene = Some(index);
            if index != 0 {
                let p = &project.settings;
                let info = SceneInfo {
                    name: sec.get("name").map(unescape_text).unwrap_or_default(),
                    width: num(sec, "video.width").map_or(p.width, |v| v.max(1.0) as u32),
                    height: num(sec, "video.height").map_or(p.height, |v| v.max(1.0) as u32),
                    alpha: false,
                };
                project.set_scene_info(index, info);
            }
            let rate = (num(sec, "video.rate"), num(sec, "video.scale").unwrap_or(1.0));
            if let (Some(r), s) = rate
                && (r / s.max(1.0) - fps).abs() > 1e-6
            {
                ctx.note(format!("シーン「{}」のフレームレートが Root と違います(UbuntUtl では全シーン共通のため、Root に合わせます)", sec.get("name").unwrap_or(n)));
            }
            continue;
        }
        if !name.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(scene) = scene else { continue };
        match name.split_once('.') {
            None => objects.push((scene, name.to_string(), sec, Vec::new())),
            Some((parent, _)) => match objects.last_mut() {
                Some((_, p, _, effects)) if p == parent => effects.push(sec),
                _ => ctx.note(format!("[{name}] の親オブジェクトがありません")),
            },
        }
    }

    for (scene, name, header, effects) in objects {
        let Some(mut obj) = convert_object(&name, header, &effects, &mut ctx) else { continue };
        obj.normalize_tracks();
        project.switch_scene(scene);
        if project.can_place(obj.layer, obj.start, obj.end, None) {
            project.add(obj);
        } else {
            ctx.note(format!("オブジェクト[{name}]が他と重なっているため読み込みませんでした"));
        }
    }
    let shown = doc.section("project").and_then(|p| p.get("display.scene")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if !project.switch_scene(shown) {
        project.switch_scene(0);
    }

    let mut warnings = ctx.warnings;
    for (f, n) in &ctx.unsupported {
        warnings.push(format!("未対応のフィルタ「{f}」を読み込みませんでした({n} か所)"));
    }
    if !ctx.unknown_keys.is_empty() {
        let list: Vec<String> = ctx.unknown_keys.keys().cloned().collect();
        warnings.push(format!("未対応の項目を読み飛ばしました: {}", list.join("、")));
    }
    if ctx.disabled > 0 {
        warnings.push(format!("無効にされていたフィルタ {} 個は読み込みませんでした", ctx.disabled));
    }
    Ok(Loaded { project, warnings })
}

/// オブジェクト 1 つを変換する。読み込めなければ警告を出して None
fn convert_object(name: &str, header: &Section, effects: &[&Section], ctx: &mut Ctx) -> Option<TimelineObject> {
    let layer = header.get("layer").and_then(|v| v.trim().parse::<u32>().ok());
    let frames: Vec<u64> = header.get("frame").unwrap_or("").split(',').filter_map(|v| v.trim().parse().ok()).collect();
    let (Some(layer), [start, .., end]) = (layer, frames.as_slice()) else {
        ctx.note(format!("[{name}] の layer / frame が読めないため読み込みませんでした"));
        return None;
    };
    if end < start {
        ctx.note(format!("[{name}] の frame が不正なため読み込みませんでした"));
        return None;
    }
    let (start, end) = (*start, *end);
    let midpoints = frames[1..frames.len() - 1].to_vec();

    // 有効なフィルタだけ
    let mut list: Vec<&Section> = Vec::new();
    for sec in effects {
        if sec.get("effect.disable").is_some_and(|v| v.trim() == "1") {
            ctx.disabled += 1;
        } else {
            list.push(sec);
        }
    }
    let first = list.first().and_then(|s| s.get("effect.name"))?.to_string();
    let has = |n: &str| list.iter().any(|s| s.get("effect.name") == Some(n));

    // 動画ファイル + 音声再生(標準描画なし)は、動画の音声のオブジェクト
    let video_audio = first == registry::VIDEO_FILE && has("音声再生") && !has(registry::STANDARD_DRAW);
    // フレームバッファは、それまでの画面にフィルタをかけるオブジェクト(= フィルタオブジェクト)
    let frame_buffer = first == "フレームバッファ";

    let mut filters: Vec<Filter> = Vec::new();
    for (i, sec) in list.iter().enumerate() {
        let ename = sec.get("effect.name").unwrap_or("");
        let f = match ename {
            registry::VIDEO_FILE if i == 0 && video_audio => Some(convert_filter(registry::AUDIO_FILE, ename, sec, ctx)),
            "フレームバッファ" | "基本出力" if frame_buffer => {
                if ename == "基本出力" && !is_default_basic_output(sec) {
                    ctx.note("フレームバッファの「基本出力」の位置・拡大率・透明度は読み込んでいません".into());
                }
                None
            }
            _ => convert_effect(ename, sec, ctx),
        };
        filters.extend(f);
    }
    if filters.is_empty() {
        return None;
    }

    let source = &filters[0];
    let source_role = source.def().map(|d| d.role);
    let mut o = match source_role {
        Some(FilterRole::Source) => {
            let kind = ObjectKind::from_filter_name(&source.name);
            let mut o = TimelineObject::new(kind, layer, start, end);
            let default_output = o.filters.pop().filter(|f| f.def().is_some_and(|d| d.role == FilterRole::Output));
            // .aup2 は 本体 → 標準描画(音声再生)→ フィルタ効果 の順。UbuntUtl は 本体 → 効果 → 標準描画
            let is_output = |f: &Filter| f.def().is_some_and(|d| d.role == FilterRole::Output);
            let output = filters.iter().rposition(is_output).map(|i| filters.remove(i)).or(default_output);
            filters.retain(|f| !is_output(f));
            o.filters = filters;
            o.filters.extend(output);
            o
        }
        Some(FilterRole::Effect) => {
            // 先頭がフィルタ効果: フィルタオブジェクト
            let mut it = filters.into_iter();
            let mut o = TimelineObject::new_filter_object(it.next().unwrap(), layer, start, end);
            o.filters.extend(it.filter(|f| f.def().is_none_or(|d| d.role == FilterRole::Effect)));
            o
        }
        _ => {
            ctx.note(format!("[{name}] の本体「{first}」が読めないため、このオブジェクトを読み込みませんでした"));
            return None;
        }
    };
    o.midpoints = midpoints;
    Some(o)
}

fn is_default_basic_output(sec: &Section) -> bool {
    let v = |k: &str, d: f64| sec.get(k).and_then(|s| s.split(',').next()?.trim().parse::<f64>().ok()).is_none_or(|x| (x - d).abs() < 1e-9);
    v("X", 0.0) && v("Y", 0.0) && v("拡大率", 100.0) && v("透明度", 0.0) && sec.get("合成モード").is_none_or(|m| m == "通常")
}

/// フィルタ 1 つを変換する(未対応なら None)
fn convert_effect(name: &str, sec: &Section, ctx: &mut Ctx) -> Option<Filter> {
    let ours = match name {
        "音声再生" => registry::STANDARD_PLAY,
        "ドロップシャドウ" => "シャドー",
        "標準描画" => {
            // AviUtl ExEdit2 の標準描画は 3D の回転・中心を持つ。それらを使っていなければ標準描画、使っていれば拡張描画
            let zero = |k: &str| sec.get(k).is_none_or(|v| v.split(',').take_while(|t| t.trim().parse::<f64>().is_ok()).all(|t| t.trim().parse::<f64>() == Ok(0.0)));
            let simple = ["X軸回転", "Y軸回転", "縦横比", "中心X", "中心Y", "中心Z"].iter().all(|k| zero(k));
            if simple { registry::STANDARD_DRAW } else { registry::EXTENDED_DRAW }
        }
        n if registry::find(n).is_some() => n,
        _ => {
            *ctx.unsupported.entry(name.to_string()).or_default() += 1;
            return None;
        }
    };
    Some(convert_filter(ours, name, sec, ctx))
}

/// `.aup2` の項目名 → UbuntUtl(.exo)の項目名
fn rename(ours: &str, key: &str) -> Option<&'static str> {
    Some(match (ours, key) {
        (_, "ファイル") => "file",
        (registry::TEXT, "テキスト") => "text",
        (registry::TEXT, "フォント") => "font",
        (registry::TEXT, "文字色") => "color",
        (registry::TEXT, "影・縁色") => "color2",
        (registry::TEXT, "文字装飾") => "type",
        (registry::TEXT, "文字揃え") => "align",
        (registry::TEXT, "字間") => "spacing_x",
        (registry::TEXT, "行間") => "spacing_y",
        (registry::TEXT, "移動座標上に表示") => "移動座標上に表示する",
        (registry::TEXT, "オブジェクトの長さを自動調節") => "autoadjust",
        (registry::STANDARD_DRAW, "Z軸回転") => "回転",
        (registry::STANDARD_DRAW | registry::EXTENDED_DRAW, "合成モード") => "blend",
        ("縁取り", "縁色") => "color",
        ("縁取り" | "シャドー", "パターン画像") => "file",
        ("シャドー", "影色") => "color",
        ("色調補正", "コントラスト") => "ﾗｲﾄｺﾝﾄﾗｽﾄ",
        (registry::PARTIAL_FILTER, "マスクの種類") => "type",
        (registry::SCENE_CHANGE, "種類") => "type",
        (registry::SHAPE, "図形の種類") => "type",
        (registry::SHAPE, "色") => "color",
        (registry::SCENE | registry::SCENE_AUDIO, "シーン") => "scene",
        _ => return None,
    })
}

/// 名前で書かれた選択肢の、番号
fn choice_index(ours: &str, key: &str, value: &str) -> Option<i64> {
    let list: &[&str] = match key {
        "blend" => &BLEND_MODES,
        _ => registry::choices(ours, key)?,
    };
    list.iter().position(|c| *c == value.trim()).map(|i| i as i64)
}

/// `.aup2` のフィルタ `aup_name` の項目を、UbuntUtl のフィルタ `ours` に移す
fn convert_filter(ours: &str, aup_name: &str, sec: &Section, ctx: &mut Ctx) -> Filter {
    let def = registry::find(ours);
    let mut f = Filter::new(ours).unwrap_or(Filter { name: ours.to_string(), params: Vec::new() });
    for (key, raw) in &sec.entries {
        if key == "effect.name" || key == "effect.disable" || IGNORED_KEYS.contains(&key.as_str()) {
            continue;
        }
        let k = rename(ours, key).unwrap_or(key.as_str());
        let Some(p) = def.and_then(|d| d.param(k)) else {
            // UbuntUtl に無い項目。既定値と同じなら黙って飛ばす
            if !is_neutral(aup_name, key, raw) {
                *ctx.unknown_keys.entry(format!("{aup_name}: {key}")).or_default() += 1;
            }
            continue;
        };
        let value = match p.kind {
            ParamKind::Track { .. } if k == "再生位置" => {
                // 秒。動画は素材のフレーム番号(1 始まり、プロジェクトのフレームレート)に直す
                let secs = raw.split(',').next().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0).max(0.0);
                Value::Track(if ours == registry::VIDEO_FILE { Track::fixed((secs * ctx.fps).round() + 1.0) } else { Track::fixed(secs) })
            }
            ParamKind::Track { .. } => match parse_track(raw) {
                Some((t, unknown)) => {
                    if let Some(m) = unknown {
                        ctx.note(format!("移動方法「{m}」は未対応のため、直線移動として読み込みました"));
                    }
                    Value::Track(t)
                }
                None => p.kind.parse(raw),
            },
            ParamKind::Int { min, max } => match raw.trim().parse::<f64>() {
                Ok(v) => Value::Int((v.round() as i64).clamp(min, max)),
                Err(_) => match choice_index(ours, k, raw) {
                    Some(i) => Value::Int(i),
                    None => {
                        ctx.note(format!("{aup_name} の「{key}」の「{raw}」は未対応のため、既定のものにしました"));
                        p.default_value()
                    }
                },
            },
            ParamKind::Text => Value::Text(unescape_text(raw)),
            ParamKind::Path => Value::Path(if raw.trim().is_empty() { String::new() } else { ctx.opts.path_map.to_linux(raw) }),
            ParamKind::Color => Value::Color(utl_core::Color::parse_hex(raw).unwrap_or_else(|| match p.default_value() {
                Value::Color(c) => c,
                _ => utl_core::Color::WHITE,
            })),
            _ => p.kind.parse(raw),
        };
        f.set(k, value);
    }
    // 部分フィルタのマスクのぼかしは未対応
    if ours == registry::PARTIAL_FILTER && sec.get("ぼかし").is_some_and(|v| v.trim().parse::<f64>().unwrap_or(0.0) != 0.0) {
        ctx.note("部分フィルタの「ぼかし」は未対応です(マスクの縁はぼかさずに読み込みました)".into());
    }
    f.normalize();
    f
}

/// UbuntUtl に無い項目でも、この値なら見た目が変わらない(警告しない)
fn is_neutral(filter: &str, key: &str, raw: &str) -> bool {
    let v = raw.trim();
    match (filter, key) {
        (registry::SCENE_CHANGE, _) => true,
        (registry::PARTIAL_FILTER, "ぼかし" | "シーンの長さを合わせる") => true,
        (registry::IMAGE_FILE, "表示番号" | "再生速度" | "ループ再生") => true,
        (registry::IMAGE_FILE, "連番ファイル") => v == "0",
        (registry::VIDEO_FILE | registry::AUDIO_FILE, "再生範囲") => true,
        ("フレームバッファ", _) => true,
        _ => matches!(v, "" | "0" | "0.0" | "0.00" | "0.000"),
    }
}

/// トラックの値: `値` / `開始,終了,移動方法,設定` / `値,中間点の値…,終了,移動方法,設定`。
/// 読めた値と、名前が分からなかった移動方法を返す
fn parse_track(raw: &str) -> Option<(Track, Option<String>)> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    let nums: Vec<f64> = parts.iter().map_while(|p| p.parse::<f64>().ok()).collect();
    let first = *nums.first()?;
    let rest = &parts[nums.len()..];
    if nums.len() == 1 {
        return Some((Track::fixed(first), None));
    }
    let name = rest.first().copied().unwrap_or("直線移動");
    let setting = rest.get(1).and_then(|s| s.parse::<i64>().ok());
    let (motion, unknown) = match name {
        "移動無し" | "移動なし" => (Motion::Fixed, None),
        "直線移動" => (Motion::Linear, None),
        "曲線移動" => (Motion::Curve, None),
        "瞬間移動" => (Motion::Instant, None),
        "中間点無視" => (Motion::IgnoreMid, None),
        "移動量指定" => (Motion::Amount, None),
        "ランダム移動" => (Motion::Random, None),
        "加減速移動" => (Motion::EaseInOut, None),
        "反復移動" => (Motion::Repeat, None),
        other => (Motion::Linear, Some(other.to_string())),
    };
    let mut t = Track::new(first, *nums.last().unwrap(), motion);
    t.mids = nums[1..nums.len() - 1].to_vec();
    if matches!(t.motion, Motion::Random | Motion::Repeat) {
        t.setting = setting.filter(|s| *s > 0);
    }
    Some((t, unknown))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[project]\r\nversion=2005100\r\ndisplay.scene=0\r\n[scene.0]\r\nscene=0\r\nname=Root\r\nvideo.width=1920\r\nvideo.height=1080\r\nvideo.rate=60\r\nvideo.scale=1\r\naudio.rate=44100\r\n\
[0]\r\nlayer=0\r\nframe=0,599\r\n[0.0]\r\neffect.name=音声ファイル\r\n再生位置=1.500,11.500,再生範囲,0\r\n再生速度=100.00\r\nファイル=D:\\BGM\\曲.mp3\r\nトラック=0\r\nループ再生=0\r\n[0.1]\r\neffect.name=音声再生\r\n音量=26.50\r\n左右=0.00\r\n[0.2]\r\neffect.name=音量フェード\r\nイン=0.00\r\nアウト=0.50\r\n\
[1]\r\nlayer=1\r\nframe=0,119\r\n[1.0]\r\neffect.name=動画ファイル\r\n再生位置=2.000,4.000,再生範囲,0\r\n再生速度=100.00\r\nファイル=D:\\動画\\a.mp4\r\nトラック=0\r\nループ再生=0\r\n音声付き=1\r\nYUV=\r\n[1.1]\r\neffect.name=標準描画\r\nX=-62.02\r\nY=0.00\r\nZ=0.00\r\nGroup=1\r\n中心X=0.00\r\n中心Y=0.00\r\n中心Z=0.00\r\nX軸回転=0.00\r\nY軸回転=0.00\r\nZ軸回転=180.00\r\nGroup2=1\r\n拡大率=152.000\r\n縦横比=0.000\r\n透明度=0.00\r\n合成モード=加算\r\n\
[2]\r\nlayer=2\r\nframe=0,119\r\n[2.0]\r\neffect.name=動画ファイル\r\n再生位置=2.000,4.000,再生範囲,0\r\n再生速度=100.00\r\nファイル=D:\\動画\\a.mp4\r\n[2.1]\r\neffect.name=音声再生\r\n音量=100.00\r\n左右=0.00\r\n[2.2]\r\neffect.name=サウンドエフェクター\r\nプリセット=ナレーション\r\n\
[3]\r\nlayer=3\r\nframe=10,69\r\n[3.0]\r\neffect.name=テキスト\r\nサイズ=111.50\r\n字間=0.00\r\n行間=0.00\r\n表示速度=0.00\r\nフォント=けいふぉんと\r\n文字色=ffffff\r\n影・縁色=000000\r\n文字装飾=標準文字\r\n文字揃え=中央揃え[下]\r\nB=0\r\nI=0\r\nテキスト=<s110><#FF1111>区間快速<s><#>で\\n鳥栖まで\r\n文字毎に個別オブジェクト=0\r\n自動スクロール=0\r\n移動座標上に表示=0\r\nオブジェクトの長さを自動調節=0\r\n[3.1]\r\neffect.name=標準描画\r\nX=0.00\r\nY=400.00\r\nZ=0.00\r\nX軸回転=0.00\r\nY軸回転=0.00\r\nZ軸回転=0.00\r\n拡大率=100.000\r\n縦横比=0.000\r\n透明度=0.00\r\n合成モード=通常\r\n[3.2]\r\neffect.name=ドロップシャドウ\r\nX=10\r\nY=10\r\n濃さ=100.0\r\n拡散=0\r\n影色=000000\r\n影を別オブジェクトで描画=0\r\n[3.3]\r\neffect.name=縁取り\r\nサイズ=18\r\nぼかし=10\r\n縁色=ffffff\r\nパターン画像=\r\n[3.4]\r\neffect.name=縁取り\r\nサイズ=4\r\nぼかし=0\r\n縁色=000000\r\nパターン画像=\r\neffect.disable=1\r\n\
[4]\r\nlayer=4\r\nframe=20,33\r\n[4.0]\r\neffect.name=部分フィルタ\r\nX=-78,-60,直線移動,0\r\nY=-435,368,直線移動,0\r\nGroup=1\r\n回転=0.00\r\nサイズ=371\r\n縦横比=2.90\r\nぼかし=0\r\nマスクの種類=四角形\r\nシーンの長さを合わせる=0\r\nマスクの反転=0\r\n[4.1]\r\neffect.name=ぼかし\r\n範囲=39\r\n縦横比=0.00\r\n光の強さ=0.0\r\nサイズ固定=0\r\n\
[5]\r\nlayer=5\r\nframe=100,119\r\n[5.0]\r\neffect.name=シーンチェンジ\r\n種類=クロスフェード\r\n角度=0\r\n分割数=5\r\nぼかし=2\r\n縦方向=0\r\n反転=0\r\n縦横比固定=1\r\n\
[6]\r\nlayer=6\r\nframe=0,119\r\n[6.0]\r\neffect.name=フレームバッファ\r\nアルファチャンネルを維持=1\r\nフレームバッファをクリア=1\r\n[6.1]\r\neffect.name=基本出力\r\nX=0\r\nY=0\r\nGroup=1\r\n拡大率=100.000\r\n透明度=0.00\r\n合成モード=通常\r\n[6.2]\r\neffect.name=色調補正\r\n明るさ=104.20\r\nコントラスト=105.10\r\n色相=0.00\r\n輝度=104.40\r\n彩度=52.20\r\n飽和する=1\r\n";

    fn src(p: &Project, layer: u32) -> &TimelineObject {
        p.objects().iter().find(|o| o.layer == layer).unwrap()
    }

    fn num(f: &Filter, key: &str) -> f64 {
        f.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN)
    }

    #[test]
    fn reads_aup2() {
        let loaded = from_text(SAMPLE, &ExoOptions::default()).unwrap();
        let p = &loaded.project;
        assert_eq!((p.settings.width, p.settings.height, p.settings.rate.rate, p.settings.audio_rate), (1920, 1080, 60, 44100));
        assert_eq!(p.objects().len(), 7);

        // 音声ファイル: 再生位置は秒のまま、音量・フェード
        let a = src(p, 0);
        assert_eq!((a.kind(), a.start, a.end, a.audio), (ObjectKind::Audio, 0, 599, true));
        assert_eq!(num(&a.filters[0], "再生位置"), 1.5);
        // パスの変換規則が無ければ Windows のパスのまま(素材の再リンクで付け替える)。規則があれば変換する
        assert_eq!(a.filters[0].get("file"), Some(&Value::Path("D:\\BGM\\曲.mp3".into())));
        let map = crate::PathMap { rules: vec![crate::PathRule { windows: "D:\\".into(), linux: "/media/d".into() }], wine_fallback: true };
        let mapped = from_text(SAMPLE, &ExoOptions { path_map: map }).unwrap();
        assert_eq!(src(&mapped.project, 0).filters[0].get("file"), Some(&Value::Path("/media/d/BGM/曲.mp3".into())));
        assert_eq!(a.filters.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["音声ファイル", "音量フェード", "標準再生"]);
        assert_eq!(num(a.filters.last().unwrap(), "音量"), 26.5);

        // 動画: 再生位置 2 秒 → 60fps の 121 フレーム目、Z軸回転だけなので標準描画、合成モードは番号に
        let v = src(p, 1);
        assert_eq!(v.kind(), ObjectKind::Video);
        assert_eq!(num(&v.filters[0], "再生位置"), 121.0);
        let draw = v.filters.last().unwrap();
        assert_eq!(draw.name, "標準描画");
        assert_eq!((num(draw, "X"), num(draw, "回転"), num(draw, "拡大率")), (-62.02, 180.0, 152.0));
        assert_eq!(draw.get("blend"), Some(&Value::Int(1)));

        // 動画ファイル + 音声再生 は動画の音声 → 音声オブジェクト(サウンドエフェクターは未対応)
        let va = src(p, 2);
        assert_eq!((va.kind(), va.audio), (ObjectKind::Audio, true));
        assert_eq!(num(&va.filters[0], "再生位置"), 2.0);
        assert!(loaded.warnings.iter().any(|w| w.contains("サウンドエフェクター")), "{:?}", loaded.warnings);

        // テキスト: 選択肢は名前から番号、改行、無効の縁取りは読まない
        let t = src(p, 3);
        let s = t.source().unwrap();
        assert_eq!(s.get("text"), Some(&Value::Text("<s110><#FF1111>区間快速<s><#>で\n鳥栖まで".into())));
        assert_eq!(s.get("align"), Some(&Value::Int(7)));
        assert_eq!(s.get("type"), Some(&Value::Int(0)));
        assert_eq!(s.get("font"), Some(&Value::Str("けいふぉんと".into())));
        assert_eq!(num(s, "サイズ"), 111.5);
        let names: Vec<&str> = t.filters.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["テキスト", "シャドー", "縁取り", "標準描画"]);
        assert_eq!(t.filters[2].get("color"), Some(&Value::Color(utl_core::Color::WHITE)));
        assert_eq!(num(&t.filters[1], "濃さ"), 100.0);
        assert!(loaded.warnings.iter().any(|w| w.contains("無効")));

        // 部分フィルタ: 直線移動のトラック、マスクの種類
        let pf = src(p, 4);
        assert_eq!(pf.kind(), ObjectKind::PartialFilter);
        match pf.filters[0].get("Y") {
            Some(Value::Track(tr)) => assert_eq!((tr.start, tr.end, tr.motion.clone()), (-435.0, 368.0, Motion::Linear)),
            other => panic!("{other:?}"),
        }
        assert_eq!(pf.filters[0].get("type"), Some(&Value::Int(1)));
        assert_eq!(pf.filters[1].name, "ぼかし");

        // シーンチェンジ・フレームバッファ(→ フィルタオブジェクト)
        let sc = src(p, 5);
        assert_eq!((sc.kind(), sc.filters[0].get("type")), (ObjectKind::SceneChange, Some(&Value::Int(0))));
        let fb = src(p, 6);
        assert_eq!(fb.kind(), ObjectKind::FilterObject);
        assert_eq!(fb.filters[0].name, "色調補正");
        assert_eq!(num(&fb.filters[0], "ﾗｲﾄｺﾝﾄﾗｽﾄ"), 105.1);
        assert!(fb.filters[0].get("飽和する") == Some(&Value::Bool(true)));
        // 既定値と同じ未対応の項目では警告しない
        assert!(!loaded.warnings.iter().any(|w| w.contains("未対応の項目")), "{:?}", loaded.warnings);
    }

    #[test]
    fn tracks_and_scenes() {
        let (t, unknown) = parse_track("1,5,9,曲線移動,0").unwrap();
        assert_eq!((t.start, t.mids.clone(), t.end, t.motion.clone(), unknown), (1.0, vec![5.0], 9.0, Motion::Curve, None));
        let (t, _) = parse_track("0,10,ランダム移動,15").unwrap();
        assert_eq!((t.motion.clone(), t.setting), (Motion::Random, Some(15)));
        let (_, unknown) = parse_track("0,10,イージング(スクリプト),3").unwrap();
        assert!(unknown.is_some());
        assert_eq!(parse_track("12.5").unwrap().0, Track::fixed(12.5));

        // シーン 1 のオブジェクトはシーン 1 に、中間点つき
        let text = "[project]\r\ndisplay.scene=1\r\n[scene.0]\r\nname=Root\r\nvideo.width=1280\r\nvideo.height=720\r\nvideo.rate=30\r\nvideo.scale=1\r\n\
[0]\r\nlayer=0\r\nframe=0,9\r\n[0.0]\r\neffect.name=図形\r\n[0.1]\r\neffect.name=標準描画\r\n\
[scene.1]\r\nname=サブ\r\nvideo.width=640\r\nvideo.height=360\r\nvideo.rate=30\r\nvideo.scale=1\r\n\
[0]\r\nlayer=2\r\nframe=0,10,29\r\n[0.0]\r\neffect.name=図形\r\n[0.1]\r\neffect.name=標準描画\r\nX=0,50,100,直線移動,0\r\n";
        let loaded = from_text(text, &ExoOptions::default()).unwrap();
        let mut p = loaded.project;
        assert_eq!(p.current_scene(), 1);
        assert_eq!(p.scene_info(1).map(|i| (i.name.clone(), i.width)), Some(("サブ".into(), 640)));
        let o = &p.objects()[0];
        assert_eq!((o.layer, o.midpoints.clone()), (2, vec![10]));
        assert!(matches!(o.filters.last().unwrap().get("X"), Some(Value::Track(t)) if t.mids == [50.0] && t.end == 100.0));
        p.switch_scene(0);
        assert_eq!(p.objects().len(), 1);
        assert!(from_text("[exedit]\r\n", &ExoOptions::default()).is_err());
    }
}
