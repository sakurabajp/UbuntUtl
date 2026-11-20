//! プロジェクト全体。`.exo` の `[exedit]` セクション + オブジェクト群に対応。
//!
//! AviUtl と同じく複数のシーン(0 = Root、1〜49)を持てる。編集中のシーンのオブジェクトは
//! `Project` 自身が持ち(`objects()` / `add()` などはすべて編集中のシーンが対象)、
//! それ以外のシーンの中身は別に保管しておき、[`Project::switch_scene`] で入れ替える。

use crate::object::{ObjectId, TimelineObject};
use std::collections::BTreeMap;
use crate::time::{Frame, FrameRate};

/// AviUtl 拡張編集と同じレイヤー上限
pub const MAX_LAYERS: u32 = 100;
/// シーン番号の上限(0 = Root、1〜49)
pub const MAX_SCENES: u32 = 50;

/// Root 以外のシーンの設定
#[derive(Clone, Debug, PartialEq)]
pub struct SceneInfo {
    /// 空なら「Scene N」と表示する
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// 背景を透明にする(シーンオブジェクトとして重ねたとき下が透ける)。無効なら黒
    pub alpha: bool,
}

/// 編集中でないシーンの中身
#[derive(Clone, Debug, PartialEq, Default)]
struct StoredScene {
    objects: Vec<TimelineObject>,
    layers: BTreeMap<u32, LayerState>,
}

/// シーンの中身を読むための参照(描画・音声ミックス用)
#[derive(Clone, Copy, Debug)]
pub struct SceneView<'a> {
    pub index: u32,
    pub objects: &'a [TimelineObject],
    pub layers: &'a BTreeMap<u32, LayerState>,
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
}

impl SceneView<'_> {
    pub fn is_hidden(&self, layer: u32) -> bool {
        self.layers.get(&layer).is_some_and(|l| l.hidden)
    }

    /// シーンの長さ(最後のオブジェクトの終端 + 1)
    pub fn length(&self) -> Frame {
        self.objects.iter().map(|o| o.end + 1).max().unwrap_or(0)
    }
}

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
    /// 編集中のシーン(0 = Root)
    current: u32,
    /// Root 以外のシーンの設定(存在するシーンの一覧を兼ねる)
    scenes: BTreeMap<u32, SceneInfo>,
    /// 編集中でないシーンの中身(Root を含む)
    stored: BTreeMap<u32, StoredScene>,
    /// マーカー(フレーム → 名前。名前は空でもよい)。プロジェクト全体で共通
    pub markers: BTreeMap<Frame, String>,
}

impl Project {
    pub fn new(settings: ProjectSettings) -> Self {
        Self {
            settings,
            objects: Vec::new(),
            next_id: 1,
            layers: BTreeMap::new(),
            current: 0,
            scenes: BTreeMap::new(),
            stored: BTreeMap::new(),
            markers: BTreeMap::new(),
        }
    }

    /// `frame` のマーカーを付ける / 外す。付けたら true
    pub fn toggle_marker(&mut self, frame: Frame) -> bool {
        if self.markers.remove(&frame).is_some() {
            false
        } else {
            self.markers.insert(frame, String::new());
            true
        }
    }

    /// `frame` より前(dir < 0)/ 後(dir > 0)の最も近いマーカー
    pub fn neighbor_marker(&self, frame: Frame, dir: i32) -> Option<Frame> {
        if dir < 0 { self.markers.range(..frame).next_back().map(|(f, _)| *f) } else { self.markers.range(frame + 1..).next().map(|(f, _)| *f) }
    }

    // ------------------------------------------------------------ シーン

    /// 編集中のシーン番号(0 = Root)
    pub fn current_scene(&self) -> u32 {
        self.current
    }

    /// 存在するシーンの番号(Root を含む、昇順)
    pub fn scene_ids(&self) -> Vec<u32> {
        std::iter::once(0).chain(self.scenes.keys().copied()).collect()
    }

    pub fn has_scene(&self, index: u32) -> bool {
        index == 0 || self.scenes.contains_key(&index)
    }

    /// 表示名
    pub fn scene_name(&self, index: u32) -> String {
        match self.scenes.get(&index) {
            _ if index == 0 => "Root".into(),
            Some(info) if !info.name.is_empty() => info.name.clone(),
            _ => format!("Scene {index}"),
        }
    }

    /// Root 以外のシーンの設定
    pub fn scene_info(&self, index: u32) -> Option<&SceneInfo> {
        self.scenes.get(&index)
    }

    /// Root 以外のシーンの設定を変える(無ければ作る)
    pub fn set_scene_info(&mut self, index: u32, info: SceneInfo) {
        if (1..MAX_SCENES).contains(&index) {
            self.scenes.insert(index, info);
        }
    }

    /// 新しいシーンを作る(空いている最小の番号。大きさは Root と同じ)
    pub fn add_scene(&mut self) -> Option<u32> {
        let index = (1..MAX_SCENES).find(|i| !self.scenes.contains_key(i))?;
        let info = SceneInfo { name: String::new(), width: self.settings.width, height: self.settings.height, alpha: false };
        self.scenes.insert(index, info);
        Some(index)
    }

    /// 編集するシーンを切り替える
    pub fn switch_scene(&mut self, index: u32) -> bool {
        if !self.has_scene(index) {
            return false;
        }
        if index == self.current {
            return true;
        }
        let old = StoredScene { objects: std::mem::take(&mut self.objects), layers: std::mem::take(&mut self.layers) };
        self.stored.insert(self.current, old);
        let new = self.stored.remove(&index).unwrap_or_default();
        self.objects = new.objects;
        self.layers = new.layers;
        self.current = index;
        true
    }

    /// `index` のシーンを編集中にした複製(書き出しで Root を描くときなど)
    pub fn with_scene(&self, index: u32) -> Project {
        let mut p = self.clone();
        p.switch_scene(index);
        p
    }

    /// シーンの中身
    pub fn view(&self, index: u32) -> Option<SceneView<'_>> {
        static EMPTY: std::sync::LazyLock<StoredScene> = std::sync::LazyLock::new(StoredScene::default);
        let (width, height, alpha) = if index == 0 {
            (self.settings.width, self.settings.height, false)
        } else {
            let info = self.scenes.get(&index)?;
            (info.width, info.height, info.alpha)
        };
        let (objects, layers): (&[TimelineObject], _) = if index == self.current {
            (&self.objects, &self.layers)
        } else {
            let s = self.stored.get(&index).unwrap_or(&EMPTY);
            (&s.objects, &s.layers)
        };
        Some(SceneView { index, objects, layers, width, height, alpha })
    }

    /// 編集中のシーンの中身
    pub fn current_view(&self) -> SceneView<'_> {
        self.view(self.current).expect("編集中のシーンは必ず存在する")
    }

    /// すべてのシーンの中身
    pub fn views(&self) -> impl Iterator<Item = SceneView<'_>> {
        self.scene_ids().into_iter().filter_map(|i| self.view(i))
    }

    /// 編集中のシーンの大きさ
    pub fn scene_size(&self) -> (u32, u32) {
        let v = self.current_view();
        (v.width, v.height)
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

    /// `ids` のオブジェクトをまとめて (`dframe`, `dlayer`) だけ動かせるか。
    /// 動かすもの同士は相対位置が変わらないので、それ以外のオブジェクトとの重なりとロックだけを見る
    pub fn can_move_many(&self, ids: &[ObjectId], dframe: i64, dlayer: i64) -> bool {
        ids.iter().all(|id| {
            let Some(o) = self.get(*id) else { return false };
            let (s, l) = (o.start as i64 + dframe, o.layer as i64 + dlayer);
            if s < 0 || l < 0 || l >= MAX_LAYERS as i64 || self.is_locked(l as u32) {
                return false;
            }
            let (s, e, l) = (s as Frame, (o.end as i64 + dframe) as Frame, l as u32);
            !self.objects.iter().any(|other| !ids.contains(&other.id) && other.overlaps(l, s, e))
        })
    }

    pub fn move_many(&mut self, ids: &[ObjectId], dframe: i64, dlayer: i64) {
        for id in ids {
            if let Some(o) = self.get_mut(*id) {
                let start = (o.start as i64 + dframe) as Frame;
                o.layer = (o.layer as i64 + dlayer) as u32;
                o.move_to(start);
            }
        }
    }

    /// `objs` を、先頭フレームが `at` になるよう相対位置を保って置ける最も上のレイヤーのずれ
    /// (元の一番上のレイヤーを基準に下へ探す)。置けなければ None
    pub fn find_paste_layer(&self, objs: &[TimelineObject], at: Frame) -> Option<u32> {
        let base_start = objs.iter().map(|o| o.start).min()?;
        let base_layer = objs.iter().map(|o| o.layer).min()?;
        let span = objs.iter().map(|o| o.layer).max()? - base_layer;
        (base_layer..MAX_LAYERS.saturating_sub(span)).find(|&top| {
            objs.iter().all(|o| {
                let l = o.layer - base_layer + top;
                let s = o.start - base_start + at;
                !self.is_locked(l) && self.can_place(l, s, s + o.end - o.start, None)
            })
        })
    }

    // ------------------------------------------------------------ レイヤー・素材の一括操作

    /// レイヤー `at` に空のレイヤーを挿入する(`at` 以降を 1 つ下へずらす)。最下段にオブジェクトがあれば失敗
    pub fn insert_layer(&mut self, at: u32) -> bool {
        if at >= MAX_LAYERS || self.objects.iter().any(|o| o.layer + 1 >= MAX_LAYERS && o.layer >= at) {
            return false;
        }
        for o in self.objects.iter_mut().filter(|o| o.layer >= at) {
            o.layer += 1;
        }
        self.layers = std::mem::take(&mut self.layers)
            .into_iter()
            .filter(|(l, _)| *l + 1 < MAX_LAYERS || *l < at)
            .map(|(l, st)| (if l >= at { l + 1 } else { l }, st))
            .collect();
        true
    }

    /// レイヤー `at` をオブジェクトごと削除し、下のレイヤーを 1 つ上へ詰める。削除したオブジェクト数を返す
    pub fn delete_layer(&mut self, at: u32) -> usize {
        let before = self.objects.len();
        self.objects.retain(|o| o.layer != at);
        for o in self.objects.iter_mut().filter(|o| o.layer > at) {
            o.layer -= 1;
        }
        self.layers = std::mem::take(&mut self.layers)
            .into_iter()
            .filter(|(l, _)| *l != at)
            .map(|(l, st)| (if l > at { l - 1 } else { l }, st))
            .collect();
        before - self.objects.len()
    }

    /// `ids` を削除し、同じレイヤーでその後ろにあるオブジェクトを、削除した長さだけ前へ詰める
    pub fn ripple_delete(&mut self, ids: &[ObjectId]) -> usize {
        let mut removed: Vec<TimelineObject> = ids.iter().filter_map(|id| self.remove(*id)).collect();
        // 後ろのものから詰めると、前のものの位置計算に影響しない
        removed.sort_by_key(|o| std::cmp::Reverse(o.start));
        for gone in &removed {
            let len = gone.len();
            for o in self.objects.iter_mut().filter(|o| o.layer == gone.layer && o.start > gone.end) {
                o.move_to(o.start - len);
            }
        }
        removed.len()
    }

    /// 全シーンのオブジェクト(書き換え用)
    pub fn all_objects_mut(&mut self) -> impl Iterator<Item = &mut TimelineObject> {
        self.objects.iter_mut().chain(self.stored.values_mut().flat_map(|s| s.objects.iter_mut()))
    }

    /// 全シーンで使われている素材ファイル(動画・画像・音声)
    pub fn media_paths(&self) -> std::collections::BTreeSet<String> {
        self.views()
            .flat_map(|v| v.objects.iter())
            .filter(|o| o.kind().uses_file())
            .filter_map(|o| match o.source().and_then(|f| f.get("file")) {
                Some(crate::Value::Path(p)) if !p.is_empty() => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    /// 全シーンで、素材ファイル `from` を `to` に置き換える。置き換えた数を返す
    pub fn replace_media_path(&mut self, from: &str, to: &str) -> usize {
        let mut n = 0;
        for o in self.all_objects_mut() {
            if !o.kind().uses_file() {
                continue;
            }
            if let Some(f) = o.source_mut()
                && let Some(crate::Value::Path(p)) = f.get_mut("file")
                && p == from
            {
                *p = to.to_string();
                n += 1;
            }
        }
        n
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

        // まとめて移動: 選択同士は重なっても良いが、他とは重ならない
        let c = p.add(TimelineObject::new(ObjectKind::Text, 1, 0, 9));
        let d = p.add(TimelineObject::new(ObjectKind::Text, 1, 40, 49));
        assert!(p.can_move_many(&[a, c], 5, 0));
        assert!(!p.can_move_many(&[c], 35, 0)); // d と重なる
        assert!(p.can_move_many(&[c, d], 35, 0)); // d も一緒に動くなら可
        assert!(!p.can_move_many(&[c], 0, -1)); // a と重なる
        p.update_layer(2, |l| l.locked = true);
        assert!(!p.can_move_many(&[c], 0, 1)); // ロックされたレイヤーへは入れない
        p.move_many(&[c, d], 100, 2);
        assert_eq!((p.get(c).unwrap().layer, p.get(c).unwrap().start), (3, 100));

        // 貼り付け位置: レイヤー 0 は a があるので下へずれる
        let clip = vec![TimelineObject::new(ObjectKind::Shape, 0, 0, 9)];
        assert_eq!(p.find_paste_layer(&clip, 5), Some(1));
        assert_eq!(p.find_paste_layer(&clip, 50), Some(0));

        let b = p.split(a, 15).unwrap();
        assert_eq!(p.get(a).unwrap().end, 14);
        assert_eq!(p.get(b).unwrap().start, 15);
    }

    #[test]
    fn markers() {
        let mut p = Project::new(ProjectSettings::default());
        assert!(p.toggle_marker(30));
        assert!(p.toggle_marker(90));
        assert_eq!(p.neighbor_marker(60, 1), Some(90));
        assert_eq!(p.neighbor_marker(60, -1), Some(30));
        assert_eq!(p.neighbor_marker(30, -1), None);
        assert!(!p.toggle_marker(30));
        assert_eq!(p.markers.len(), 1);
    }

    #[test]
    fn layer_operations() {
        let mut p = Project::new(ProjectSettings::default());
        let a = p.add(TimelineObject::new(ObjectKind::Text, 0, 0, 9));
        let b = p.add(TimelineObject::new(ObjectKind::Text, 2, 0, 9));
        p.update_layer(2, |l| l.name = "B".into());
        assert!(p.insert_layer(1));
        assert_eq!((p.get(a).unwrap().layer, p.get(b).unwrap().layer), (0, 3));
        assert_eq!(p.layers.get(&3).unwrap().name, "B");
        assert_eq!(p.delete_layer(0), 1);
        assert!(p.get(a).is_none());
        assert_eq!(p.get(b).unwrap().layer, 2);
        assert!(p.layers.contains_key(&2) && !p.layers.contains_key(&3));
        // 最下段にオブジェクトがあると挿入できない
        p.add(TimelineObject::new(ObjectKind::Text, MAX_LAYERS - 1, 0, 9));
        assert!(!p.insert_layer(0));

        // 詰めて削除: 同じレイヤーの後ろだけが詰まる
        let mut p = Project::new(ProjectSettings::default());
        let x = p.add(TimelineObject::new(ObjectKind::Text, 0, 0, 9));
        let y = p.add(TimelineObject::new(ObjectKind::Text, 0, 10, 19));
        let z = p.add(TimelineObject::new(ObjectKind::Text, 0, 30, 39));
        let other = p.add(TimelineObject::new(ObjectKind::Text, 1, 30, 39));
        assert_eq!(p.ripple_delete(&[x, z]), 2);
        assert_eq!(p.get(y).unwrap().start, 0);
        assert_eq!(p.get(other).unwrap().start, 30);
    }

    #[test]
    fn media_paths_across_scenes() {
        let mut p = Project::new(ProjectSettings::default());
        let mut v = TimelineObject::new(ObjectKind::Video, 0, 0, 9);
        v.source_mut().unwrap().set("file", crate::Value::Path("/old/a.mp4".into()));
        p.add(v.clone());
        let s = p.add_scene().unwrap();
        p.switch_scene(s);
        p.add(v);
        p.switch_scene(0);
        assert_eq!(p.media_paths().into_iter().collect::<Vec<_>>(), vec!["/old/a.mp4".to_string()]);
        assert_eq!(p.replace_media_path("/old/a.mp4", "/new/a.mp4"), 2);
        assert!(p.media_paths().contains("/new/a.mp4") && p.media_paths().len() == 1);
    }

    #[test]
    fn scenes() {
        let mut p = Project::new(ProjectSettings { width: 640, height: 360, ..Default::default() });
        let root_obj = p.add(TimelineObject::new(ObjectKind::Text, 0, 0, 29));
        assert_eq!(p.scene_ids(), vec![0]);
        let s1 = p.add_scene().unwrap();
        assert_eq!((s1, p.scene_name(1)), (1, "Scene 1".to_string()));
        assert!(p.switch_scene(1));
        assert!(p.objects().is_empty() && p.layers.is_empty());
        let in_scene = p.add(TimelineObject::new(ObjectKind::Shape, 0, 0, 59));
        assert_ne!(root_obj, in_scene, "ID はシーンをまたいで一意");
        p.update_layer(3, |l| l.hidden = true);
        assert_eq!(p.length(), 60);

        // 他のシーンの中身も読める
        let root = p.view(0).unwrap();
        assert_eq!((root.objects.len(), root.length(), root.width), (1, 30, 640));
        assert_eq!(p.current_view().objects[0].id, in_scene);
        assert!(p.view(2).is_none());
        assert_eq!(p.views().count(), 2);

        // 戻ると元どおり
        let snapshot = p.clone();
        assert!(p.switch_scene(0));
        assert_eq!(p.objects()[0].id, root_obj);
        assert!(p.view(1).unwrap().is_hidden(3));
        assert!(!p.switch_scene(7));
        assert_eq!(p.with_scene(1).objects()[0].id, in_scene);
        assert_eq!(p.with_scene(1), snapshot);

        p.set_scene_info(1, SceneInfo { name: "OP".into(), width: 320, height: 180, alpha: true });
        assert_eq!(p.scene_name(1), "OP");
        assert_eq!(p.with_scene(1).scene_size(), (320, 180));
    }
}
