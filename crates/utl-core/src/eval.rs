//! 指定フレームにおける各オブジェクトの状態を評価する。
//! 描画エンジン(現状は GUI の簡易プレビュー、将来は wgpu コンポジタ)はこの結果だけを使う。

use crate::object::TimelineObject;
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

/// `frame` に存在する映像オブジェクトを、描画順(下のレイヤーが先)で返す。
/// AviUtl と同様、レイヤー番号が大きいほど手前に描画される。
pub fn visible_objects(project: &Project, frame: Frame) -> Vec<VisibleObject<'_>> {
    let mut v: Vec<_> = project
        .objects()
        .iter()
        .filter(|o| !o.audio && o.contains(frame) && !project.is_hidden(o.layer))
        .map(|o| VisibleObject {
            object: o,
            frame,
            local_frame: frame - o.start,
            progress: o.progress(frame),
            transform: transform_at(o, frame),
        })
        .collect();
    v.sort_by_key(|vo| vo.object.layer);
    v
}
