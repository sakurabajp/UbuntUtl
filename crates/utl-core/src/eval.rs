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
}
