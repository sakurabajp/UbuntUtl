//! タイムライン上のオブジェクト。`.exo` の `[N]` セクションに対応。

use crate::filter::Filter;
use crate::registry::{self, FilterRole};
use crate::time::Frame;
use crate::value::{Track, Value};

/// プロジェクト内で一意なオブジェクト ID(保存はされない。読込時に振り直す)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Video,
    Image,
    Text,
    Shape,
    Audio,
    /// 未対応のオブジェクト(読込データを保持するだけ)
    Other,
}

impl ObjectKind {
    pub const CREATABLE: [ObjectKind; 5] =
        [ObjectKind::Text, ObjectKind::Shape, ObjectKind::Image, ObjectKind::Video, ObjectKind::Audio];

    pub fn source_filter(self) -> Option<&'static str> {
        Some(match self {
            ObjectKind::Video => registry::VIDEO_FILE,
            ObjectKind::Image => registry::IMAGE_FILE,
            ObjectKind::Text => registry::TEXT,
            ObjectKind::Shape => registry::SHAPE,
            ObjectKind::Audio => registry::AUDIO_FILE,
            ObjectKind::Other => return None,
        })
    }

    pub fn from_filter_name(name: &str) -> Self {
        match name {
            registry::VIDEO_FILE => ObjectKind::Video,
            registry::IMAGE_FILE => ObjectKind::Image,
            registry::TEXT => ObjectKind::Text,
            registry::SHAPE => ObjectKind::Shape,
            registry::AUDIO_FILE => ObjectKind::Audio,
            _ => ObjectKind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        self.source_filter().unwrap_or("その他")
    }

    pub fn is_audio(self) -> bool {
        self == ObjectKind::Audio
    }

    pub fn uses_file(self) -> bool {
        matches!(self, ObjectKind::Video | ObjectKind::Image | ObjectKind::Audio)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineObject {
    pub id: ObjectId,
    /// レイヤー(0 始まり)
    pub layer: u32,
    /// 開始フレーム(0 始まり)
    pub start: Frame,
    /// 終了フレーム(このフレームを含む)
    pub end: Frame,
    /// グループ番号(`.exo` の `group`)
    pub group: Option<u32>,
    /// 音声オブジェクトか(`.exo` の `audio=1`)
    pub audio: bool,
    /// `.exo` の `overlay`
    pub overlay: bool,
    /// カメラ制御の対象(`.exo` の `camera`)
    pub camera: bool,
    /// 上のオブジェクトでクリッピング(`.exo` の `clipping`)
    pub clipping: bool,
    /// フィルタ列。先頭がオブジェクト本体、末尾が標準描画/標準再生。
    pub filters: Vec<Filter>,
    /// 未知のキー(ラウンドトリップ用)
    pub extra: Vec<(String, String)>,
}

impl TimelineObject {
    /// 種別に応じたデフォルトのフィルタ構成でオブジェクトを作る。
    pub fn new(kind: ObjectKind, layer: u32, start: Frame, end: Frame) -> Self {
        let mut filters = Vec::new();
        if let Some(src) = kind.source_filter().and_then(Filter::new) {
            filters.push(src);
        }
        let output = if kind.is_audio() { registry::STANDARD_PLAY } else { registry::STANDARD_DRAW };
        filters.push(Filter::new(output).expect("組み込みフィルタ"));
        Self {
            id: ObjectId(0),
            layer,
            start,
            end: end.max(start),
            group: None,
            audio: kind.is_audio(),
            overlay: true,
            camera: false,
            clipping: false,
            filters,
            extra: Vec::new(),
        }
    }

    pub fn kind(&self) -> ObjectKind {
        self.filters.first().map_or(ObjectKind::Other, |f| ObjectKind::from_filter_name(&f.name))
    }

    pub fn source(&self) -> Option<&Filter> {
        self.filters.first()
    }

    pub fn source_mut(&mut self) -> Option<&mut Filter> {
        self.filters.first_mut()
    }

    /// 標準描画 / 標準再生
    pub fn output(&self) -> Option<&Filter> {
        self.filters.last().filter(|f| f.def().is_some_and(|d| d.role == FilterRole::Output))
    }

    /// フレーム数
    pub fn len(&self) -> Frame {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn contains(&self, frame: Frame) -> bool {
        (self.start..=self.end).contains(&frame)
    }

    /// オブジェクト内の進行度(開始=0.0, 終了=1.0)
    pub fn progress(&self, frame: Frame) -> f64 {
        if self.end == self.start {
            return 0.0;
        }
        (frame.saturating_sub(self.start) as f64 / (self.end - self.start) as f64).clamp(0.0, 1.0)
    }

    pub fn overlaps(&self, layer: u32, start: Frame, end: Frame) -> bool {
        self.layer == layer && self.start <= end && start <= self.end
    }

    /// タイムライン表示用の名前
    pub fn display_name(&self) -> String {
        let kind = self.kind();
        let src = self.source();
        match kind {
            ObjectKind::Text => {
                let t = src.and_then(|f| f.get("text")).and_then(Value::as_str).unwrap_or("");
                let line = t.lines().next().unwrap_or("").trim();
                if line.is_empty() { "テキスト".into() } else { line.to_string() }
            }
            k if k.uses_file() => {
                let p = src.and_then(|f| f.get("file")).and_then(Value::as_str).unwrap_or("");
                match p.rsplit(['/', '\\']).next() {
                    Some(name) if !name.is_empty() => name.to_string(),
                    _ => format!("{}(未設定)", k.label()),
                }
            }
            _ => src.map_or_else(|| "オブジェクト".into(), |f| f.name.clone()),
        }
    }

    /// フィルタ効果を出力フィルタの直前に追加する。
    pub fn add_effect(&mut self, filter: Filter) {
        let at = if self.output().is_some() { self.filters.len() - 1 } else { self.filters.len() };
        self.filters.insert(at, filter);
    }

    /// `frame` で 2 つに分割する(`frame` は右側の先頭)。
    /// トラックバーは分割点の値で繋がるように開始値・終了値を調整する。
    pub fn split_at(&self, frame: Frame) -> Option<(TimelineObject, TimelineObject)> {
        if frame <= self.start || frame > self.end {
            return None;
        }
        let mut left = self.clone();
        let mut right = self.clone();
        left.end = frame - 1;
        right.start = frame;

        // 分割点(左の終端 / 右の始端)における元オブジェクトの進行度
        let t_left_end = self.progress(left.end);
        let t_right_start = self.progress(right.start);
        for (lf, rf) in left.filters.iter_mut().zip(right.filters.iter_mut()) {
            for ((_, lv), (_, rv)) in lf.params.iter_mut().zip(rf.params.iter_mut()) {
                if let (Value::Track(lt), Value::Track(rt)) = (lv, rv) {
                    let orig: Track = lt.clone();
                    if !matches!(orig.motion, crate::value::Motion::Fixed | crate::value::Motion::Instant) {
                        lt.end = orig.value_at(t_left_end);
                        rt.start = orig.value_at(t_right_start);
                    }
                }
            }
        }
        Some((left, right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Motion;

    #[test]
    fn split_keeps_motion_continuous() {
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 100);
        let draw = o.filters.last_mut().unwrap();
        draw.set("X", Value::Track(Track { start: 0.0, end: 100.0, motion: Motion::Linear }));

        let (l, r) = o.split_at(50).unwrap();
        assert_eq!((l.start, l.end, r.start, r.end), (0, 49, 50, 100));
        let lx = match l.filters.last().unwrap().get("X") { Some(Value::Track(t)) => t.clone(), _ => panic!() };
        let rx = match r.filters.last().unwrap().get("X") { Some(Value::Track(t)) => t.clone(), _ => panic!() };
        assert_eq!(lx.start, 0.0);
        assert!((lx.end - 49.0).abs() < 1e-9);
        assert!((rx.start - 50.0).abs() < 1e-9);
        assert_eq!(rx.end, 100.0);
        assert!(o.split_at(0).is_none());
    }

    #[test]
    fn kinds() {
        let o = TimelineObject::new(ObjectKind::Audio, 0, 0, 10);
        assert!(o.audio);
        assert_eq!(o.kind(), ObjectKind::Audio);
        assert_eq!(o.output().unwrap().name, "標準再生");
    }
}
