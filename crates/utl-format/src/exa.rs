//! AviUtl のエイリアス(.exa)の読み書き。
//!
//! .exa は 1 つのオブジェクトを `.exo` と同じ書式で持つ(Shift_JIS)。セクション名は映像なら `[vo]` `[vo.N]`、
//! 音声なら `[ao]` `[ao.N]`。ここでは `.exo` の読み書きを使い、セクション名だけを読み替える。

use crate::exo::{self, ExoOptions};
use crate::FormatError;
use std::path::Path;
use utl_core::{Project, ProjectSettings, TimelineObject};

pub const EXTENSION: &str = "exa";

/// オブジェクト 1 つを .exa のバイト列にする。中間点は .exa に入らないので、最初の区間の値にして警告する
pub fn to_bytes(obj: &TimelineObject, settings: &ProjectSettings, opts: &ExoOptions) -> (Vec<u8>, Vec<String>) {
    let mut o = obj.clone();
    let mut warnings = Vec::new();
    if !o.midpoints.is_empty() {
        warnings.push("エイリアスには中間点を保存できないため、中間点を外しました(最初の区間の値になります)".into());
        let first_end = o.midpoints[0] - 1;
        if let Some((left, _)) = o.split_at(first_end + 1) {
            o.filters = left.filters;
        }
        o.midpoints.clear();
        o.normalize_tracks();
    }
    let mut p = Project::new(settings.clone());
    o.layer = 0;
    let len = o.len();
    o.move_to(0);
    o.set_range(0, len - 1);
    p.add(o.clone());
    let (bytes, mut w) = exo::to_bytes(&p, opts);
    warnings.append(&mut w);
    let text = encoding_rs::SHIFT_JIS.decode(&bytes).0.into_owned();
    let tag = if o.audio { "ao" } else { "vo" };
    // [exedit] を除き、[0] / [0.N] を [vo] / [vo.N] に読み替える
    let mut out = String::new();
    let mut skip = false;
    for line in text.split("\r\n") {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            skip = name == "exedit";
            if skip {
                continue;
            }
            let renamed = match name.split_once('.') {
                Some(("0", rest)) => format!("[{tag}.{rest}]"),
                None if name == "0" => format!("[{tag}]"),
                _ => line.to_string(),
            };
            out.push_str(&renamed);
            out.push_str("\r\n");
            continue;
        }
        if !skip && !line.is_empty() {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    (encoding_rs::SHIFT_JIS.encode(&out).0.into_owned(), warnings)
}

/// .exa のバイト列からオブジェクトを読む(先頭フレーム 0・レイヤー 0)
pub fn from_bytes(bytes: &[u8], opts: &ExoOptions) -> Result<(TimelineObject, Vec<String>), FormatError> {
    let text = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) => String::from_utf8_lossy(rest).into_owned(),
        None => encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned(),
    };
    // [vo] / [ao] を [0] に読み替え、.exo として読む([exedit] は仮のものを付ける)
    let mut exo_text = String::from("[exedit]\nwidth=1920\nheight=1080\nrate=30\nscale=1\nlength=1\naudio_rate=48000\naudio_ch=2\n");
    let mut audio = false;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let (head, rest) = name.split_once('.').map_or((name, None), |(h, r)| (h, Some(r)));
            if matches!(head, "vo" | "ao") {
                audio |= head == "ao";
                match rest {
                    Some(r) => exo_text.push_str(&format!("[0.{r}]\n")),
                    None => exo_text.push_str("[0]\n"),
                }
                continue;
            }
        }
        exo_text.push_str(line);
        exo_text.push('\n');
    }
    let mut utf8 = b"\xEF\xBB\xBF".to_vec();
    utf8.extend_from_slice(exo_text.as_bytes());
    let loaded = exo::from_bytes(&utf8, opts)?;
    let mut obj = loaded
        .project
        .objects()
        .first()
        .cloned()
        .ok_or_else(|| FormatError::Invalid("エイリアスにオブジェクトがありません".into()))?;
    obj.audio |= audio || obj.kind().is_audio();
    obj.layer = 0;
    Ok((obj, loaded.warnings))
}

pub fn export(obj: &TimelineObject, settings: &ProjectSettings, path: &Path, opts: &ExoOptions) -> Result<Vec<String>, FormatError> {
    let (bytes, warnings) = to_bytes(obj, settings, opts);
    std::fs::write(path, bytes)?;
    Ok(warnings)
}

pub fn import(path: &Path, opts: &ExoOptions) -> Result<(TimelineObject, Vec<String>), FormatError> {
    from_bytes(&std::fs::read(path)?, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{Filter, ObjectKind, Track, Value};

    #[test]
    fn roundtrip_and_aviutl_style() {
        let mut o = TimelineObject::new(ObjectKind::Text, 4, 120, 209);
        o.source_mut().unwrap().set("text", Value::Text("字幕\nです".into()));
        o.source_mut().unwrap().set("type", Value::Int(3));
        o.add_effect(Filter::new("縁取り").unwrap());
        o.filters.last_mut().unwrap().set("Y", Value::Track(Track::fixed(400.0)));
        let (bytes, warnings) = to_bytes(&o, &ProjectSettings::default(), &ExoOptions::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        let text = encoding_rs::SHIFT_JIS.decode(&bytes).0.into_owned();
        assert!(text.starts_with("[vo]\r\nstart=1\r\nend=90\r\nlayer=1\r\n"), "{text}");
        assert!(text.contains("[vo.0]\r\n_name=テキスト\r\n") && text.contains("[vo.1]\r\n_name=縁取り\r\n"));
        assert!(!text.contains("exedit"));

        let (back, w) = from_bytes(&bytes, &ExoOptions::default()).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((back.layer, back.start, back.end), (0, 0, 89));
        assert_eq!(back.filters, o.filters);

        // 音声は [ao]
        let mut a = TimelineObject::new(ObjectKind::Audio, 0, 0, 29);
        a.source_mut().unwrap().set("file", Value::Path("/tmp/a.wav".into()));
        let (bytes, _) = to_bytes(&a, &ProjectSettings::default(), &ExoOptions::default());
        assert!(encoding_rs::SHIFT_JIS.decode(&bytes).0.starts_with("[ao]\r\n"));
        let (back, _) = from_bytes(&bytes, &ExoOptions::default()).unwrap();
        assert!(back.audio && back.kind() == ObjectKind::Audio);

        // 中間点は外して警告
        let mut m = TimelineObject::new(ObjectKind::Shape, 0, 0, 29);
        m.add_midpoint(10);
        let (bytes, warnings) = to_bytes(&m, &ProjectSettings::default(), &ExoOptions::default());
        assert_eq!(warnings.len(), 1);
        assert_eq!(encoding_rs::SHIFT_JIS.decode(&bytes).0.matches("[vo]").count(), 1);
    }
}
