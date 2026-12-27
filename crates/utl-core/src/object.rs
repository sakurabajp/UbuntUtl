//! タイムライン上のオブジェクト。`.exo` の `[N]` セクションに対応。

use crate::filter::Filter;
use crate::registry::{self, FilterRole};
use crate::time::{Frame, FrameRate};
use crate::value::{Motion, Track, TrackPos, Value};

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
    /// グループ制御(下のレイヤーのオブジェクトをまとめて動かす。自身は描画しない)
    GroupControl,
    /// カメラ制御(下のレイヤーの「カメラ制御の対象」のオブジェクトを 3D で写す。自身は描画しない)
    Camera,
    /// 別のシーンを 1 枚の画像として描く
    Scene,
    /// 別のシーンの音声を鳴らす
    SceneAudio,
    /// フィルタオブジェクト: 本体を持たず、上のレイヤーまでの合成結果にフィルタ効果をかける
    FilterObject,
    /// シーンチェンジ: 上のレイヤーの、直前の絵から直後の絵へ切り替える
    SceneChange,
    /// 時間制御: 下のレイヤーのオブジェクトを、別の時刻で描く(止める・逆再生・繰り返し)
    TimeControl,
    /// 直前オブジェクト: 1 つ上のレイヤーのオブジェクトにフィルタ効果を足す
    PrevObject,
    /// 部分フィルタ: 上のレイヤーまでの合成結果の、指定した形の中だけにフィルタ効果をかける
    PartialFilter,
    /// 未対応のオブジェクト(読込データを保持するだけ)
    Other,
}

impl ObjectKind {
    pub const CREATABLE: [ObjectKind; 13] = [
        ObjectKind::Text,
        ObjectKind::Shape,
        ObjectKind::Image,
        ObjectKind::Video,
        ObjectKind::Audio,
        ObjectKind::Scene,
        ObjectKind::SceneAudio,
        ObjectKind::SceneChange,
        ObjectKind::TimeControl,
        ObjectKind::PartialFilter,
        ObjectKind::PrevObject,
        ObjectKind::GroupControl,
        ObjectKind::Camera,
    ];

    pub fn source_filter(self) -> Option<&'static str> {
        Some(match self {
            ObjectKind::Video => registry::VIDEO_FILE,
            ObjectKind::Image => registry::IMAGE_FILE,
            ObjectKind::Text => registry::TEXT,
            ObjectKind::Shape => registry::SHAPE,
            ObjectKind::Audio => registry::AUDIO_FILE,
            ObjectKind::GroupControl => registry::GROUP_CONTROL,
            ObjectKind::Camera => registry::CAMERA_CONTROL,
            ObjectKind::Scene => registry::SCENE,
            ObjectKind::SceneAudio => registry::SCENE_AUDIO,
            ObjectKind::SceneChange => registry::SCENE_CHANGE,
            ObjectKind::TimeControl => registry::TIME_CONTROL,
            ObjectKind::PrevObject => registry::PREV_OBJECT,
            ObjectKind::PartialFilter => registry::PARTIAL_FILTER,
            ObjectKind::FilterObject | ObjectKind::Other => return None,
        })
    }

    pub fn from_filter_name(name: &str) -> Self {
        match name {
            registry::VIDEO_FILE => ObjectKind::Video,
            registry::IMAGE_FILE => ObjectKind::Image,
            registry::TEXT => ObjectKind::Text,
            registry::SHAPE => ObjectKind::Shape,
            registry::AUDIO_FILE => ObjectKind::Audio,
            registry::GROUP_CONTROL => ObjectKind::GroupControl,
            registry::CAMERA_CONTROL => ObjectKind::Camera,
            registry::SCENE => ObjectKind::Scene,
            registry::SCENE_AUDIO => ObjectKind::SceneAudio,
            registry::SCENE_CHANGE => ObjectKind::SceneChange,
            registry::TIME_CONTROL => ObjectKind::TimeControl,
            registry::PREV_OBJECT => ObjectKind::PrevObject,
            registry::PARTIAL_FILTER => ObjectKind::PartialFilter,
            _ => ObjectKind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ObjectKind::FilterObject => "フィルタオブジェクト",
            k => k.source_filter().unwrap_or("その他"),
        }
    }

    pub fn is_audio(self) -> bool {
        matches!(self, ObjectKind::Audio | ObjectKind::SceneAudio)
    }

    /// 自身は描画せず、他のオブジェクトの写り方を変える制御オブジェクト
    pub fn is_control(self) -> bool {
        matches!(self, ObjectKind::GroupControl | ObjectKind::Camera | ObjectKind::TimeControl)
    }

    /// 自身の画像を持たない(標準描画を持たない)オブジェクト
    pub fn has_no_draw(self) -> bool {
        self.is_control() || matches!(self, ObjectKind::SceneChange | ObjectKind::PrevObject | ObjectKind::PartialFilter)
    }

    /// 本体の後ろにフィルタ効果を足して使うオブジェクト(自身の画像は無い)
    pub fn carries_effects(self) -> bool {
        matches!(self, ObjectKind::FilterObject | ObjectKind::PrevObject | ObjectKind::PartialFilter)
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
    /// 中間点(各区間の先頭フレーム。start < m <= end、昇順)。`.exo` の `chain=1` に対応
    pub midpoints: Vec<Frame>,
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
        // 制御オブジェクトは自身を描画しないので標準描画を持たない
        if !kind.has_no_draw() {
            let output = if kind.is_audio() { registry::STANDARD_PLAY } else { registry::STANDARD_DRAW };
            filters.push(Filter::new(output).expect("組み込みフィルタ"));
        }
        // 時間制御は、そのままの速さで進む値(1 → 長さ)から始める
        if kind == ObjectKind::TimeControl
            && let Some(f) = filters.first_mut()
        {
            let len = (end.max(start) - start + 1) as f64;
            f.set("位置", Value::Track(Track::new(1.0, len, Motion::Linear)));
        }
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
            midpoints: Vec::new(),
            filters,
            extra: Vec::new(),
        }
    }

    pub fn kind(&self) -> ObjectKind {
        let Some(first) = self.filters.first() else { return ObjectKind::Other };
        match ObjectKind::from_filter_name(&first.name) {
            // 先頭がフィルタ効果なら(本体が無い)フィルタオブジェクト
            ObjectKind::Other if first.def().is_some_and(|d| d.role == FilterRole::Effect) => ObjectKind::FilterObject,
            k => k,
        }
    }

    /// フィルタ効果 `effect` 1 つだけのフィルタオブジェクト
    pub fn new_filter_object(effect: Filter, layer: u32, start: Frame, end: Frame) -> Self {
        let mut o = Self::new(ObjectKind::Other, layer, start, end);
        // 音声のフィルタ効果なら、音声のフィルタオブジェクト(上のレイヤーの音声にかかる)
        o.audio = effect.def().is_some_and(|d| d.audio);
        o.filters = vec![effect];
        o
    }

    pub fn source(&self) -> Option<&Filter> {
        self.filters.first()
    }

    pub fn source_mut(&mut self) -> Option<&mut Filter> {
        self.filters.first_mut()
    }

    /// 標準描画 ⇔ 拡張描画 を切り替える(共通の値は引き継ぐ。「回転」⇔「Z軸回転」)。
    /// 切り替えたら true
    pub fn toggle_extended_draw(&mut self) -> bool {
        let Some(last) = self.filters.last() else { return false };
        let (to, rename): (&str, &[(&str, &str)]) = match last.name.as_str() {
            registry::STANDARD_DRAW => (registry::EXTENDED_DRAW, &[("回転", "Z軸回転")]),
            registry::EXTENDED_DRAW => (registry::STANDARD_DRAW, &[("Z軸回転", "回転")]),
            _ => return false,
        };
        let Some(mut next) = Filter::new(to) else { return false };
        for (key, value) in &last.params {
            let key = rename.iter().find(|(a, _)| a == key).map_or(key.as_str(), |(_, b)| b);
            if next.get(key).is_some() {
                next.set(key, value.clone());
            }
        }
        *self.filters.last_mut().unwrap() = next;
        self.normalize_tracks();
        true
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
            ObjectKind::FilterObject => format!("フィルタ({})", self.filters.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join("・")),
            ObjectKind::SceneChange => {
                let t = src.and_then(|f| f.get("type")).and_then(Value::as_f64).unwrap_or(0.0) as usize;
                format!("シーンチェンジ({})", registry::SCENE_CHANGE_TYPES.get(t).unwrap_or(&"?"))
            }
            ObjectKind::Scene | ObjectKind::SceneAudio => {
                let n = src.and_then(|f| f.get("scene")).and_then(Value::as_f64).unwrap_or(0.0);
                format!("{} {n}", kind.label())
            }
            _ => src.map_or_else(|| "オブジェクト".into(), |f| f.name.clone()),
        }
    }

    /// フィルタ効果を出力フィルタの直前に追加する。
    pub fn add_effect(&mut self, filter: Filter) {
        let at = if self.output().is_some() { self.filters.len() - 1 } else { self.filters.len() };
        self.filters.insert(at, filter);
    }

    // ------------------------------------------------------------ 中間点

    /// 区間の境界: `[start, 中間点…, end + 1]`
    pub fn boundaries(&self) -> Vec<Frame> {
        let mut b = Vec::with_capacity(self.midpoints.len() + 2);
        b.push(self.start);
        b.extend_from_slice(&self.midpoints);
        b.push(self.end + 1);
        b
    }

    /// フレーム(小数可)が属する区間と、区間内の進行度
    pub fn segment_at(&self, frame: f64) -> (usize, f64) {
        segment_of(&self.boundaries(), frame)
    }

    /// フレーム `frame`(タイムライン上)でトラックを評価する位置。`salt` はランダム移動の種
    pub fn track_pos(&self, frame: f64, salt: u64) -> TrackPos {
        let bounds = self.boundaries();
        let (seg, t) = segment_of(&bounds, frame);
        let len = (self.end - self.start) as f64;
        TrackPos {
            seg,
            t,
            whole: if len > 0.0 { ((frame - self.start as f64) / len).clamp(0.0, 1.0) } else { 0.0 },
            frame: frame - self.start as f64,
            seg_frame: (bounds[seg] - self.start) as f64,
            salt,
        }
    }

    /// 値をフレーム `frame` で評価する(トラックは区間に応じて補間)
    pub fn eval(&self, value: &Value, frame: f64) -> Option<f64> {
        self.eval_salted(value, frame, 0)
    }

    fn eval_salted(&self, value: &Value, frame: f64, salt: u64) -> Option<f64> {
        match value {
            Value::Track(t) => Some(t.value(&self.track_pos(frame, salt))),
            other => other.as_f64(),
        }
    }

    /// フィルタ `filter` のパラメータ `key` をフレーム `frame` で評価する
    pub fn number(&self, filter: &Filter, key: &str, frame: f64) -> Option<f64> {
        // ランダム移動が X・Y などで同じ動きにならないよう、パラメータ名とオブジェクトの位置を種にする
        let salt = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
            ^ self.start.wrapping_mul(0x9E37_79B9) ^ u64::from(self.layer);
        self.eval_salted(filter.get(key)?, frame, salt)
    }

    fn tracks_mut(&mut self) -> impl Iterator<Item = &mut Track> {
        self.filters.iter_mut().flat_map(|f| f.params.iter_mut()).filter_map(|(_, v)| match v {
            Value::Track(t) => Some(t),
            _ => None,
        })
    }

    /// 全トラックの中間点の値の数を、中間点の数に合わせる(不足は終了値で埋める)
    pub fn normalize_tracks(&mut self) {
        self.midpoints.sort_unstable();
        self.midpoints.dedup();
        let (start, end) = (self.start, self.end);
        self.midpoints.retain(|&m| m > start && m <= end);
        let n = self.midpoints.len();
        for t in self.tracks_mut() {
            let fill = t.end;
            t.mids.resize(n, fill);
        }
    }

    /// `frame` に中間点を追加する。各トラックにはその時点の値を入れるので見た目は変わらない
    pub fn add_midpoint(&mut self, frame: Frame) -> bool {
        if frame <= self.start || frame > self.end || self.midpoints.contains(&frame) {
            return false;
        }
        let k = self.midpoints.iter().filter(|&&m| m < frame).count();
        let (seg, u) = self.segment_at(frame as f64);
        for t in self.tracks_mut() {
            let v = t.value_in_segment(seg, u);
            t.mids.insert(k, v);
        }
        self.midpoints.insert(k, frame);
        true
    }

    pub fn remove_midpoint(&mut self, index: usize) {
        if index >= self.midpoints.len() {
            return;
        }
        self.midpoints.remove(index);
        for t in self.tracks_mut() {
            if index < t.mids.len() {
                t.mids.remove(index);
            }
        }
    }

    /// 中間点を移動する(隣の境界は越えられない)
    pub fn move_midpoint(&mut self, index: usize, frame: Frame) -> bool {
        if index >= self.midpoints.len() {
            return false;
        }
        let b = self.boundaries();
        let (prev, next) = (b[index], b[index + 2]);
        if frame <= prev || frame >= next {
            return false;
        }
        self.midpoints[index] = frame;
        true
    }

    /// 中間点ごと平行移動する
    pub fn move_to(&mut self, start: Frame) {
        let len = self.end - self.start;
        let delta = start as i64 - self.start as i64;
        self.start = start;
        self.end = start + len;
        for m in &mut self.midpoints {
            *m = (*m as i64 + delta) as Frame;
        }
    }

    /// 範囲を変更する(範囲外になった中間点は値ごと削除する)
    pub fn set_range(&mut self, start: Frame, end: Frame) {
        self.start = start;
        self.end = end.max(start);
        while let Some(i) = self.midpoints.iter().position(|&m| m <= self.start || m > self.end) {
            self.remove_midpoint(i);
        }
    }

    /// `frame` で 2 つに分割する(`frame` は右側の先頭)。
    /// トラックは分割点の値で繋がるように調整し、中間点はそれぞれ振り分ける。
    pub fn split_at(&self, frame: Frame) -> Option<(TimelineObject, TimelineObject)> {
        if frame <= self.start || frame > self.end {
            return None;
        }
        let mut left = self.clone();
        let mut right = self.clone();
        left.end = frame - 1;
        right.start = frame;
        // 左は frame より前の中間点、右は後ろの中間点を持つ(frame ちょうどの中間点は境界になる)
        let k_left = self.midpoints.iter().filter(|&&m| m < frame).count();
        let k_right = self.midpoints.iter().filter(|&&m| m <= frame).count();
        left.midpoints.truncate(k_left);
        right.midpoints.drain(..k_right);

        let (seg_l, u_l) = self.segment_at(left.end as f64);
        let (seg_r, u_r) = self.segment_at(right.start as f64);
        for (lt, rt) in left.tracks_mut().zip(right.tracks_mut()) {
            let orig = lt.clone();
            lt.mids.truncate(k_left);
            rt.mids.drain(..k_right.min(rt.mids.len()));
            if orig.motion == Motion::Fixed {
                continue;
            }
            lt.end = orig.value_in_segment(seg_l, u_l);
            rt.start = match orig.motion {
                // 瞬間移動は区間の開始値を表示するので、右側の開始値はその区間の値
                Motion::Instant => orig.point(seg_r),
                _ => orig.value_in_segment(seg_r, u_r),
            };
        }
        Some((left, right))
    }
}

/// 秒をミリ秒単位に丸める(動画はデコーダが一番近いフレームを選ぶので、1000fps 未満ならずれない)
fn round_ms(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

impl TimelineObject {
    /// 先頭を `dframes` だけ後ろにずらしたときに、同じ素材の位置から再生が続くよう「再生位置」を進める
    /// (分割の右側など)。動画・音声の再生位置は秒、シーンはフレーム。再生位置が動く(固定でない)ものは変えない
    pub fn advance_playback(&mut self, dframes: Frame, rate: FrameRate) {
        let kind = self.kind();
        let Some(src) = self.source_mut() else { return };
        let fixed = |v: Option<&Value>| match v {
            Some(Value::Track(t)) if t.motion == Motion::Fixed => Some(t.start),
            Some(Value::Track(_)) => None,
            Some(v) => v.as_f64(),
            None => None,
        };
        let Some(pos) = fixed(src.get("再生位置")) else { return };
        let speed = fixed(src.get("再生速度")).unwrap_or(100.0) / 100.0;
        let secs = rate.frame_to_secs(dframes) * speed;
        let new = match kind {
            ObjectKind::Scene => (pos + dframes as f64 * speed).round(),
            ObjectKind::Video | ObjectKind::Audio | ObjectKind::SceneAudio => round_ms(pos + secs),
            _ => return,
        };
        src.set("再生位置", Value::Track(Track::fixed(new)));
    }

    /// 動画の「再生位置」を、素材のフレーム番号(1 始まり。AviUtl 1 の .exo や v1 の .utl)から秒に直す
    pub fn video_pos_frames_to_secs(&mut self, fps: f64) {
        self.map_video_pos(|v| round_ms(((v - 1.0) / fps).max(0.0)));
    }

    /// 動画の「再生位置」を、秒から素材のフレーム番号(1 始まり。AviUtl 1 の .exo 用)に直す
    pub fn video_pos_secs_to_frames(&mut self, fps: f64) {
        self.map_video_pos(|v| (v * fps).round() + 1.0);
    }

    fn map_video_pos(&mut self, f: impl Fn(f64) -> f64) {
        if self.kind() != ObjectKind::Video {
            return;
        }
        let Some(src) = self.source_mut() else { return };
        match src.get_mut("再生位置") {
            Some(Value::Track(t)) => {
                t.start = f(t.start);
                t.end = f(t.end);
                t.mids.iter_mut().for_each(|m| *m = f(*m));
            }
            Some(v) => {
                if let Some(x) = v.as_f64() {
                    *v = Value::Track(Track::fixed(f(x)));
                }
            }
            None => {}
        }
    }

    /// フレームレートを変えたときに、同じ時刻になるようフレーム位置を `ratio` 倍する
    /// (新しい fps / 元の fps)。シーンの再生位置(フレーム)と移動の「設定」(フレーム数)も合わせる。
    /// 縮めて長さが 0 になったら false(呼び出し側で捨てる)
    pub fn rescale(&mut self, ratio: f64) -> bool {
        let f = |x: Frame| (x as f64 * ratio).round().max(0.0) as Frame;
        let start = f(self.start);
        let end_excl = f(self.end + 1);
        if end_excl <= start {
            return false;
        }
        let old = std::mem::take(&mut self.midpoints);
        self.start = start;
        self.end = end_excl - 1;
        // 中間点: 範囲外・重なったものは値ごと消す(後ろから見て、残す番号を決める)
        let mut keep = Vec::new();
        let mut last = start;
        for (i, m) in old.iter().enumerate() {
            let nm = f(*m);
            if nm > last && nm <= self.end {
                keep.push((i, nm));
                last = nm;
            }
        }
        let n_old = old.len();
        for t in self.tracks_mut() {
            if t.mids.len() == n_old {
                t.mids = keep.iter().map(|(i, _)| t.mids[*i]).collect();
            }
            if let Some(s) = t.setting.as_mut() {
                *s = ((*s as f64) * ratio).round().max(1.0) as i64;
            }
        }
        self.midpoints = keep.into_iter().map(|(_, m)| m).collect();
        self.normalize_tracks();
        if self.kind() == ObjectKind::Scene
            && let Some(src) = self.source_mut()
            && let Some(Value::Track(t)) = src.get("再生位置").cloned()
            && t.motion == Motion::Fixed
        {
            src.set("再生位置", Value::Track(Track::fixed(((t.start - 1.0) * ratio).round() + 1.0)));
        }
        true
    }

    /// シーンオブジェクトが映すシーンの番号を `map`(元 → 新)で付け替える
    pub fn remap_scene(&mut self, map: &std::collections::BTreeMap<u32, u32>) {
        if !matches!(self.kind(), ObjectKind::Scene | ObjectKind::SceneAudio) {
            return;
        }
        let Some(src) = self.source_mut() else { return };
        let Some(old) = src.get("scene").and_then(Value::as_f64) else { return };
        if let Some(&new) = map.get(&(old.max(0.0) as u32)) {
            let v = match src.get("scene") {
                Some(Value::Track(_)) => Value::Track(Track::fixed(new as f64)),
                _ => Value::Int(new as i64),
            };
            src.set("scene", v);
        }
    }
}

/// 境界 `[b0, b1, …, bn]` に対し、フレーム `f` が属する区間と区間内の進行度を返す。
/// 区間 i は `b[i] ..= b[i+1] - 1` で、最終フレームで進行度 1.0 になる(AviUtl と同じ)。
pub fn segment_of(bounds: &[Frame], f: f64) -> (usize, f64) {
    let segs = bounds.len().saturating_sub(1).max(1);
    let mut i = 0;
    while i + 1 < segs && f >= bounds[i + 1] as f64 {
        i += 1;
    }
    let (a, b) = (bounds[i] as f64, bounds.get(i + 1).map_or(bounds[i] as f64 + 1.0, |&b| b as f64) - 1.0);
    let t = if b > a { ((f - a) / (b - a)).clamp(0.0, 1.0) } else { 0.0 };
    (i, t)
}

#[cfg(test)]
mod tests {
    #[test]
    fn toggle_extended_draw_keeps_values() {
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 29);
        o.add_midpoint(10);
        let mut t = crate::Track::new(5.0, 50.0, crate::Motion::Linear);
        t.mids = vec![20.0];
        o.filters.last_mut().unwrap().set("回転", Value::Track(t.clone()));
        o.filters.last_mut().unwrap().set("X", Value::Track(crate::Track::fixed(12.0)));
        assert!(o.toggle_extended_draw());
        let d = o.filters.last().unwrap();
        assert_eq!(d.name, registry::EXTENDED_DRAW);
        assert_eq!(d.get("Z軸回転"), Some(&Value::Track(t.clone())));
        // 中間点の数に合わせて正規化されている
        assert!(matches!(d.get("X"), Some(Value::Track(x)) if x.start == 12.0 && x.mids == [12.0]));
        assert!(o.toggle_extended_draw());
        assert_eq!(o.filters.last().unwrap().get("回転"), Some(&Value::Track(t)));
        let mut a = TimelineObject::new(ObjectKind::Audio, 0, 0, 9);
        assert!(!a.toggle_extended_draw());
    }

    use super::*;

    fn x_track(o: &TimelineObject) -> Track {
        match o.filters.last().unwrap().get("X") {
            Some(Value::Track(t)) => t.clone(),
            _ => panic!(),
        }
    }

    #[test]
    fn split_keeps_motion_continuous() {
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 100);
        let draw = o.filters.last_mut().unwrap();
        draw.set("X", Value::Track(Track::new(0.0, 100.0, Motion::Linear)));

        let (l, r) = o.split_at(50).unwrap();
        assert_eq!((l.start, l.end, r.start, r.end), (0, 49, 50, 100));
        let (lx, rx) = (x_track(&l), x_track(&r));
        assert_eq!(lx.start, 0.0);
        assert!((lx.end - 49.0).abs() < 1e-9);
        assert!((rx.start - 50.0).abs() < 1e-9);
        assert_eq!(rx.end, 100.0);
        assert!(o.split_at(0).is_none());
    }

    #[test]
    fn midpoints() {
        // 0〜100 フレームで X: 0 → 100、50 フレーム目に中間点を追加して 50 → -50 に変える
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 100);
        o.filters.last_mut().unwrap().set("X", Value::Track(Track::new(0.0, 100.0, Motion::Linear)));
        o.normalize_tracks();
        assert!(o.add_midpoint(50));
        assert_eq!(o.boundaries(), vec![0, 50, 101]);
        // 追加しただけでは値は変わらない
        let x = |o: &TimelineObject, f: f64| o.number(o.filters.last().unwrap(), "X", f).unwrap();
        assert!((x(&o, 50.0) - 50.0).abs() < 1.5);
        if let Some(Value::Track(t)) = o.filters.last_mut().unwrap().get_mut("X") {
            *t.point_mut(1) = -50.0;
        }
        assert_eq!(x(&o, 0.0), 0.0);
        assert_eq!(x(&o, 49.0), -50.0); // 区間 0 の最終フレーム
        assert_eq!(x(&o, 50.0), -50.0); // 区間 1 の先頭
        assert_eq!(x(&o, 100.0), 100.0);

        // 平行移動・中間点の移動
        o.move_to(10);
        assert_eq!(o.midpoints, vec![60]);
        assert!(!o.move_midpoint(0, 10));
        assert!(o.move_midpoint(0, 70));

        // 中間点をまたいで分割
        let (l, r) = o.split_at(90).unwrap();
        assert_eq!((l.midpoints.clone(), r.midpoints.clone()), (vec![70], vec![]));
        assert_eq!(x_track(&l).mids.len(), 1);
        assert_eq!(x_track(&r).mids.len(), 0);
        assert_eq!(x(&r, 110.0), 100.0);

        // 範囲を縮めると範囲外の中間点は消える
        o.set_range(80, 110);
        assert!(o.midpoints.is_empty());
        assert!(x_track(&o).mids.is_empty());
        o.remove_midpoint(0);
    }

    #[test]
    fn segment_boundaries() {
        assert_eq!(segment_of(&[0, 11], 10.0), (0, 1.0));
        assert_eq!(segment_of(&[0, 5, 11], 5.0), (1, 0.0));
        assert_eq!(segment_of(&[0, 5, 11], 4.0), (0, 1.0));
        assert_eq!(segment_of(&[3, 4], 3.0), (0, 0.0));
    }

    #[test]
    fn kinds() {
        let o = TimelineObject::new(ObjectKind::Audio, 0, 0, 10);
        assert!(o.audio);
        assert_eq!(o.kind(), ObjectKind::Audio);
        assert_eq!(o.output().unwrap().name, "標準再生");
    }
}
