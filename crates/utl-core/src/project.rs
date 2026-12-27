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

/// [`Project::insert_project`] の結果
#[derive(Clone, Debug, Default)]
pub struct InsertReport {
    /// 置いたオブジェクト
    pub ids: Vec<ObjectId>,
    /// コピーしたシーンの数
    pub scenes: usize,
    pub warnings: Vec<String>,
}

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

    /// 全シーンの動画の「再生位置」を、素材のフレーム番号(1 始まり)⇔ 秒で変換する。
    /// `fps_of` は素材ファイルのフレームレート。分からない素材はプロジェクトのフレームレートで換算し、
    /// そのファイル名を返す(警告用)
    pub fn convert_video_pos(&mut self, to_secs: bool, fps_of: &dyn Fn(&str) -> Option<f64>) -> Vec<String> {
        let fallback = self.settings.rate.fps();
        let mut cache: std::collections::HashMap<String, Option<f64>> = std::collections::HashMap::new();
        let mut unknown = std::collections::BTreeSet::new();
        for o in self.all_objects_mut() {
            if o.kind() != crate::object::ObjectKind::Video {
                continue;
            }
            let path = match o.source().and_then(|f| f.get("file")) {
                Some(crate::Value::Path(p)) => p.clone(),
                _ => String::new(),
            };
            let fps = *cache.entry(path.clone()).or_insert_with(|| fps_of(&path).filter(|f| *f > 0.0));
            let fps = fps.unwrap_or_else(|| {
                unknown.insert(path);
                fallback
            });
            if to_secs {
                o.video_pos_frames_to_secs(fps);
            } else {
                o.video_pos_secs_to_frames(fps);
            }
        }
        unknown.into_iter().collect()
    }

    /// `at` で分割し、右側の ID を返す。右側は素材の続きから再生する
    pub fn split(&mut self, id: ObjectId, at: Frame) -> Option<ObjectId> {
        let o = self.get(id)?;
        let dframes = at - o.start;
        let (left, mut right) = o.split_at(at)?;
        right.advance_playback(dframes, self.settings.rate);
        *self.get_mut(id)? = left;
        Some(self.add(right))
    }

    /// `ids` のうち `at` をまたぐものをまとめて分割し、分割した数を返す。
    /// 分割したオブジェクトを含むグループは、`keep_groups` なら切れ目より後ろを新しいグループにし
    /// (前後を別々に動かせるように)、そうでなければグループを解除する
    pub fn split_many(&mut self, ids: &[ObjectId], at: Frame, keep_groups: bool) -> usize {
        let targets: Vec<ObjectId> =
            ids.iter().copied().filter(|id| self.get(*id).is_some_and(|o| at > o.start && at <= o.end)).collect();
        let groups: std::collections::BTreeSet<u32> = targets.iter().filter_map(|id| self.get(*id)?.group).collect();
        for id in &targets {
            self.split(*id, at);
        }
        if !keep_groups {
            for o in self.objects.iter_mut().filter(|o| o.group.is_some_and(|g| groups.contains(&g))) {
                o.group = None;
            }
            return targets.len();
        }
        for g in groups {
            let members = |after: bool| -> Vec<ObjectId> {
                self.objects.iter().filter(|o| o.group == Some(g) && (o.start >= at) == after).map(|o| o.id).collect()
            };
            let (left, right) = (members(false), members(true));
            if left.is_empty() || right.is_empty() {
                continue;
            }
            let ng = self.next_group();
            for id in right {
                if let Some(o) = self.get_mut(id) {
                    o.group = Some(ng);
                }
            }
        }
        targets.len()
    }

    /// 別のプロジェクト `other` の Root の中身を、編集中のシーンの `at` フレームから、
    /// 空いているレイヤー(元の一番上のレイヤーから下へ探す)に置く。
    /// - 中で使っているシーンは空いている番号にコピーし、シーンオブジェクトの参照を付け替える
    /// - フレームレートが違えば、時刻が合うように変換する
    /// - グループ番号は振り直す
    /// - レイヤーの名前・非表示・ロックは、置いた先のレイヤーが空のときだけ引き継ぐ
    pub fn insert_project(&mut self, mut other: Project, at: Frame) -> Result<InsertReport, String> {
        let mut report = InsertReport::default();
        other.switch_scene(0);
        let (from, to) = (other.settings.rate, self.settings.rate);
        if from != to {
            let dropped = other.convert_rate(to);
            report.warnings.push(format!("フレームレートが違うため、{:.3} fps → {:.3} fps に合わせて配置しました", from.fps(), to.fps()));
            if dropped > 0 {
                report.warnings.push(format!("短すぎて 1 フレームに満たなくなった {dropped} 個のオブジェクトは置きませんでした"));
            }
        }
        let (objs, src_layers) = match other.view(0) {
            Some(v) => (v.objects.to_vec(), v.layers.clone()),
            None => return Err("Root シーンがありません".into()),
        };
        if objs.is_empty() {
            return Err("挿入するオブジェクトがありません".into());
        }
        let need = other.scene_ids().len() - 1;
        if need > self.free_scene_count() {
            return Err(format!(
                "シーンが {need} 個必要ですが、空きが {} 個しかありません(シーンは最大 {} 個)",
                self.free_scene_count(),
                MAX_SCENES - 1
            ));
        }
        let top = self.find_paste_layer(&objs, at).ok_or("置ける場所がありません")?;
        let base_start = objs.iter().map(|o| o.start).min().unwrap_or(0);
        let base_layer = objs.iter().map(|o| o.layer).min().unwrap_or(0);
        let max_layer = objs.iter().map(|o| o.layer).max().unwrap_or(0);
        // 置く前に、行き先のレイヤーが空かどうかを見ておく
        let empty: std::collections::BTreeSet<u32> = (base_layer..=max_layer)
            .map(|l| l - base_layer + top)
            .filter(|&l| !self.objects.iter().any(|o| o.layer == l) && self.layers.get(&l).is_none_or(|s| s.is_default()))
            .collect();

        let map = self.copy_scenes_from(&other).map_err(|n| format!("シーンが {n} 個必要です"))?;
        report.scenes = map.len();
        let mut next_group = self.next_group();
        let mut regroup = std::collections::HashMap::new();
        for o in objs {
            let mut n = o.clone();
            n.remap_scene(&map);
            n.layer = o.layer - base_layer + top;
            n.move_to(o.start - base_start + at);
            n.group = o.group.map(|g| {
                *regroup.entry(g).or_insert_with(|| {
                    next_group += 1;
                    next_group - 1
                })
            });
            report.ids.push(self.add(n));
        }
        for (l, st) in src_layers.range(base_layer..=max_layer) {
            let dst = l - base_layer + top;
            if empty.contains(&dst) {
                let st = st.clone();
                self.update_layer(dst, |d| *d = st);
            } else if st.hidden && !self.is_hidden(dst) {
                report.warnings.push(format!(
                    "レイヤー {}「{}」は元のプロジェクトでは非表示でしたが、置いた先のレイヤー {} に他のオブジェクトがあるため表示のままです",
                    l + 1,
                    st.name,
                    dst + 1
                ));
            }
        }
        if !other.markers.is_empty() {
            report.warnings.push("挿入したプロジェクトのマーカーは引き継いでいません".into());
        }
        Ok(report)
    }

    /// 使われていない最大のグループ番号 + 1(全シーン)
    pub fn next_group(&self) -> u32 {
        self.views().flat_map(|v| v.objects.iter()).filter_map(|o| o.group).max().unwrap_or(0) + 1
    }

    /// 全シーンのフレーム位置を `rate` に合わせて変換する(同じ時刻になるように)。
    /// 短すぎて長さが 0 になったオブジェクトは捨て、その数を返す
    pub fn convert_rate(&mut self, rate: FrameRate) -> usize {
        let ratio = rate.fps() / self.settings.rate.fps();
        self.settings.rate = rate;
        if (ratio - 1.0).abs() < 1e-9 {
            return 0;
        }
        let mut dropped = 0;
        let mut convert = |objs: &mut Vec<TimelineObject>| {
            let before = objs.len();
            objs.retain_mut(|o| o.rescale(ratio));
            dropped += before - objs.len();
        };
        convert(&mut self.objects);
        for s in self.stored.values_mut() {
            convert(&mut s.objects);
        }
        self.markers = std::mem::take(&mut self.markers)
            .into_iter()
            .map(|(f, n)| ((f as f64 * ratio).round() as Frame, n))
            .collect();
        dropped
    }

    /// Root 以外のシーンの空き数
    pub fn free_scene_count(&self) -> usize {
        (1..MAX_SCENES).filter(|i| !self.scenes.contains_key(i)).count()
    }

    /// `other` の Root 以外のシーンを、空いている番号にコピーする。戻り値は番号の対応(元 → 新)。
    /// コピーしたシーンの中のシーンオブジェクトも新しい番号を指すように直す。
    /// Root の中身は呼び出し側で置く(対応表で [`TimelineObject::remap_scene`] すること)。
    /// 空きが足りなければ何もせず Err(必要な数)
    pub fn copy_scenes_from(&mut self, other: &Project) -> Result<BTreeMap<u32, u32>, usize> {
        let src: Vec<u32> = other.scene_ids().into_iter().filter(|&i| i != 0).collect();
        if src.len() > self.free_scene_count() {
            return Err(src.len());
        }
        let mut free = (1..MAX_SCENES).filter(|i| !self.scenes.contains_key(i));
        let map: BTreeMap<u32, u32> = src.iter().map(|&i| (i, free.next().expect("空きは数えてある"))).collect();
        let current = self.current;
        for (&old, &new) in &map {
            let (Some(info), Some(view)) = (other.scene_info(old), other.view(old)) else { continue };
            self.set_scene_info(new, info.clone());
            let objs: Vec<TimelineObject> = view.objects.to_vec();
            let layers = view.layers.clone();
            self.switch_scene(new);
            for mut o in objs {
                o.remap_scene(&map);
                self.add(o);
            }
            self.layers = layers;
        }
        self.switch_scene(current);
        Ok(map)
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

    fn pos(p: &Project, id: ObjectId) -> f64 {
        p.get(id).unwrap().source().unwrap().get("再生位置").and_then(crate::Value::as_f64).unwrap()
    }

    #[test]
    fn split_continues_playback() {
        // 30fps のプロジェクト。動画(素材 15fps)・シーン・音声を 40 フレーム目で分割
        let mut p = Project::new(ProjectSettings::default());
        assert_eq!(p.settings.rate.fps(), 30.0);
        let v = p.add(TimelineObject::new(ObjectKind::Video, 0, 10, 99));
        let s = p.add(TimelineObject::new(ObjectKind::Scene, 1, 10, 99));
        let a = p.add(TimelineObject::new(ObjectKind::Audio, 2, 10, 99));
        let v2 = p.split(v, 40).unwrap();
        let s2 = p.split(s, 40).unwrap();
        let a2 = p.split(a, 40).unwrap();
        assert_eq!(pos(&p, v), 0.0);
        assert_eq!(pos(&p, v2), 1.0); // 動画・音声は秒(30 フレーム = 1 秒)
        assert_eq!(pos(&p, s2), 31.0); // シーンはフレーム
        assert_eq!(pos(&p, a2), 1.0);
        // 再生速度 200% なら 2 倍進む
        p.get_mut(v2).unwrap().source_mut().unwrap().set("再生速度", crate::Value::Track(crate::Track::fixed(200.0)));
        let v3 = p.split(v2, 55).unwrap();
        assert_eq!(pos(&p, v3), 2.0);
    }

    #[test]
    fn convert_video_pos_between_frames_and_secs() {
        let mut p = Project::new(ProjectSettings::default());
        let mut mk = |file: &str, pos: f64| {
            let mut o = TimelineObject::new(ObjectKind::Video, 0, 0, 9);
            o.source_mut().unwrap().set("file", crate::Value::Path(file.into()));
            o.source_mut().unwrap().set("再生位置", crate::Value::Track(crate::Track::fixed(pos)));
            let id = p.add(o);
            p.get_mut(id).unwrap().layer = id.0 as u32;
            id
        };
        let a = mk("/a.mp4", 61.0); // 60fps の素材の 61 フレーム目 = 1 秒
        let b = mk("/b.mp4", 31.0); // fps が分からない → プロジェクトの 30fps で 1 秒
        let fps = |f: &str| (f == "/a.mp4").then_some(60.0);
        assert_eq!(p.convert_video_pos(true, &fps), vec!["/b.mp4".to_string()]);
        assert_eq!((pos(&p, a), pos(&p, b)), (1.0, 1.0));
        p.convert_video_pos(false, &fps);
        assert_eq!((pos(&p, a), pos(&p, b)), (61.0, 31.0));
    }

    #[test]
    fn convert_rate_keeps_time() {
        let mut p = Project::new(ProjectSettings { rate: FrameRate::new(15, 1), ..ProjectSettings::default() });
        let mut o = TimelineObject::new(ObjectKind::Text, 0, 15, 44);
        o.add_midpoint(30);
        let id = p.add(o);
        p.add(TimelineObject::new(ObjectKind::Scene, 1, 0, 14));
        p.markers.insert(15, "a".into());
        let dropped = p.convert_rate(FrameRate::new(30, 1));
        assert_eq!(dropped, 0);
        let o = p.get(id).unwrap();
        assert_eq!((o.start, o.end, o.midpoints.clone()), (30, 89, vec![60]));
        assert!(p.markers.contains_key(&30));
        // 60 → 30 で 1 フレームのものは消える
        let mut q = Project::new(ProjectSettings { rate: FrameRate::new(60, 1), ..ProjectSettings::default() });
        q.add(TimelineObject::new(ObjectKind::Text, 0, 3, 3));
        q.add(TimelineObject::new(ObjectKind::Text, 0, 4, 5));
        assert_eq!(q.convert_rate(FrameRate::new(30, 1)), 1);
        assert_eq!(q.objects().len(), 1);
    }

    #[test]
    fn copy_scenes_renumbers_references() {
        let mut dst = Project::new(ProjectSettings::default());
        dst.add_scene(); // 1 は使用中
        let mut src = Project::new(ProjectSettings::default());
        let s1 = src.add_scene().unwrap();
        let s2 = src.add_scene().unwrap();
        src.switch_scene(s1);
        let mut inner = TimelineObject::new(ObjectKind::Scene, 0, 0, 9);
        inner.source_mut().unwrap().set("scene", crate::Value::Track(crate::Track::fixed(s2 as f64)));
        src.add(inner);
        src.update_layer(0, |l| l.hidden = true);
        src.switch_scene(0);
        let map = dst.copy_scenes_from(&src).unwrap();
        assert_eq!(map, BTreeMap::from([(1, 2), (2, 3)]));
        let v = dst.view(2).unwrap();
        assert_eq!(v.objects[0].source().unwrap().get("scene").and_then(crate::Value::as_f64), Some(3.0));
        assert!(v.is_hidden(0));
        assert_eq!(dst.current_scene(), 0);
        // 空きが足りなければ何もしない
        for _ in 0..45 {
            dst.add_scene();
        }
        assert_eq!(dst.copy_scenes_from(&src), Err(2));
    }

    #[test]
    fn split_many_splits_group_and_separates_halves() {
        let mut p = Project::new(ProjectSettings::default());
        let mk = |p: &mut Project, kind, layer, s, e| {
            let mut o = TimelineObject::new(kind, layer, s, e);
            o.group = Some(1);
            p.add(o)
        };
        let v1 = mk(&mut p, ObjectKind::Video, 0, 0, 59);
        let v2 = mk(&mut p, ObjectKind::Video, 0, 60, 119);
        let sc = mk(&mut p, ObjectKind::Scene, 2, 0, 119);
        let ids = [v1, v2, sc];
        assert_eq!(p.split_many(&ids, 90, true), 2);
        let objs: Vec<_> = p.objects().iter().map(|o| (o.layer, o.start, o.end, o.group)).collect();
        // 前: v1, v2 の左, シーンの左 = グループ 1。後ろ: v2 の右, シーンの右 = 新しいグループ 2
        assert!(objs.contains(&(0, 0, 59, Some(1))));
        assert!(objs.contains(&(0, 60, 89, Some(1))));
        assert!(objs.contains(&(2, 0, 89, Some(1))));
        assert!(objs.contains(&(0, 90, 119, Some(2))));
        assert!(objs.contains(&(2, 90, 119, Some(2))));
        let right_v = p.objects().iter().find(|o| o.layer == 0 && o.start == 90).unwrap().id;
        assert_eq!(pos(&p, right_v), 1.0);
        // 境界ちょうど(v2 の先頭)で分けると、分割は無くグループだけ分かれる
        let mut q = Project::new(ProjectSettings::default());
        let a = mk(&mut q, ObjectKind::Video, 0, 0, 59);
        let b = mk(&mut q, ObjectKind::Video, 0, 60, 119);
        assert_eq!(q.split_many(&[a, b], 60, true), 0);
        assert_eq!(q.get(a).unwrap().group, Some(1));
    }

    #[test]
    fn split_many_ungroups_by_default() {
        // 動画と音声のグループを分割すると、既定ではグループが解除され、後ろ側は続きから再生する
        let mut p = Project::new(ProjectSettings::default());
        let mut mk = |kind, layer| {
            let mut o = TimelineObject::new(kind, layer, 0, 119);
            o.group = Some(1);
            p.add(o)
        };
        let v = mk(ObjectKind::Video, 0);
        let a = mk(ObjectKind::Audio, 1);
        let other = p.add({
            let mut o = TimelineObject::new(ObjectKind::Text, 2, 0, 9);
            o.group = Some(5);
            o
        });
        assert_eq!(p.split_many(&[v, a], 25, false), 2);
        assert!(p.objects().iter().filter(|o| o.id != other).all(|o| o.group.is_none()));
        assert_eq!(p.get(other).unwrap().group, Some(5));
        let rv = p.objects().iter().find(|o| o.layer == 0 && o.start == 25).unwrap().id;
        let ra = p.objects().iter().find(|o| o.layer == 1 && o.start == 25).unwrap().id;
        assert_eq!(pos(&p, rv), 0.833); // 25 フレーム = 0.833 秒先
        assert_eq!(pos(&p, ra), 0.833);
    }

    #[test]
    fn insert_project_places_below_and_keeps_hidden_layers() {
        // 挿入先: レイヤー 0〜1 にオブジェクト、シーン 1 を使用中
        let mut dst = Project::new(ProjectSettings::default());
        dst.add(TimelineObject::new(ObjectKind::Video, 0, 0, 299));
        dst.add(TimelineObject::new(ObjectKind::Text, 1, 0, 299));
        dst.add_scene();
        // 挿入するもの: 15fps。レイヤー 0 動画、レイヤー 1 シーン 1 を映す(非表示)、グループ 1
        let mut src = Project::new(ProjectSettings { rate: FrameRate::new(15, 1), ..ProjectSettings::default() });
        let s1 = src.add_scene().unwrap();
        src.set_scene_info(s1, SceneInfo { name: "速度計".into(), width: 1920, height: 1080, alpha: true });
        src.switch_scene(s1);
        src.add(TimelineObject::new(ObjectKind::Text, 0, 0, 149));
        src.switch_scene(0);
        let mut v = TimelineObject::new(ObjectKind::Video, 0, 0, 149);
        v.group = Some(1);
        src.add(v);
        let mut sc = TimelineObject::new(ObjectKind::Scene, 1, 0, 149);
        sc.group = Some(1);
        sc.source_mut().unwrap().set("scene", crate::Value::Track(crate::Track::fixed(1.0)));
        src.add(sc);
        src.update_layer(1, |l| {
            l.hidden = true;
            l.name = "速度計(編集用)".into();
        });
        src.markers.insert(0, String::new());

        let r = dst.insert_project(src, 30).unwrap();
        assert_eq!((r.ids.len(), r.scenes), (2, 1));
        assert!(r.warnings.iter().any(|w| w.contains("fps")));
        let placed: Vec<_> = r.ids.iter().map(|id| dst.get(*id).unwrap().clone()).collect();
        // 空いているレイヤー 2・3 に、30fps に直して置かれる
        assert_eq!((placed[0].layer, placed[0].start, placed[0].end), (2, 30, 329));
        assert_eq!(placed[1].layer, 3);
        assert_eq!(placed[1].source().unwrap().get("scene").and_then(crate::Value::as_f64), Some(2.0));
        assert_eq!(placed[0].group, placed[1].group);
        assert!(placed[0].group.is_some());
        assert!(dst.is_hidden(3) && !dst.is_hidden(2));
        assert_eq!(dst.scene_name(2), "速度計");
        assert_eq!(dst.view(2).unwrap().objects[0].end, 299);
        // 2 回目は下に置かれ、別のグループ・別のシーンになる
        let mut src2 = Project::new(ProjectSettings::default());
        src2.add(TimelineObject::new(ObjectKind::Text, 0, 0, 9));
        let r2 = dst.insert_project(src2, 30).unwrap();
        assert_eq!(dst.get(r2.ids[0]).unwrap().layer, 2 + 2); // 0〜3 は使用中なので 4
    }
}
