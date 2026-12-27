//! Project ⇔ 拡張編集形式の INI ドキュメント の変換(.utl / .exo 共通部分)。

use crate::ini::{Document, Section};
use crate::path_map::PathMap;
use crate::FormatError;
use utl_core::registry::{format_value, ParamKind};
use utl_core::{Filter, FrameRate, Motion, ObjectKind, Project, ProjectSettings, SceneInfo, SceneView, TimelineObject, Value};

/// .exo の text は UTF-16LE を 16 進で 4096 文字(=2048 バイト)に固定長で格納する
const EXO_TEXT_HEX_LEN: usize = 4096;

pub(crate) enum Flavor<'a> {
    /// UbuntUtl ネイティブ形式(UTF-8, Linux パス, テキストはエスケープ)
    Native,
    /// AviUtl .exo(Shift_JIS, Windows パス, テキストは UTF-16LE hex)
    Exo(&'a PathMap),
}

// ---------------------------------------------------------------- テキスト

fn escape_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            c => o.push(c),
        }
    }
    o
}

pub(crate) fn unescape_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => o.push('\n'),
                Some(other) => o.push(other),
                None => o.push('\\'),
            }
        } else {
            o.push(c);
        }
    }
    o
}

pub(crate) fn encode_exo_text(s: &str, warnings: &mut Vec<String>) -> String {
    let crlf = s.replace("\r\n", "\n").replace('\n', "\r\n");
    let mut units: Vec<u16> = crlf.encode_utf16().collect();
    // 末尾に NUL 終端が入る分を残す
    let max_units = EXO_TEXT_HEX_LEN / 4 - 1;
    if units.len() > max_units {
        warnings.push(format!("テキストが長すぎるため {max_units} 文字(UTF-16)で切り詰めました"));
        units.truncate(max_units);
    }
    let mut hex = String::with_capacity(EXO_TEXT_HEX_LEN);
    for u in units {
        let [lo, hi] = u.to_le_bytes();
        hex.push_str(&format!("{lo:02x}{hi:02x}"));
    }
    while hex.len() < EXO_TEXT_HEX_LEN {
        hex.push('0');
    }
    hex
}

pub(crate) fn decode_exo_text(hex: &str) -> Option<String> {
    let bytes = hex.trim().as_bytes();
    let mut units = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        let s = std::str::from_utf8(chunk).ok()?;
        let lo = u8::from_str_radix(&s[0..2], 16).ok()?;
        let hi = u8::from_str_radix(&s[2..4], 16).ok()?;
        let u = u16::from_le_bytes([lo, hi]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Some(String::from_utf16_lossy(&units).replace("\r\n", "\n"))
}

// ---------------------------------------------------------------- 書き出し

pub(crate) fn project_to_doc(project: &Project, flavor: &Flavor, warnings: &mut Vec<String>) -> Document {
    let mut doc = Document::default();
    if let Flavor::Native = flavor {
        let mut h = Section::new("utl");
        h.push("version", crate::native::VERSION.to_string());
        if project.current_scene() != 0 {
            h.push("scene", project.current_scene().to_string());
        }
        doc.sections.push(h);
    }

    // .utl は Root を、.exo は編集中のシーンを本体として書く(.exo には 1 つのシーンしか入らない)
    let main = match flavor {
        Flavor::Native => project.view(0).expect("Root は必ずある"),
        Flavor::Exo(_) => project.current_view(),
    };
    let s = &project.settings;
    let mut ex = Section::new("exedit");
    ex.push("width", main.width.to_string());
    ex.push("height", main.height.to_string());
    ex.push("rate", s.rate.rate.to_string());
    ex.push("scale", s.rate.scale.to_string());
    ex.push("length", main.length().max(1).to_string());
    ex.push("audio_rate", s.audio_rate.to_string());
    ex.push("audio_ch", s.audio_ch.to_string());
    doc.sections.push(ex);
    write_scene(&mut doc, &main, "", flavor, warnings);

    match flavor {
        Flavor::Native => {
            // マーカー(フレームは 1 始まり)
            if !project.markers.is_empty() {
                let mut sec = Section::new("markers");
                for (f, name) in &project.markers {
                    sec.push((f + 1).to_string(), escape_text(name));
                }
                doc.sections.push(sec);
            }
            // Root 以外のシーン: [scene.N] に設定、[scene.N.番号] などに中身
            for index in project.scene_ids().into_iter().filter(|&i| i != 0) {
                let (Some(info), Some(view)) = (project.scene_info(index), project.view(index)) else { continue };
                let mut sec = Section::new(format!("scene.{index}"));
                sec.push("name", escape_text(&info.name));
                sec.push("width", info.width.to_string());
                sec.push("height", info.height.to_string());
                sec.push("alpha", u8::from(info.alpha).to_string());
                doc.sections.push(sec);
                write_scene(&mut doc, &view, &format!("scene.{index}."), flavor, warnings);
            }
        }
        Flavor::Exo(_) => {
            let uses_scene = main.objects.iter().any(|o| matches!(o.kind(), ObjectKind::Scene | ObjectKind::SceneAudio));
            if uses_scene {
                warnings.push(
                    "シーンオブジェクトがあります。.exo には参照先のシーンの中身は入らないため、AviUtl 側で同じ番号のシーンを用意してください".into(),
                );
            }
        }
    }
    doc
}

/// シーン 1 つ分のレイヤー状態とオブジェクトを、セクション名に `prefix` を付けて書く
fn write_scene(doc: &mut Document, scene: &SceneView, prefix: &str, flavor: &Flavor, warnings: &mut Vec<String>) {
    // AviUtl に読ませる際に自然な順序(開始フレーム → レイヤー)で並べる
    let mut objs: Vec<&TimelineObject> = scene.objects.iter().collect();
    objs.sort_by_key(|o| (o.start, o.layer));

    // レイヤーの状態(.exo には保存する場所が無い)
    match flavor {
        Flavor::Native => {
            for (l, st) in scene.layers {
                let mut sec = Section::new(format!("{prefix}layer.{}", l + 1));
                if st.hidden {
                    sec.push("hidden", "1");
                }
                if st.locked {
                    sec.push("locked", "1");
                }
                if !st.name.is_empty() {
                    sec.push("name", escape_text(&st.name));
                }
                doc.sections.push(sec);
            }
        }
        Flavor::Exo(_) => {
            if scene.layers.values().any(|l| l.hidden) {
                warnings.push("非表示のレイヤーがあります。.exo にはレイヤーの表示状態を保存できないため、AviUtl では表示されます".into());
            }
        }
    }

    // 中間点のあるオブジェクトは、区間ごとの [N] に分けて chain=1 で繋ぐ(AviUtl と同じ表現)
    let mut i = 0usize;
    for o in objs {
        let bounds = o.boundaries();
        for seg in 0..bounds.len() - 1 {
            let mut sec = Section::new(format!("{prefix}{i}"));
            sec.push("start", (bounds[seg] + 1).to_string());
            sec.push("end", bounds[seg + 1].to_string());
            sec.push("layer", (o.layer + 1).to_string());
            if let Some(g) = o.group {
                sec.push("group", g.to_string());
            }
            sec.push("overlay", u8::from(o.overlay).to_string());
            if o.audio {
                sec.push("audio", "1");
            } else {
                sec.push("camera", u8::from(o.camera).to_string());
            }
            if o.clipping {
                sec.push("clipping", "1");
            }
            if seg > 0 {
                sec.push("chain", "1");
            }
            for (k, v) in &o.extra {
                sec.push(k.clone(), v.clone());
            }
            doc.sections.push(sec);

            for (j, f) in o.filters.iter().enumerate() {
                let mut fs = Section::new(format!("{prefix}{i}.{j}"));
                fs.push("_name", f.name.clone());
                let def = f.def();
                for (key, value) in &f.params {
                    let kind = def.and_then(|d| d.param(key)).map(|p| p.kind);
                    let s = match (value, flavor) {
                        (Value::Text(t), Flavor::Native) => escape_text(t),
                        (Value::Text(t), Flavor::Exo(_)) => encode_exo_text(t, warnings),
                        (Value::Path(p), Flavor::Exo(map)) => map.to_windows(p),
                        (Value::Track(t), _) => {
                            let decimals = match kind {
                                // AviUtl 1 の再生位置: 動画は素材のフレーム番号(整数)、音声は秒(小数 2 桁)
                                Some(ParamKind::Track { .. }) if key == "再生位置" && matches!(flavor, Flavor::Exo(_)) => {
                                    if f.name == utl_core::registry::VIDEO_FILE { 0 } else { 2 }
                                }
                                Some(ParamKind::Track { decimals, .. }) => decimals,
                                _ => 1,
                            };
                            t.format_segment(seg, decimals)
                        }
                        (v, _) => format_value(kind.as_ref(), v),
                    };
                    if let Flavor::Exo(_) = flavor
                        && encoding_rs::SHIFT_JIS.encode(&s).2
                    {
                        warnings.push(format!("オブジェクト{i}「{}」の {key} に Shift_JIS で表せない文字があります", f.name));
                    }
                    fs.push(key.clone(), s);
                }
                doc.sections.push(fs);
            }
            i += 1;
        }
    }
}

// ---------------------------------------------------------------- 読み込み

fn parse_u<T: std::str::FromStr>(sec: &Section, key: &str) -> Result<T, FormatError> {
    let raw = sec
        .get(key)
        .ok_or_else(|| FormatError::Invalid(format!("[{}] に {key} がありません", sec.name)))?;
    raw.trim()
        .parse()
        .map_err(|_| FormatError::Invalid(format!("[{}] の {key}={raw} が不正です", sec.name)))
}

pub(crate) fn doc_to_project(doc: &Document, flavor: &Flavor, warnings: &mut Vec<String>) -> Result<Project, FormatError> {
    let ex = doc
        .section("exedit")
        .ok_or_else(|| FormatError::Invalid("[exedit] セクションがありません".into()))?;
    let settings = ProjectSettings {
        width: parse_u(ex, "width")?,
        height: parse_u(ex, "height")?,
        rate: FrameRate::new(parse_u(ex, "rate")?, parse_u::<u32>(ex, "scale")?.max(1)),
        audio_rate: parse_u(ex, "audio_rate").unwrap_or(48000),
        audio_ch: parse_u(ex, "audio_ch").unwrap_or(2),
    };
    let mut project = Project::new(settings);
    read_scene(&mut project, doc.sections.iter().map(|sec| (sec.name.as_str(), sec)), flavor, warnings)?;

    if let Flavor::Native = flavor {
        if let Some(sec) = doc.section("markers") {
            for (k, v) in &sec.entries {
                if let Ok(f) = k.trim().parse::<u64>()
                    && f >= 1
                {
                    project.markers.insert(f - 1, unescape_text(v));
                }
            }
        }
        // Root 以外のシーン
        for sec in &doc.sections {
            let Some(index) = sec.name.strip_prefix("scene.").and_then(|n| n.parse::<u32>().ok()) else { continue };
            if !(1..utl_core::MAX_SCENES).contains(&index) {
                warnings.push(format!("[{}] のシーン番号が範囲外のため読み込みませんでした", sec.name));
                continue;
            }
            let info = SceneInfo {
                name: sec.get("name").map(unescape_text).unwrap_or_default(),
                width: parse_u(sec, "width").unwrap_or(project.settings.width).max(1),
                height: parse_u(sec, "height").unwrap_or(project.settings.height).max(1),
                alpha: sec.get("alpha").is_some_and(|v| v.trim() == "1"),
            };
            project.set_scene_info(index, info);
            let prefix = format!("scene.{index}.");
            project.switch_scene(index);
            let sections = doc.sections.iter().filter_map(|s| s.name.strip_prefix(prefix.as_str()).map(|n| (n, s)));
            read_scene(&mut project, sections, flavor, warnings)?;
            project.switch_scene(0);
        }
        // 保存時に編集していたシーンを開く
        if let Some(index) = doc.section("utl").and_then(|h| h.get("scene")).and_then(|v| v.trim().parse().ok()) {
            project.switch_scene(index);
        }
    }
    Ok(project)
}

/// (接頭辞を除いたセクション名, セクション) の列から、編集中のシーンへレイヤー状態とオブジェクトを読み込む
fn read_scene<'a>(
    project: &mut Project,
    sections: impl Iterator<Item = (&'a str, &'a Section)> + Clone,
    flavor: &Flavor,
    warnings: &mut Vec<String>,
) -> Result<(), FormatError> {
    if let Flavor::Native = flavor {
        for (name, sec) in sections.clone() {
            let Some(n) = name.strip_prefix("layer.").and_then(|n| n.parse::<u32>().ok()).filter(|n| *n >= 1) else { continue };
            project.update_layer(n - 1, |st| {
                st.hidden = sec.get("hidden").is_some_and(|v| v.trim() == "1");
                st.locked = sec.get("locked").is_some_and(|v| v.trim() == "1");
                st.name = sec.get("name").map(unescape_text).unwrap_or_default();
            });
        }
    }

    // まず全オブジェクトを読み、chain=1 の区間を直前のオブジェクトに中間点として統合してから配置する
    let mut parsed: Vec<(String, TimelineObject, bool)> = Vec::new();
    for (name, sec) in sections {
        if name.is_empty() || !name.bytes().next().unwrap().is_ascii_digit() {
            continue;
        }
        match name.split_once('.') {
            None => {
                let chain = sec.get("chain").is_some_and(|v| v.trim() == "1");
                parsed.push((name.to_string(), parse_object(sec)?, chain));
            }
            Some((parent, _)) => {
                let Some((cur_name, obj, _)) = parsed.last_mut() else {
                    warnings.push(format!("[{name}] の親オブジェクトがありません"));
                    continue;
                };
                if cur_name != parent {
                    warnings.push(format!("[{name}] の親オブジェクトが一致しません"));
                    continue;
                }
                obj.filters.push(parse_filter(sec, flavor));
            }
        }
    }

    let mut merged: Vec<(String, TimelineObject)> = Vec::new();
    for (name, obj, chain) in parsed {
        if chain
            && let Some((_, prev)) = merged.last_mut()
            && prev.layer == obj.layer
            && prev.end + 1 == obj.start
            && prev.filters.len() == obj.filters.len()
        {
            append_segment(prev, obj);
            continue;
        }
        if chain {
            warnings.push(format!("オブジェクト[{name}]の中間点を前の区間と繋げられないため、別オブジェクトとして読み込みました"));
        }
        merged.push((name, obj));
    }

    for (name, mut obj) in merged {
        obj.normalize_tracks();
        if project.can_place(obj.layer, obj.start, obj.end, None) {
            project.add(obj);
        } else {
            warnings.push(format!("オブジェクト[{name}]が他と重なっているため読み込みませんでした"));
        }
    }
    Ok(())
}

/// 中間点で区切られた次の区間 `seg` を `prev` に統合する
fn append_segment(prev: &mut TimelineObject, seg: TimelineObject) {
    prev.midpoints.push(seg.start);
    prev.end = seg.end;
    for (pf, sf) in prev.filters.iter_mut().zip(seg.filters) {
        for (key, value) in pf.params.iter_mut() {
            if let (Value::Track(pt), Some(Value::Track(st))) = (value, sf.get(key)) {
                // 前の区間の終了値 = この中間点の値、この区間の終了値が新しい終了値
                let boundary = if pt.motion == Motion::Fixed { st.start } else { pt.end };
                pt.mids.push(boundary);
                pt.end = if st.motion == Motion::Fixed { st.start } else { st.end };
            }
        }
    }
}

fn parse_object(sec: &Section) -> Result<TimelineObject, FormatError> {
    let start: u64 = parse_u(sec, "start")?;
    let end: u64 = parse_u(sec, "end")?;
    let layer: u32 = parse_u(sec, "layer")?;
    if start == 0 || end < start || layer == 0 {
        return Err(FormatError::Invalid(format!("[{}] の start/end/layer が不正です", sec.name)));
    }
    let mut o = TimelineObject::new(utl_core::ObjectKind::Other, layer - 1, start - 1, end - 1);
    o.filters.clear();
    o.audio = false;
    for (k, v) in &sec.entries {
        let b = v.trim() == "1";
        match k.as_str() {
            "start" | "end" | "layer" | "chain" => {}
            "group" => o.group = v.trim().parse().ok(),
            "overlay" => o.overlay = b,
            "camera" => o.camera = b,
            "audio" => o.audio = b,
            "clipping" => o.clipping = b,
            _ => o.extra.push((k.clone(), v.clone())),
        }
    }
    Ok(o)
}

fn parse_filter(sec: &Section, flavor: &Flavor) -> Filter {
    let name = sec.get("_name").unwrap_or("").to_string();
    let def = utl_core::registry::find(&name);
    let mut f = Filter { name, params: Vec::new() };
    for (k, raw) in &sec.entries {
        if k == "_name" {
            continue;
        }
        let kind = def.and_then(|d| d.param(k)).map(|p| p.kind);
        let value = match kind {
            Some(ParamKind::Text) => {
                let decoded = match flavor {
                    Flavor::Native => Some(unescape_text(raw)),
                    Flavor::Exo(_) => decode_exo_text(raw),
                };
                decoded.map(Value::Text).unwrap_or_else(|| Value::Raw(raw.clone()))
            }
            Some(ParamKind::Path) => Value::Path(match flavor {
                Flavor::Native => raw.clone(),
                Flavor::Exo(map) => map.to_linux(raw),
            }),
            Some(kind) => kind.parse(raw),
            None => Value::Raw(raw.clone()),
        };
        f.params.push((k.clone(), value));
    }
    f.normalize();
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exo_text_roundtrip() {
        let mut w = Vec::new();
        let hex = encode_exo_text("あいう\nabc", &mut w);
        assert_eq!(hex.len(), EXO_TEXT_HEX_LEN);
        assert!(hex.starts_with("423044304630"));
        assert_eq!(decode_exo_text(&hex).unwrap(), "あいう\nabc");
        assert!(w.is_empty());
    }

    #[test]
    fn native_text_escape() {
        let s = "a\\b\nc";
        assert_eq!(unescape_text(&escape_text(s)), s);
    }
}
