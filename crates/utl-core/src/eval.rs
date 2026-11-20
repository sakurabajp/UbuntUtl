//! 指定フレームにおける各オブジェクトの状態を評価する。
//! 描画エンジン(現状は GUI の簡易プレビュー、将来は wgpu コンポジタ)はこの結果だけを使う。

use crate::geom::{Camera, Mat4};
use crate::object::{ObjectKind, TimelineObject};
use crate::project::{Project, SceneView};
use crate::registry;
use crate::time::Frame;

/// 標準描画 / 拡張描画の評価結果
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    /// 拡大率(1.0 = 100%)
    pub scale: f64,
    /// 不透明度(1.0 = 不透明)。`.exo` の「透明度」の逆
    pub opacity: f64,
    /// Z 軸回転(度。標準描画の「回転」)
    pub rotation: f64,
    /// X 軸・Y 軸回転(度。拡張描画のみ)
    pub rx: f64,
    pub ry: f64,
    /// 縦横比(-1〜1。正なら横、負なら縦を縮める。拡張描画のみ)
    pub aspect: f64,
    /// 回転の中心(拡張描画のみ)
    pub center: [f64; 3],
    /// 裏面を表示しない(拡張描画のみ)
    pub cull_back: bool,
    pub blend: i64,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            scale: 1.0,
            opacity: 1.0,
            rotation: 0.0,
            rx: 0.0,
            ry: 0.0,
            aspect: 0.0,
            center: [0.0; 3],
            cull_back: false,
            blend: 0,
        }
    }
}

impl Transform {
    /// オブジェクトの座標(画像の基準点が原点)→ シーンの座標
    pub fn matrix(&self) -> Mat4 {
        let a = self.aspect.clamp(-1.0, 1.0);
        let (sx, sy) = (self.scale * (1.0 - a.max(0.0)), self.scale * (1.0 + a.min(0.0)));
        let [cx, cy, cz] = self.center;
        Mat4::translate(self.x, self.y, self.z)
            * Mat4::rotate(self.rx, self.ry, self.rotation)
            * Mat4::scale(sx, sy, self.scale)
            * Mat4::translate(-cx, -cy, -cz)
    }
}

#[derive(Clone, Debug)]
pub struct VisibleObject<'a> {
    pub object: &'a TimelineObject,
    /// 評価したフレーム(タイムライン上の絶対位置)
    pub frame: Frame,
    /// オブジェクト先頭からのフレーム数
    pub local_frame: Frame,
    /// 進行度(0.0〜1.0)
    pub progress: f64,
    pub transform: Transform,
    /// オブジェクトの座標 → シーンの座標(グループ制御を含む)= `group` × `own.matrix()`
    pub world: Mat4,
    /// オブジェクト自身の変換(グループ制御を掛ける前)と、グループ制御の行列(文字毎に個別オブジェクト用)
    pub own: Transform,
    pub group: Mat4,
    /// このオブジェクトを写すカメラ(カメラ制御の対象でなければ既定のカメラ)
    pub camera: Camera,
}

pub fn transform_at(obj: &TimelineObject, frame: Frame) -> Transform {
    let Some(draw) =
        obj.filters.iter().rev().find(|f| f.name == registry::STANDARD_DRAW || f.name == registry::EXTENDED_DRAW)
    else {
        return Transform::default();
    };
    let n = |key: &str, default: f64| obj.number(draw, key, frame as f64).unwrap_or(default);
    let mut t = Transform {
        x: n("X", 0.0),
        y: n("Y", 0.0),
        z: n("Z", 0.0),
        scale: n("拡大率", 100.0) / 100.0,
        opacity: (1.0 - n("透明度", 0.0) / 100.0).clamp(0.0, 1.0),
        rotation: n("回転", 0.0),
        blend: n("blend", 0.0) as i64,
        ..Transform::default()
    };
    if draw.name == registry::EXTENDED_DRAW {
        t.rotation = n("Z軸回転", 0.0);
        t.rx = n("X軸回転", 0.0);
        t.ry = n("Y軸回転", 0.0);
        t.aspect = n("縦横比", 0.0) / 100.0;
        t.center = [n("中心X", 0.0), n("中心Y", 0.0), n("中心Z", 0.0)];
        t.cull_back = matches!(draw.get("裏面を表示しない"), Some(crate::Value::Bool(true)));
    }
    t
}

/// 時間制御 `tc` が、オブジェクト `o` に効くか(下のレイヤーで、対象レイヤー数の範囲。0 なら下の全て)
fn time_control_targets(tc: &TimelineObject, o: &TimelineObject) -> bool {
    let count = tc.source().and_then(|s| s.get("対象レイヤー数")).and_then(crate::Value::as_f64).unwrap_or(0.0) as u32;
    tc.layer < o.layer && (count == 0 || o.layer <= tc.layer + count)
}

/// 時間制御 `tc` の下のレイヤーを描くフレーム。「位置」はこの制御の先頭を 1 とするフレーム番号。
/// 繰り返しは「位置」の動きを制御の長さの中で何回くり返すか、コマ落ちは何フレームごとに絵を変えるか
pub fn time_control_frame(tc: &TimelineObject, frame: Frame) -> Frame {
    let Some(src) = tc.source() else { return frame };
    let n = |key: &str, d: f64, at: f64| tc.number(src, key, at).unwrap_or(d);
    let len = (tc.end - tc.start + 1) as f64;
    let elapsed = (frame.saturating_sub(tc.start)) as f64;
    let repeat = n("繰り返し", 1.0, frame as f64).max(1.0).round();
    let at = tc.start as f64 + (elapsed * repeat) % len;
    let mut pos = n("位置", elapsed + 1.0, at);
    let drop = n("コマ落ち", 1.0, frame as f64).max(1.0).round();
    if drop > 1.0 {
        pos = ((pos - 1.0) / drop).floor() * drop + 1.0;
    }
    (tc.start as f64 + pos - 1.0).round().max(0.0) as Frame
}

/// グループ制御の座標変換(グループの座標 → 外側の座標)
fn group_matrix(gc: &TimelineObject, frame: Frame) -> Mat4 {
    let Some(src) = gc.source() else { return Mat4::IDENTITY };
    let n = |key: &str, d: f64| gc.number(src, key, frame as f64).unwrap_or(d);
    let s = n("拡大率", 100.0) / 100.0;
    Mat4::translate(n("X", 0.0), n("Y", 0.0), n("Z", 0.0))
        * Mat4::rotate(n("X軸回転", 0.0), n("Y軸回転", 0.0), n("Z軸回転", 0.0))
        * Mat4::scale(s, s, s)
}

/// カメラ制御のカメラ。`target_of(レイヤー)` は目標レイヤーのオブジェクトの位置
fn camera_of(cam: &TimelineObject, frame: Frame, height: f64, target_of: impl Fn(u32) -> Option<[f64; 3]>) -> Camera {
    let Some(src) = cam.source() else { return Camera::default() };
    let n = |key: &str, d: f64| cam.number(src, key, frame as f64).unwrap_or(d);
    let mut target = [n("目標X", 0.0), n("目標Y", 0.0), n("目標Z", 0.0)];
    let layer = src.get("目標ﾚｲﾔ").and_then(crate::Value::as_f64).unwrap_or(0.0) as u32;
    if layer > 0
        && let Some(p) = target_of(layer - 1)
    {
        target = [p[0] + target[0], p[1] + target[1], p[2] + target[2]];
    }
    Camera {
        eye: [n("X", 0.0), n("Y", 0.0), n("Z", crate::geom::DEFAULT_CAMERA_Z)],
        target,
        roll: n("傾き", 0.0),
        focal: Camera::focal_for_fov(n("視野角", 0.0), height),
    }
}

/// 0〜1 の決定的な擬似乱数(同じ入力なら同じ値。再生・出力で揺れ方が変わらない)
fn hash01(a: u64, b: u64, c: u64) -> f64 {
    let mut x = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ c.wrapping_mul(0x1656_67B1_9E37_79F9);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

/// 「振動」フィルタによる位置のずれ(周期ごとに変わる)
pub fn vibration_offset(obj: &TimelineObject, frame: Frame) -> (f64, f64, f64) {
    vibration_offset_salted(obj, frame, 0)
}

/// [`vibration_offset`] の、`salt` ごとに違う揺れ方をする版(文字毎に個別オブジェクトの各文字用)
pub fn vibration_offset_salted(obj: &TimelineObject, frame: Frame, salt: u64) -> (f64, f64, f64) {
    let mut off = (0.0, 0.0, 0.0);
    for (fi, f) in obj.filters.iter().enumerate() {
        if f.name != "振動" {
            continue;
        }
        let n = |key: &str, d: f64| obj.number(f, key, frame as f64).unwrap_or(d);
        let period = n("周期", 1.0).max(1.0) as u64;
        let random_strength = !matches!(f.get("ランダムに強さを変える"), Some(crate::Value::Bool(false)));
        // オブジェクトの位置と何番目のフィルタかを種にする(ID は保存されないので使わない)
        let seed = obj.start.wrapping_mul(131) ^ (u64::from(obj.layer) << 32) ^ fi as u64 ^ salt.wrapping_mul(0x2545_F491_4F6C_DD1D);
        let step = frame.saturating_sub(obj.start) / period;
        let amount = |axis: u64, amp: f64| {
            let r = hash01(seed, step, axis) * 2.0 - 1.0;
            if random_strength { r * amp } else { r.signum() * amp }
        };
        off.0 += amount(0, n("X", 10.0));
        off.1 += amount(1, n("Y", 10.0));
        off.2 += amount(2, n("Z", 0.0));
    }
    off
}

/// グループ制御の変換を `t` に適用する(位置・拡大率は回転してから平行移動。Z 軸回転のみ 2D で反映)
fn apply_group(gc: &TimelineObject, frame: Frame, t: Transform) -> Transform {
    let Some(src) = gc.source() else { return t };
    let n = |key: &str, d: f64| gc.number(src, key, frame as f64).unwrap_or(d);
    let (gx, gy, gz) = (n("X", 0.0), n("Y", 0.0), n("Z", 0.0));
    let gs = n("拡大率", 100.0) / 100.0;
    let grot = n("Z軸回転", 0.0);
    let (sin, cos) = grot.to_radians().sin_cos();
    let (x, y) = (t.x * gs, t.y * gs);
    Transform {
        x: gx + x * cos - y * sin,
        y: gy + x * sin + y * cos,
        z: gz + t.z * gs,
        scale: t.scale * gs,
        rotation: t.rotation + grot,
        ..t
    }
}

/// オブジェクト `o` に効くグループ制御(外側 = 上のレイヤーから順)
fn groups_for<'a>(controls: &[&'a TimelineObject], o: &TimelineObject) -> Vec<&'a TimelineObject> {
    let mut v: Vec<&TimelineObject> = controls
        .iter()
        .copied()
        .filter(|g| {
            let Some(src) = g.source() else { return false };
            if g.layer >= o.layer {
                return false;
            }
            let same_group_only = matches!(src.get("同じグループのオブジェクトを対象にする"), Some(crate::Value::Bool(true)));
            if same_group_only && (g.group.is_none() || g.group != o.group) {
                return false;
            }
            // 対象レイヤー数: 0 なら下の全レイヤー
            let count = src.get("対象レイヤー数").and_then(crate::Value::as_f64).unwrap_or(0.0) as u32;
            count == 0 || o.layer <= g.layer + count
        })
        .collect();
    v.sort_by_key(|g| g.layer);
    // 「上位グループ制御の影響を受ける」が無効なものより外側は効かない
    if let Some(i) = v.iter().rposition(|g| {
        matches!(g.source().and_then(|s| s.get("上位グループ制御の影響を受ける")), Some(crate::Value::Bool(false)))
    }) {
        v.drain(..i);
    }
    v
}

/// `frame` に存在する映像オブジェクトを、描画順(下のレイヤーが先)で返す。
/// AviUtl と同様、レイヤー番号が大きいほど手前に描画される。
/// グループ制御・カメラ制御は描画せず、座標変換とカメラに反映する
pub fn visible_objects(project: &Project, frame: Frame) -> Vec<VisibleObject<'_>> {
    visible_objects_in(&project.current_view(), frame)
}

/// [`visible_objects`] の、任意のシーン版
pub fn visible_objects_in<'a>(scene: &SceneView<'a>, frame: Frame) -> Vec<VisibleObject<'a>> {
    let active = |o: &&TimelineObject| o.contains(frame) && !scene.is_hidden(o.layer);
    let controls: Vec<&TimelineObject> =
        scene.objects.iter().filter(active).filter(|o| o.kind() == ObjectKind::GroupControl).collect();
    let time_controls: Vec<&TimelineObject> =
        scene.objects.iter().filter(active).filter(|o| o.kind() == ObjectKind::TimeControl).collect();
    let mut v: Vec<_> = scene
        .objects
        .iter()
        .filter(|o| !o.audio && !o.kind().is_control() && !scene.is_hidden(o.layer))
        .filter_map(|o| {
            // 時間制御の下のレイヤーは、その時間制御が示すフレームで描く
            let frame = time_controls
                .iter()
                .filter(|tc| time_control_targets(tc, o))
                .max_by_key(|tc| tc.layer)
                .map_or(frame, |tc| time_control_frame(tc, frame));
            o.contains(frame).then_some((o, frame))
        })
        .map(|(o, frame)| {
            let mut own = transform_at(o, frame);
            let (vx, vy, vz) = vibration_offset(o, frame);
            own.x += vx;
            own.y += vy;
            own.z += vz;
            let groups = groups_for(&controls, o);
            // 外側(上のレイヤー)のグループ制御から順に掛ける
            let group = groups.iter().fold(Mat4::IDENTITY, |m, g| m * group_matrix(g, frame));
            let world = group * own.matrix();
            // 平面上の値(位置・拡大率・回転)は内側から順に適用する
            let mut transform = own;
            for g in groups.iter().rev() {
                transform = apply_group(g, frame, transform);
            }
            VisibleObject {
                object: o,
                frame,
                local_frame: frame - o.start,
                progress: o.progress(frame),
                transform,
                world,
                own,
                group,
                camera: Camera::default(),
            }
        })
        .collect();
    v.sort_by_key(|vo| vo.object.layer);

    // カメラ制御: いちばん上のものが、それより下の「カメラ制御の対象」のオブジェクトを写す
    let camera_obj = scene.objects.iter().filter(active).filter(|o| o.kind() == ObjectKind::Camera).min_by_key(|o| o.layer);
    if let Some(cam) = camera_obj {
        let height = f64::from(scene.height);
        let camera = camera_of(cam, frame, height, |layer| {
            v.iter().find(|x| x.object.layer == layer).map(|x| x.world.point([0.0; 3]))
        });
        for x in v.iter_mut().filter(|x| x.object.camera && x.object.layer > cam.layer) {
            x.camera = camera;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ObjectKind, ProjectSettings, Track, Value};

    fn obj(p: &mut Project, kind: ObjectKind, layer: u32, set: &[(&str, Value)]) -> crate::ObjectId {
        let mut o = TimelineObject::new(kind, layer, 0, 9);
        let f = if kind == ObjectKind::GroupControl { o.source_mut().unwrap() } else { o.filters.last_mut().unwrap() };
        for (k, v) in set {
            f.set(k, v.clone());
        }
        p.add(o)
    }

    #[test]
    fn group_control() {
        let t = |v: f64| Value::Track(Track::fixed(v));
        let mut p = Project::new(ProjectSettings::default());
        obj(&mut p, ObjectKind::GroupControl, 0, &[("X", t(100.0)), ("拡大率", t(200.0)), ("Z軸回転", t(90.0)), ("対象レイヤー数", Value::Int(1))]);
        let a = obj(&mut p, ObjectKind::Shape, 1, &[("X", t(10.0))]);
        let b = obj(&mut p, ObjectKind::Shape, 3, &[("X", t(10.0))]);
        let v = visible_objects(&p, 0);
        assert_eq!(v.len(), 2, "グループ制御自体は描画しない");
        let ta = v.iter().find(|x| x.object.id == a).unwrap().transform;
        assert!((ta.x - 100.0).abs() < 1e-9 && (ta.y - 20.0).abs() < 1e-9, "{ta:?}");
        assert_eq!((ta.scale, ta.rotation), (2.0, 90.0));
        // 対象レイヤー数 1 なので、レイヤー 3 には効かない
        let tb = v.iter().find(|x| x.object.id == b).unwrap().transform;
        assert_eq!((tb.x, tb.scale), (10.0, 1.0));

        // 入れ子: 外側(レイヤー 0)と内側(レイヤー 2, X=+5)。レイヤー 3 には内側 → 外側の順で効く
        let mut p = Project::new(ProjectSettings::default());
        obj(&mut p, ObjectKind::GroupControl, 0, &[("X", t(100.0))]);
        obj(&mut p, ObjectKind::GroupControl, 2, &[("拡大率", t(50.0))]);
        obj(&mut p, ObjectKind::Shape, 3, &[("X", t(10.0))]);
        let t3 = visible_objects(&p, 0)[0].transform;
        assert_eq!((t3.x, t3.scale), (105.0, 0.5));
    }

    #[test]
    fn world_matrix_and_camera() {
        let t = |v: f64| Value::Track(Track::fixed(v));
        let mut p = Project::new(ProjectSettings { width: 640, height: 480, ..Default::default() });
        // グループ制御の Y 軸回転 90 度で、X=100 の位置は奥行き方向へ回る
        obj(&mut p, ObjectKind::GroupControl, 0, &[("Y軸回転", t(90.0))]);
        obj(&mut p, ObjectKind::Shape, 1, &[("X", t(100.0))]);
        let v = visible_objects(&p, 0);
        let c = v[0].world.point([0.0; 3]);
        assert!(c[0].abs() < 1e-9 && (c[2] + 100.0).abs() < 1e-9, "{c:?}");
        assert_eq!(v[0].camera, Camera::default());

        // 拡張描画: 拡大率・縦横比・中心
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 9);
        *o.filters.last_mut().unwrap() = crate::Filter::new(registry::EXTENDED_DRAW).unwrap();
        let d = o.filters.last_mut().unwrap();
        d.set("拡大率", t(200.0));
        d.set("縦横比", t(50.0));
        d.set("中心X", t(10.0));
        let tr = transform_at(&o, 0);
        assert_eq!(tr.matrix().point([10.0, 10.0, 0.0]), [0.0, 20.0, 0.0]);
        assert_eq!(tr.matrix().point([20.0, 0.0, 0.0]), [10.0, 0.0, 0.0]);

        // カメラ制御: 対象のオブジェクトだけ、カメラより下のレイヤーだけに効く
        let mut p = Project::new(ProjectSettings::default());
        obj(&mut p, ObjectKind::Shape, 0, &[]);
        obj(&mut p, ObjectKind::Camera, 1, &[("Z", t(-2048.0)), ("目標ﾚｲﾔ", Value::Int(4))]);
        let mut a = TimelineObject::new(ObjectKind::Shape, 2, 0, 9);
        a.camera = true;
        let a = p.add(a);
        obj(&mut p, ObjectKind::Shape, 3, &[]);
        let mut b = TimelineObject::new(ObjectKind::Shape, 3, 20, 29);
        b.camera = true;
        p.add(b);
        let mut top = TimelineObject::new(ObjectKind::Shape, 0, 20, 29);
        top.camera = true;
        p.add(top);
        let v = visible_objects(&p, 0);
        assert_eq!(v.len(), 3, "カメラ制御自体は描画しない");
        let cam = v.iter().find(|x| x.object.id == a).unwrap().camera;
        assert_eq!(cam.eye[2], -2048.0);
        // 目標レイヤー 4(レイヤー 3 のオブジェクト)の位置 = 原点
        assert_eq!(cam.target, [0.0; 3]);
        assert!(v.iter().filter(|x| x.object.id != a).all(|x| x.camera == Camera::default()));
    }

    #[test]
    fn time_control() {
        let t = |v: f64| Value::Track(Track::fixed(v));
        let mut p = Project::new(ProjectSettings::default());
        // レイヤー 1: 0〜99 で X が 0 → 99 と動く図形。レイヤー 0: 20〜39 の時間制御
        let mut shape = TimelineObject::new(ObjectKind::Shape, 1, 0, 99);
        shape.filters.last_mut().unwrap().set("X", Value::Track(Track::new(0.0, 99.0, crate::Motion::Linear)));
        let s = p.add(shape);
        let tc = TimelineObject::new(ObjectKind::TimeControl, 0, 20, 39);
        // 既定は「1 → 長さ」なので、そのままの速さ
        assert_eq!(time_control_frame(&tc, 25), 25);
        let tcid = p.add(tc);
        let x_at = |p: &Project, f: Frame| visible_objects(p, f).iter().find(|v| v.object.id == s).map(|v| v.transform.x);
        assert_eq!(x_at(&p, 25), Some(25.0));
        // 位置を 5 に固定すると、制御の間は 24 フレーム目(20 + 5 - 1)で止まる
        p.get_mut(tcid).unwrap().source_mut().unwrap().set("位置", t(5.0));
        assert_eq!(x_at(&p, 30), Some(24.0));
        assert_eq!(x_at(&p, 45), Some(45.0), "制御の外は元のまま");
        // 逆再生: 位置 20 → 1
        p.get_mut(tcid).unwrap().source_mut().unwrap().set("位置", Value::Track(Track::new(20.0, 1.0, crate::Motion::Linear)));
        assert_eq!(x_at(&p, 20), Some(39.0));
        assert_eq!(x_at(&p, 39), Some(20.0));
        // 繰り返し 2 回: 1 → 20 を 10 フレームで 2 周
        let src = p.get_mut(tcid).unwrap().source_mut().unwrap();
        src.set("位置", Value::Track(Track::new(1.0, 20.0, crate::Motion::Linear)));
        src.set("繰り返し", t(2.0));
        assert_eq!(x_at(&p, 20), Some(20.0));
        assert_eq!(x_at(&p, 30), Some(20.0), "2 周目の先頭");
        // コマ落ち 4: 4 フレームごとに絵が変わる
        let src = p.get_mut(tcid).unwrap().source_mut().unwrap();
        src.set("繰り返し", t(1.0));
        src.set("コマ落ち", t(4.0));
        assert_eq!(x_at(&p, 22), Some(20.0));
        assert_eq!(x_at(&p, 25), Some(24.0));
        // 時間制御の外のフレームに対応する場合、範囲外のオブジェクトは描かない
        let mut q = Project::new(ProjectSettings::default());
        q.add(TimelineObject::new(ObjectKind::Shape, 1, 50, 60));
        let mut tc = TimelineObject::new(ObjectKind::TimeControl, 0, 0, 9);
        tc.source_mut().unwrap().set("位置", t(100.0));
        q.add(tc);
        assert!(visible_objects(&q, 5).is_empty());
    }

    #[test]
    fn vibration_differs_per_salt() {
        let mut o = TimelineObject::new(ObjectKind::Text, 0, 0, 9);
        let mut f = crate::Filter::new("振動").unwrap();
        f.set("Y", Value::Track(Track::fixed(30.0)));
        o.add_effect(f);
        let ys: Vec<f64> = (0..6).map(|salt| vibration_offset_salted(&o, 0, salt).1).collect();
        assert_eq!(ys[0], vibration_offset(&o, 0).1);
        assert!(ys.iter().all(|y| y.abs() <= 30.0));
        let distinct = ys.iter().map(|y| (y * 1000.0).round() as i64).collect::<std::collections::BTreeSet<_>>().len();
        assert_eq!(distinct, 6);
    }

    #[test]
    fn vibration() {
        let mut p = Project::new(ProjectSettings::default());
        let mut o = TimelineObject::new(ObjectKind::Shape, 0, 0, 99);
        let mut f = crate::Filter::new("振動").unwrap();
        f.set("周期", Value::Track(Track::fixed(5.0)));
        o.add_effect(f);
        p.add(o);
        let o = &p.objects()[0];
        // 範囲内に収まり、周期の間は同じ、周期が変わると変わる(決定的)
        let a = vibration_offset(o, 0);
        assert!(a.0.abs() <= 10.0 && a.1.abs() <= 10.0 && a.2 == 0.0);
        assert_eq!(vibration_offset(o, 4), a);
        assert_ne!(vibration_offset(o, 5), a);
        assert_eq!(vibration_offset(o, 5), vibration_offset(o, 5));
    }
}
