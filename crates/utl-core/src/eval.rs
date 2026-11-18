//! 指定フレームにおける各オブジェクトの状態を評価する。
//! 描画エンジン(現状は GUI の簡易プレビュー、将来は wgpu コンポジタ)はこの結果だけを使う。

use crate::object::{ObjectKind, TimelineObject};
use crate::project::Project;
use crate::registry;
use crate::time::Frame;

/// 標準描画の評価結果
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    /// 拡大率(1.0 = 100%)
    pub scale: f64,
    /// 不透明度(1.0 = 不透明)。`.exo` の「透明度」の逆
    pub opacity: f64,
    /// 回転(度)
    pub rotation: f64,
    pub blend: i64,
}

impl Default for Transform {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, z: 0.0, scale: 1.0, opacity: 1.0, rotation: 0.0, blend: 0 }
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
}

pub fn transform_at(obj: &TimelineObject, frame: Frame) -> Transform {
    let Some(draw) = obj.filters.iter().rev().find(|f| f.name == registry::STANDARD_DRAW) else {
        return Transform::default();
    };
    let n = |key: &str, default: f64| obj.number(draw, key, frame as f64).unwrap_or(default);
    Transform {
        x: n("X", 0.0),
        y: n("Y", 0.0),
        z: n("Z", 0.0),
        scale: n("拡大率", 100.0) / 100.0,
        opacity: (1.0 - n("透明度", 0.0) / 100.0).clamp(0.0, 1.0),
        rotation: n("回転", 0.0),
        blend: n("blend", 0.0) as i64,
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
    let mut off = (0.0, 0.0, 0.0);
    for (fi, f) in obj.filters.iter().enumerate() {
        if f.name != "振動" {
            continue;
        }
        let n = |key: &str, d: f64| obj.number(f, key, frame as f64).unwrap_or(d);
        let period = n("周期", 1.0).max(1.0) as u64;
        let random_strength = !matches!(f.get("ランダムに強さを変える"), Some(crate::Value::Bool(false)));
        // オブジェクトの位置と何番目のフィルタかを種にする(ID は保存されないので使わない)
        let seed = obj.start.wrapping_mul(131) ^ (u64::from(obj.layer) << 32) ^ fi as u64;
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
/// AviUtl と同様、レイヤー番号が大きいほど手前に描画される。グループ制御は描画せず、変換に反映する
pub fn visible_objects(project: &Project, frame: Frame) -> Vec<VisibleObject<'_>> {
    let active = |o: &&TimelineObject| o.contains(frame) && !project.is_hidden(o.layer);
    let controls: Vec<&TimelineObject> =
        project.objects().iter().filter(active).filter(|o| o.kind() == ObjectKind::GroupControl).collect();
    let mut v: Vec<_> = project
        .objects()
        .iter()
        .filter(active)
        .filter(|o| !o.audio && o.kind() != ObjectKind::GroupControl)
        .map(|o| {
            // 内側(下のレイヤー)のグループ制御から順に適用する
            let mut transform = transform_at(o, frame);
            let (vx, vy, vz) = vibration_offset(o, frame);
            transform.x += vx;
            transform.y += vy;
            transform.z += vz;
            for g in groups_for(&controls, o).iter().rev() {
                transform = apply_group(g, frame, transform);
            }
            VisibleObject { object: o, frame, local_frame: frame - o.start, progress: o.progress(frame), transform }
        })
        .collect();
    v.sort_by_key(|vo| vo.object.layer);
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
