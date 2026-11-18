//! プロジェクト全体。`.exo` の `[exedit]` セクション + オブジェクト群に対応。

use crate::object::{ObjectId, TimelineObject};
use std::collections::BTreeMap;
use crate::time::{Frame, FrameRate};

/// AviUtl 拡張編集と同じレイヤー上限
pub const MAX_LAYERS: u32 = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectSettings {
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub audio_rate: u32,
    pub audio_ch: u32,
}

impl Default for ProjectSettings {
    fn default() -> Self {
        Self { width: 1920, height: 1080, rate: FrameRate::new(30, 1), audio_rate: 48000, audio_ch: 2 }
    }
}

/// レイヤーの状態(既定値以外のものだけ保持する)
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LayerState {
    /// 非表示: プレビュー・音声・出力のいずれにも含めない
    pub hidden: bool,
    /// ロック: タイムライン・プレビューで選択・編集できない
    pub locked: bool,
    pub name: String,
}

impl LayerState {
    pub fn is_default(&self) -> bool {
        *self == LayerState::default()
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Project {
    pub settings: ProjectSettings,
    objects: Vec<TimelineObject>,
    next_id: u64,
    /// レイヤー(0 始まり) → 状態
    pub layers: BTreeMap<u32, LayerState>,
}

impl Project {
    pub fn new(settings: ProjectSettings) -> Self {
        Self { settings, objects: Vec::new(), next_id: 1, layers: BTreeMap::new() }
    }

    pub fn is_hidden(&self, layer: u32) -> bool {
        self.layers.get(&layer).is_some_and(|l| l.hidden)
    }

    pub fn is_locked(&self, layer: u32) -> bool {
        self.layers.get(&layer).is_some_and(|l| l.locked)
    }

    /// レイヤーの状態を変更する(既定値に戻ったものは取り除く)
    pub fn update_layer(&mut self, layer: u32, f: impl FnOnce(&mut LayerState)) {
        let st = self.layers.entry(layer).or_default();
        f(st);
        if st.is_default() {
            self.layers.remove(&layer);
        }
    }

    pub fn objects(&self) -> &[TimelineObject] {
        &self.objects
    }

    /// オブジェクトを追加し、ID を割り当てて返す。配置可能かは呼び出し側で確認すること。
    pub fn add(&mut self, mut obj: TimelineObject) -> ObjectId {
        self.next_id = self.next_id.max(1);
        obj.id = ObjectId(self.next_id);
        self.next_id += 1;
        let id = obj.id;
        self.objects.push(obj);
        id
    }

    pub fn remove(&mut self, id: ObjectId) -> Option<TimelineObject> {
        let i = self.objects.iter().position(|o| o.id == id)?;
        Some(self.objects.remove(i))
    }

    pub fn get(&self, id: ObjectId) -> Option<&TimelineObject> {
        self.objects.iter().find(|o| o.id == id)
    }

    pub fn get_mut(&mut self, id: ObjectId) -> Option<&mut TimelineObject> {
        self.objects.iter_mut().find(|o| o.id == id)
    }

    /// 同一レイヤーで重ならずに配置できるか(`ignore` は自分自身の除外用)。
    pub fn can_place(&self, layer: u32, start: Frame, end: Frame, ignore: Option<ObjectId>) -> bool {
        layer < MAX_LAYERS
            && start <= end
            && !self
                .objects
                .iter()
                .any(|o| Some(o.id) != ignore && o.overlaps(layer, start, end))
    }

    /// `start..=end` を置ける最も上(番号の小さい)のレイヤー
    pub fn first_free_layer(&self, start: Frame, end: Frame) -> Option<u32> {
        (0..MAX_LAYERS).find(|&l| self.can_place(l, start, end, None))
    }

    /// 指定フレーム・レイヤーにあるオブジェクト
    pub fn object_at(&self, layer: u32, frame: Frame) -> Option<&TimelineObject> {
        self.objects.iter().find(|o| o.layer == layer && o.contains(frame))
    }

    /// プロジェクトの長さ(最後のオブジェクトの終端 + 1)
    pub fn length(&self) -> Frame {
        self.objects.iter().map(|o| o.end + 1).max().unwrap_or(0)
    }

    /// `at` で分割する。成功すれば右側の ID を返す。
    pub fn split(&mut self, id: ObjectId, at: Frame) -> Option<ObjectId> {
        let (left, right) = self.get(id)?.split_at(at)?;
        *self.get_mut(id)? = left;
        Some(self.add(right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::ObjectKind;

    #[test]
    fn placement() {
        let mut p = Project::new(ProjectSettings::default());
        let a = p.add(TimelineObject::new(ObjectKind::Text, 0, 0, 29));
        assert!(!p.can_place(0, 29, 40, None));
        assert!(p.can_place(0, 30, 40, None));
        assert!(p.can_place(0, 10, 40, Some(a)));
        assert_eq!(p.first_free_layer(10, 20), Some(1));
        assert_eq!(p.length(), 30);

        let b = p.split(a, 15).unwrap();
        assert_eq!(p.get(a).unwrap().end, 14);
        assert_eq!(p.get(b).unwrap().start, 15);
    }
}
