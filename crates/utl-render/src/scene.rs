//! プロジェクトの 1 フレームを描画リストに変換する。

use crate::raster::{render_shape, RasterImage, ShapeStyle, TextStyle};
use crate::{Blend, Compositor, DrawItem, DrawUniform, Effect};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use utl_core::eval::{visible_objects_in, VisibleObject};
use utl_core::registry::FilterRole;
use utl_core::geom::clip_to_screen;
use utl_core::{Color, Frame, Mat4, ObjectId, ObjectKind, Project, SceneView, Value};
use utl_media::FrameServer;

/// 合成結果の付帯情報(プレビューの表示用)
#[derive(Clone, Debug, Default)]
pub struct RenderReport {
    /// 描いたオブジェクトの四隅(キャンバス座標)。選択枠の表示に使う
    pub bounds: Vec<(ObjectId, [[f32; 2]; 4])>,
    /// デコード待ちのフレームがある(届いたら再描画が必要)
    pub waiting: bool,
    /// 読み込めなかったファイルなど
    pub errors: Vec<String>,
}

fn hash_of(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn src_value<'a>(v: &'a VisibleObject, key: &str) -> Option<&'a Value> {
    v.object.source().and_then(|f| f.get(key))
}

fn num(v: &VisibleObject, key: &str, default: f64) -> f64 {
    v.object.source().and_then(|f| v.object.number(f, key, v.frame as f64)).unwrap_or(default)
}

fn flag(v: &VisibleObject, key: &str) -> bool {
    matches!(src_value(v, key), Some(Value::Bool(true)))
}

fn color(v: &VisibleObject, key: &str, default: Color) -> Color {
    match src_value(v, key) {
        Some(Value::Color(c)) => *c,
        _ => default,
    }
}

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// オブジェクトのフィルタ効果を、現在フレームの値で評価する(効果の無いものは省く)
fn effects_of(v: &VisibleObject) -> Vec<Effect> {
    let mut out = Vec::new();
    for f in &v.object.filters {
        if f.def().map(|d| d.role) != Some(FilterRole::Effect) {
            continue;
        }
        let n = |key: &str, default: f64| v.object.number(f, key, v.frame as f64).unwrap_or(default) as f32;
        let flag = |key: &str| matches!(f.get(key), Some(Value::Bool(true)));
        match f.name.as_str() {
            "色調補正" => {
                let e = Effect::Color {
                    bright: n("明るさ", 100.0) / 100.0,
                    contrast: n("ﾗｲﾄｺﾝﾄﾗｽﾄ", 100.0) / 100.0,
                    hue: n("色相", 0.0),
                    luminance: n("輝度", 100.0) / 100.0,
                    saturation: n("彩度", 100.0) / 100.0,
                    saturate: flag("飽和する"),
                };
                let identity = Effect::Color { bright: 1.0, contrast: 1.0, hue: 0.0, luminance: 1.0, saturation: 1.0, saturate: false };
                if e != identity {
                    out.push(e);
                }
            }
            "ぼかし" => {
                let radius = n("範囲", 4.0).max(0.0);
                if radius >= 0.5 {
                    out.push(Effect::Blur { radius, aspect: n("縦横比", 0.0), glow: n("光の強さ", 0.0) / 100.0, fixed_size: flag("サイズ固定") });
                }
            }
            "縁取り" => {
                let size = n("サイズ", 3.0).max(0.0);
                let c = match f.get("color") {
                    Some(Value::Color(c)) => *c,
                    _ => Color::default(),
                };
                if size > 0.0 {
                    out.push(Effect::Outline {
                        size,
                        soft: size * n("ぼかし", 10.0).clamp(0.0, 100.0) / 100.0,
                        color: [srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b)],
                    });
                }
            }
            "シャドー" => {
                let c = match f.get("color") {
                    Some(Value::Color(c)) => *c,
                    _ => Color::default(),
                };
                let density = n("濃さ", 40.0).clamp(0.0, 100.0) / 100.0;
                if density > 0.0 {
                    out.push(Effect::Shadow {
                        dx: n("X", -40.0),
                        dy: n("Y", 24.0),
                        density,
                        spread: n("拡散", 10.0).max(0.0),
                        color: [srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b)],
                    });
                }
            }
            "発光" => {
                let strength = n("強さ", 40.0).max(0.0) / 100.0;
                if strength > 0.0 {
                    // 拡散は大きいので半径に換算する(見た目の近似)
                    out.push(Effect::Glow { strength, spread: n("拡散", 250.0).max(0.0) / 5.0, threshold: n("しきい値", 80.0).clamp(0.0, 100.0) / 100.0 });
                }
            }
            "モザイク" => {
                let size = n("サイズ", 12.0);
                if size > 1.0 {
                    out.push(Effect::Mosaic { size });
                }
            }
            "単色化" => {
                let c = match f.get("color") {
                    Some(Value::Color(c)) => *c,
                    _ => Color::WHITE,
                };
                let strength = n("強さ", 100.0).clamp(0.0, 100.0) / 100.0;
                if strength > 0.0 {
                    out.push(Effect::Mono {
                        strength,
                        color: [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
                        keep_luma: flag("輝度を保持する"),
                    });
                }
            }
            "反転" => {
                let e = Effect::Invert {
                    vertical: flag("上下反転"),
                    horizontal: flag("左右反転"),
                    luma: flag("輝度反転"),
                    hue: flag("色相反転"),
                    alpha: flag("透明度反転"),
                };
                if e != (Effect::Invert { vertical: false, horizontal: false, luma: false, hue: false, alpha: false }) {
                    out.push(e);
                }
            }
            "クリッピング" => {
                let (top, bottom, left, right) = (n("上", 0.0).max(0.0), n("下", 0.0).max(0.0), n("左", 0.0).max(0.0), n("右", 0.0).max(0.0));
                if top + bottom + left + right > 0.0 {
                    out.push(Effect::Clip { top, bottom, left, right, recenter: flag("中心の位置を変更") });
                }
            }
            "グラデーション" => {
                let strength = n("強さ", 100.0).clamp(0.0, 100.0) / 100.0;
                let col = |key: &str, d: Color| {
                    let c = match f.get(key) {
                        Some(Value::Color(c)) => *c,
                        _ => d,
                    };
                    [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
                };
                if strength > 0.0 {
                    out.push(Effect::Gradient {
                        strength,
                        center: [n("中心X", 0.0), n("中心Y", 0.0)],
                        angle: n("角度", 0.0),
                        width: n("幅", 100.0).max(1.0),
                        shape: n("type", 0.0) as i32,
                        color1: col("color", Color::WHITE),
                        alpha1: if flag("no_color") { 0.0 } else { 1.0 },
                        color2: col("color2", Color::default()),
                        alpha2: if flag("no_color2") { 0.0 } else { 1.0 },
                    });
                }
            }
            "方向ブラー" => {
                let range = n("範囲", 20.0).max(0.0);
                if range >= 1.0 {
                    out.push(Effect::DirBlur { range, angle: n("角度", 50.0), fixed_size: flag("サイズ固定") });
                }
            }
            "放射ブラー" => {
                let amount = n("範囲", 20.0).clamp(0.0, 100.0) / 100.0;
                if amount > 0.0 {
                    out.push(Effect::RadialBlur { amount, center: [n("X", 0.0), n("Y", 0.0)], fixed_size: flag("サイズ固定") });
                }
            }
            "色ずれ" => {
                let (width, strength) = (n("ずれ幅", 5.0).max(0.0), n("強さ", 100.0).clamp(0.0, 100.0) / 100.0);
                if width > 0.0 && strength > 0.0 {
                    out.push(Effect::ChromaShift { width, angle: n("角度", 0.0), strength });
                }
            }
            "クロマキー" => {
                let c = match f.get("color") {
                    Some(Value::Color(c)) => *c,
                    _ => Color { r: 0, g: 255, b: 0 },
                };
                out.push(Effect::ChromaKey {
                    hue_range: n("色相範囲", 24.0).clamp(0.0, 256.0) / 256.0,
                    sat_range: n("彩度範囲", 96.0).clamp(0.0, 256.0) / 256.0,
                    edge: n("境界補正", 1.0).clamp(0.0, 5.0) * 0.02,
                    key: [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
                    despill: flag("色彩補正"),
                });
            }
            "ルミナンスキー" => out.push(Effect::LumaKey {
                level: n("基準輝度", 2048.0).clamp(0.0, 4096.0) / 4096.0,
                soft: n("ぼかし", 512.0).clamp(0.0, 4096.0) / 4096.0,
                kind: n("type", 0.0) as i32,
            }),
            _ => {}
        }
    }
    out
}

fn text_style(v: &VisibleObject, fps: f64) -> TextStyle {
    let text = src_value(v, "text").and_then(Value::as_str).unwrap_or("").to_string();
    let speed = num(v, "表示速度", 0.0).max(0.0) as f32;
    // 時刻で見た目が変わらないテキストは時刻 0 として、テクスチャのキャッシュを効かせる
    let time = if crate::raster::is_timed(&text, speed) { v.local_frame as f32 / fps.max(1.0) as f32 } else { 0.0 };
    TextStyle {
        speed,
        time,
        text,
        // サイズの変化ごとに作り直すので、整数に丸めてキャッシュを効かせる
        size: num(v, "サイズ", 34.0).round() as f32,
        font: src_value(v, "font").and_then(Value::as_str).unwrap_or("").to_string(),
        color: color(v, "color", Color::WHITE),
        color2: color(v, "color2", Color::default()),
        decoration: num(v, "type", 0.0) as i64,
        bold: flag(v, "B"),
        italic: flag(v, "I"),
        align: num(v, "align", 0.0) as i64,
        spacing_x: num(v, "spacing_x", 0.0) as f32,
        spacing_y: num(v, "spacing_y", 0.0) as f32,
    }
}

fn text_key(s: &TextStyle) -> u64 {
    hash_of((
        &s.text,
        s.size.to_bits(),
        &s.font,
        s.color.to_hex(),
        s.color2.to_hex(),
        s.decoration,
        s.bold,
        s.italic,
        s.align,
        s.spacing_x.to_bits(),
        s.spacing_y.to_bits(),
        (s.speed.to_bits(), s.time.to_bits()),
    ))
}

fn shape_style(v: &VisibleObject) -> ShapeStyle {
    ShapeStyle {
        kind: num(v, "type", 1.0) as i64,
        size: num(v, "サイズ", 100.0).round() as f32,
        aspect: num(v, "縦横比", 0.0) as f32,
        line_width: num(v, "ライン幅", 4000.0).round() as f32,
        color: color(v, "color", Color::WHITE),
    }
}

/// 動画オブジェクトの、オブジェクト先頭から `local_frame` フレーム目に対応する素材内の時刻(秒)
fn video_secs(v: &VisibleObject, local_frame: Frame, project: &Project, fps: f64, duration: Option<f64>) -> f64 {
    let start_frame = num(v, "再生位置", 1.0);
    let speed = num(v, "再生速度", 100.0) / 100.0;
    let mut secs = (start_frame - 1.0) / fps + project.settings.rate.frame_to_secs(local_frame) * speed;
    if flag(v, "ループ再生")
        && let Some(d) = duration.filter(|d| *d > 0.0)
    {
        secs = secs.rem_euclid(d);
    }
    secs.max(0.0)
}

/// 「フェード」フィルタによる不透明度の倍率(先頭・末尾の指定秒数で 0 ↔ 1)
fn fade_factor(v: &VisibleObject, fps: f64) -> f64 {
    let mut k = 1.0;
    for f in v.object.filters.iter().filter(|f| f.name == "フェード") {
        let n = |key: &str| v.object.number(f, key, v.frame as f64).unwrap_or(0.5).max(0.0);
        // 先頭からの経過時間と、最終フレームまでの残り時間(先頭・最終フレームで 0)
        let elapsed = v.local_frame as f64 / fps;
        let remaining = (v.object.end - v.frame) as f64 / fps;
        let (fin, fout) = (n("イン"), n("アウト"));
        if fin > 0.0 {
            k *= (elapsed / fin).min(1.0);
        }
        if fout > 0.0 {
            k *= (remaining / fout).min(1.0);
        }
    }
    k
}

/// 1 つの描画項目(オブジェクト、または文字毎に個別オブジェクトの 1 文字)を作って積む。
/// スロット `slot` のテクスチャを、`world`(画像の基準点が原点の座標 → シーンの座標)で描く
#[allow(clippy::too_many_arguments)]
fn emit_item(
    comp: &mut Compositor,
    v: &VisibleObject,
    slot: u64,
    world: Mat4,
    background: bool,
    prev_fx: &std::collections::HashMap<u32, Vec<Effect>>,
    items: &mut Vec<DrawItem>,
    layers: &mut Vec<u32>,
    report: &mut RenderReport,
    (pw, ph): (f64, f64),
    fps: f64,
) {
    let Some(tex) = comp.textures.get(&slot) else { return };

    // フィルタ効果(背景には適用しない)
    // 縮小されたテクスチャでは、ピクセル単位の効果の大きさも同じ比率で縮める
    let k = tex.scale;
    let effects: Vec<Effect> = if background {
        Vec::new()
    } else {
        let mut all = effects_of(v);
        if let Some(extra) = prev_fx.get(&v.object.layer) {
            all.extend(extra.iter().cloned());
        }
        all.into_iter().map(|e| e.scaled(1.0 / k)).collect()
    };
    let (img_w, img_h, pivot, premul) = if effects.is_empty() {
        (tex.width as f32 * k, tex.height as f32 * k, [tex.pivot[0] * k, tex.pivot[1] * k], false)
    } else {
        let key = hash_of((tex.content, format!("{effects:?}")));
        let pivot = tex.pivot;
        match comp.ensure_fx(slot, key, &effects) {
            Some((w, h, (px, py), (sx, sy))) => {
                (w as f32 * k, h as f32 * k, [(pivot[0] + px as f32 + sx) * k, (pivot[1] + py as f32 + sy) * k], true)
            }
            None => return,
        }
    };

    let t = &v.transform;
    let blend = Blend::from_exo(t.blend);
    let mode = match blend {
        Blend::Backdrop(m) => m as f32,
        Blend::Fixed(_) => 0.0,
    };
    // クリッピング: 1 つ上のレイヤーに描いたオブジェクトをマスクにする(無ければ通常どおり描く)
    let mask = if v.object.clipping && v.object.layer > 0 {
        layers.iter().rposition(|&l| l == v.object.layer - 1)
    } else {
        None
    };
    let clip = if mask.is_some() { 1.0 } else { 0.0 };
    // 画像の (u, v) ∈ [0,1]² → クリップ座標。座標はシーン(プロジェクト)の単位で計算する
    // (クリップ座標は解像度に依らないので、プレビューの縮小率は関係ない)
    let matrix = if background {
        Mat4([[2.0, 0.0, 0.0, -1.0], [0.0, -2.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.5], [0.0, 0.0, 0.0, 1.0]])
    } else {
        let local = Mat4::translate(-f64::from(pivot[0]), -f64::from(pivot[1]), 0.0) * Mat4::scale(f64::from(img_w), f64::from(img_h), 1.0);
        v.camera.clip(pw, ph) * world * local
    };
    // 四隅(選択枠用、シーンの座標)。視点の後ろにかかる場合は出さない
    let corners: Option<Vec<[f64; 2]>> = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
        .iter()
        .map(|&(u, w)| clip_to_screen(matrix.apply([u, w, 0.0, 1.0]), pw, ph))
        .collect();
    if let Some(c) = &corners {
        // 裏面を表示しない: 画面上で四隅の並びが反転していたら描かない
        let area: f64 = (0..4).map(|i| c[i][0] * c[(i + 1) % 4][1] - c[(i + 1) % 4][0] * c[i][1]).sum();
        if t.cull_back && area < 0.0 {
            return;
        }
        let p = |i: usize| [c[i][0] as f32, c[i][1] as f32];
        report.bounds.push((v.object.id, [p(0), p(1), p(2), p(3)]));
    }
    let opacity = t.opacity * fade_factor(v, fps);
    let opaque = if !premul && comp.textures.get(&slot).is_some_and(|t| t.opaque) { 1.0 } else { 0.0 };
    let uniform = DrawUniform { matrix: matrix.to_gpu(), opacity: opacity as f32, clip, mode, opaque };
    items.push(DrawItem { slot, blend, mask, premul, uniform, canvas_effects: Vec::new(), mask_only: false });
    layers.push(v.object.layer);
}

/// シーンの入れ子の状態
pub(crate) struct Nest {
    /// 描画中のシーン(外側から)。循環を防ぐ
    stack: Vec<u32>,
    /// 入れ子の中のオブジェクトのスロットを、外側と区別するための値(最上位は 0)
    salt: u64,
    /// このレイヤーより上(番号が小さい)だけを描く(シーンチェンジの前後の絵用)
    layer_limit: Option<u32>,
}

impl Nest {
    pub(crate) fn root(scene: u32) -> Self {
        Self { stack: vec![scene], salt: 0, layer_limit: None }
    }
}

/// 画面の (x0, y0)〜(x1, y1)(画面の幅・高さに対する割合)に画像を描く行列
fn screen_rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Mat4 {
    Mat4([
        [2.0 * (x1 - x0), 0.0, 0.0, 2.0 * x0 - 1.0],
        [0.0, -2.0 * (y1 - y0), 0.0, 1.0 - 2.0 * y0],
        [0.0, 0.0, 0.0, 0.5],
        [0.0, 0.0, 0.0, 1.0],
    ])
}

/// 全画面に画像を描く行列(`offset` は画面の幅・高さに対するずれ、`zoom` は中央を基準にした拡大率)
fn full_screen(offset: [f64; 2], zoom: f64) -> Mat4 {
    let (x0, y0) = (0.5 - zoom / 2.0 + offset[0], 0.5 - zoom / 2.0 + offset[1]);
    screen_rect(x0, y0, x0 + zoom, y0 + zoom)
}

fn item_at(slot: u64, matrix: Mat4, opacity: f64, mask: Option<usize>, mask_only: bool) -> DrawItem {
    let clip = if mask.is_some() { 1.0 } else { 0.0 };
    let uniform = DrawUniform { matrix: matrix.to_gpu(), opacity: opacity as f32, clip, mode: 0.0, opaque: 0.0 };
    DrawItem { slot, blend: Blend::Fixed(crate::BlendMode::Normal), mask, premul: false, uniform, canvas_effects: Vec::new(), mask_only }
}

/// シーンチェンジの描画項目(前の絵 `a`・後の絵 `b`。無い側は None)。
/// ワイプは、マスク用の白い図形(描かない項目)で後の絵を切り抜く。`size` は画面の大きさ(px)
#[allow(clippy::too_many_arguments)]
fn transition_items(comp: &mut Compositor, slot: u64, kind: usize, reverse: bool, t: f64, a: Option<u64>, b: Option<u64>, size: (f64, f64)) -> Vec<DrawItem> {
    let mut v = Vec::new();
    let push = |v: &mut Vec<DrawItem>, slot: Option<u64>, offset: [f64; 2], zoom: f64, opacity: f64| {
        if let Some(s) = slot
            && opacity > 0.0
            && zoom > 0.0
        {
            v.push(item_at(s, full_screen(offset, zoom), opacity, None, false));
        }
    };
    let dir = if reverse { -1.0 } else { 1.0 };
    // ワイプ: (下に描く絵, 切り抜いて上に描く絵, 見せる範囲の割合)
    let (under, over, k) = if reverse { (b, a, 1.0 - t) } else { (a, b, t) };
    match kind {
        // フェードアウトイン: 前半で前の絵が消え、後半で後の絵が現れる
        1 => {
            if t < 0.5 {
                push(&mut v, a, [0.0; 2], 1.0, 1.0 - 2.0 * t);
            } else {
                push(&mut v, b, [0.0; 2], 1.0, 2.0 * t - 1.0);
            }
        }
        // スライド: 前の絵が押し出され、後の絵が入ってくる(反転で逆向き)
        2 => {
            push(&mut v, a, [-t * dir, 0.0], 1.0, 1.0);
            push(&mut v, b, [(1.0 - t) * dir, 0.0], 1.0, 1.0);
        }
        3 => {
            push(&mut v, a, [0.0, -t * dir], 1.0, 1.0);
            push(&mut v, b, [0.0, (1.0 - t) * dir], 1.0, 1.0);
        }
        // ズーム: 後の絵が中央から広がる(反転で、前の絵が中央へ縮む)
        4 if reverse => {
            push(&mut v, b, [0.0; 2], 1.0, 1.0);
            push(&mut v, a, [0.0; 2], 1.0 - t, 1.0);
        }
        4 => {
            push(&mut v, a, [0.0; 2], 1.0, 1.0);
            push(&mut v, b, [0.0; 2], t, 1.0);
        }
        // ワイプ: 見せる範囲の形のマスク(白)で、上の絵を切り抜く
        5..=8 => {
            push(&mut v, under, [0.0; 2], 1.0, 1.0);
            let Some(over) = over else { return v };
            let white = hash_of((slot, "mask-white"));
            let (mask_slot, matrix) = match kind {
                // 左から(反転時は右から消える)
                5 => {
                    comp.upload(white, 1, |_| Some(RasterImage::solid(Color::WHITE)));
                    (white, screen_rect(0.0, 0.0, k, 1.0))
                }
                6 => {
                    comp.upload(white, 1, |_| Some(RasterImage::solid(Color::WHITE)));
                    (white, screen_rect(0.0, 0.0, 1.0, k))
                }
                // 円: 中央から広がる円(画面の対角線まで)
                7 => {
                    let circle = hash_of((slot, "mask-circle"));
                    let style = ShapeStyle { kind: 1, size: 512.0, aspect: 0.0, line_width: 4000.0, color: Color::WHITE };
                    comp.upload(circle, 2, |_| render_shape(&style));
                    let d = k * (size.0 * size.0 + size.1 * size.1).sqrt();
                    let (rw, rh) = (d / size.0 / 2.0, d / size.1 / 2.0);
                    (circle, screen_rect(0.5 - rw, 0.5 - rh, 0.5 + rw, 0.5 + rh))
                }
                // ブラインド: 横縞 10 本が上から太っていく
                _ => {
                    let stripes = hash_of((slot, "mask-blind"));
                    let step = (k * 64.0).round() as u32;
                    comp.upload(stripes, u64::from(step) + 10, |_| {
                        let rgba = (0..640u32).flat_map(|y| if y % 64 < step { [255, 255, 255, 255] } else { [255, 255, 255, 0] }).collect();
                        Some(RasterImage { width: 1, height: 640, rgba, pivot: [0.5, 320.0] })
                    });
                    (stripes, screen_rect(0.0, 0.0, 1.0, 1.0))
                }
            };
            if k > 0.0 {
                let m = v.len();
                v.push(item_at(mask_slot, matrix, 1.0, None, true));
                v.push(item_at(over, full_screen([0.0; 2], 1.0), 1.0, Some(m), false));
            }
        }
        // クロスフェード
        _ => {
            push(&mut v, a, [0.0; 2], 1.0, 1.0);
            push(&mut v, b, [0.0; 2], 1.0, t);
        }
    }
    v
}

/// シーンの入れ子の深さの上限
const MAX_NEST: usize = 8;

/// シーン `scene` の `frame` の描画項目を作る。
/// `ps` はプレビュー用の縮小率(1.0 = シーンの解像度)。報告する四隅はシーンの座標
pub(crate) fn build(
    comp: &mut Compositor,
    project: &Project,
    scene: &SceneView,
    frame: Frame,
    media: &FrameServer,
    ps: f32,
    nest: &mut Nest,
) -> (Vec<DrawItem>, RenderReport) {
    let mut report = RenderReport::default();
    let mut items = Vec::new();
    // items と同じ順の、各項目のレイヤー
    let mut layers: Vec<u32> = Vec::new();
    let (pw, ph) = (f64::from(scene.width.max(1)), f64::from(scene.height.max(1)));

    let limit = nest.layer_limit;
    let visible: Vec<VisibleObject> = visible_objects_in(scene, frame).into_iter().filter(|v| limit.is_none_or(|l| v.object.layer < l)).collect();
    // 直前オブジェクト: その効果を 1 つ上のレイヤーのオブジェクトに足す
    let mut prev_fx: std::collections::HashMap<u32, Vec<Effect>> = std::collections::HashMap::new();
    for v in visible.iter().filter(|v| v.object.kind() == ObjectKind::PrevObject && v.object.layer > 0) {
        prev_fx.entry(v.object.layer - 1).or_default().extend(effects_of(v));
    }
    for v in visible {
        // 同じシーンが複数のシーンオブジェクトから使われても、テクスチャ・デコーダが混ざらないようにする
        let slot = if nest.salt == 0 { v.object.id.0 } else { hash_of((nest.salt, v.object.id.0)) };
        // フィルタオブジェクト: ここまでに描いたキャンバス全体に効果をかける(効果の大きさはキャンバスの縮小率に合わせる)
        if v.object.kind() == ObjectKind::FilterObject {
            let effects: Vec<Effect> = effects_of(&v).into_iter().map(|e| e.scaled(ps)).collect();
            if !effects.is_empty() {
                items.push(DrawItem::canvas_filter(slot, effects));
                layers.push(v.object.layer);
            }
            continue;
        }
        // 部分フィルタ: 形(円・四角)の中だけ(反転なら外だけ)、ここまでのキャンバスに効果をかける
        if v.object.kind() == ObjectKind::PartialFilter {
            let effects: Vec<Effect> = effects_of(&v).into_iter().map(|e| e.scaled(ps)).collect();
            if !effects.is_empty() {
                let shape = if num(&v, "type", 0.0) as i64 == 1 { 2 } else { 1 };
                let region = hash_of((slot, "region"));
                let style = ShapeStyle { kind: shape, size: 512.0, aspect: 0.0, line_width: 4000.0, color: Color::WHITE };
                comp.upload(region, shape as u64, |_| render_shape(&style));
                let size = num(&v, "サイズ", 200.0).max(1.0);
                let a = (num(&v, "縦横比", 0.0) / 100.0).clamp(-1.0, 1.0);
                let (w, h) = (size * (1.0 - a.max(0.0)), size * (1.0 + a.min(0.0)));
                let matrix = utl_core::Camera::default().clip(pw, ph)
                    * Mat4::translate(num(&v, "X", 0.0), num(&v, "Y", 0.0), 0.0)
                    * Mat4::rot_z(num(&v, "回転", 0.0))
                    * Mat4::scale(w, h, 1.0)
                    * Mat4::translate(-0.5, -0.5, 0.0);
                let m = items.len();
                items.push(item_at(region, matrix, 1.0, None, true));
                layers.push(v.object.layer);
                let mut item = DrawItem::canvas_filter(slot, effects);
                item.mask = Some(m);
                item.uniform.clip = if flag(&v, "マスクの反転") { 2.0 } else { 1.0 };
                items.push(item);
                layers.push(v.object.layer);
            }
            continue;
        }
        if v.object.kind() == ObjectKind::PrevObject {
            continue;
        }
        // 文字毎に個別オブジェクト: 1 文字ずつ、文字の中心を基準に描く(回転・拡大・効果・振動が文字ごとに効く)
        if v.object.kind() == ObjectKind::Text && flag(&v, "文字毎に個別オブジェクト") {
            let fps = project.settings.rate.fps();
            let style = text_style(&v, fps);
            let key = text_key(&style);
            let cached = comp
                .char_cache
                .get(&slot)
                .filter(|(k, list)| *k == key && list.iter().all(|(s, _, _)| comp.textures.contains_key(s)))
                .map(|(_, list)| list.clone());
            let list = match cached {
                Some(list) => list,
                None => {
                    let mut list = Vec::new();
                    for c in comp.text.render_chars(&style) {
                        let char_slot = hash_of((slot, "char", c.index));
                        let img = &c.image;
                        comp.upload_image(char_slot, hash_of((key, c.index)), img.width, img.height, &img.rgba, img.pivot);
                        list.push((char_slot, c.offset, c.index));
                    }
                    comp.char_cache.insert(slot, (key, list.clone()));
                    list
                }
            };
            let base_vib = utl_core::eval::vibration_offset(v.object, v.frame);
            for (char_slot, offset, index) in list {
                let generation = comp.generation;
                if let Some(t) = comp.textures.get_mut(&char_slot) {
                    t.last_used = generation;
                }
                let vib = utl_core::eval::vibration_offset_salted(v.object, v.frame, index as u64 + 1);
                let mut own = v.own;
                own.x += f64::from(offset[0]) * own.scale + vib.0 - base_vib.0;
                own.y += f64::from(offset[1]) * own.scale + vib.1 - base_vib.1;
                own.z += vib.2 - base_vib.2;
                let world = v.group * own.matrix();
                emit_item(comp, &v, char_slot, world, false, &prev_fx, &mut items, &mut layers, &mut report, (pw, ph), fps);
            }
            continue;
        }
        let mut background = false;
        let ready = match v.object.kind() {
            ObjectKind::Text => {
                let style = text_style(&v, project.settings.rate.fps());
                comp.upload(slot, text_key(&style), |r| r.render(&style))
            }
            ObjectKind::Shape => {
                let style = shape_style(&v);
                if style.kind == 0 {
                    background = true;
                    comp.upload(slot, hash_of(("bg", style.color.to_hex())), |_| Some(RasterImage::solid(style.color)))
                } else {
                    let key = hash_of((style.kind, style.size.to_bits(), style.aspect.to_bits(), style.line_width.to_bits(), style.color.to_hex()));
                    comp.upload(slot, key, |_| render_shape(&style))
                }
            }
            ObjectKind::Image | ObjectKind::Video => {
                let Some(path) = src_value(&v, "file").and_then(Value::as_str).filter(|p| !p.is_empty()) else { continue };
                let path = Path::new(path);
                if let Some(e) = media.error(path) {
                    report.errors.push(format!("{}: {e}", path.display()));
                    continue;
                }
                // 要求時刻と、それを表示しているとみなせる誤差(素材の 1 フレーム分)
                let mut upcoming = Vec::new();
                let (secs, tolerance) = if v.object.kind() == ObjectKind::Video {
                    let info = media.probe(path).ok();
                    let fps = info.as_ref().map_or(30.0, |i| i.fps()).max(1.0);
                    let duration = info.and_then(|i| i.duration_secs);
                    // 再生中は、このオブジェクトの終わりまでの次の数フレームを先読みさせる
                    let last_local = v.object.end - v.object.start;
                    upcoming.extend(
                        (1..=comp.prefetch_frames as Frame)
                            .map(|k| v.local_frame + k)
                            .take_while(|&lf| lf <= last_local)
                            .map(|lf| video_secs(&v, lf, project, fps, duration)),
                    );
                    (video_secs(&v, v.local_frame, project, fps, duration), 1.01 / fps)
                } else {
                    (0.0, f64::INFINITY)
                };
                match media.get_with_prefetch(slot, path, secs, &upcoming) {
                    Some(f) => {
                        // 要求した時刻のフレームでなければ(直前のフレームで代用中)、まだデコード中
                        if (f.time - secs).abs() > tolerance && !media.is_idle() {
                            report.waiting = true;
                        }
                        let unchanged = comp.textures.get(&slot).is_some_and(|t| t.content == f.id);
                        if unchanged {
                            comp.textures.get_mut(&slot).unwrap().last_used = comp.generation;
                        } else {
                            let pivot = [f.width as f32 / 2.0, f.height as f32 / 2.0];
                            comp.upload_image(slot, f.id, f.width, f.height, &f.rgba, pivot);
                            // プロキシなど、縮小されたフレームは元の大きさで描く
                            comp.textures.get_mut(&slot).unwrap().scale = f.display.0 as f32 / f.width.max(1) as f32;
                        }
                        // 動画は「アルファチャンネルを読み込む」が無効なら不透明に描く(画像は常にアルファを使う)
                        let opaque = v.object.kind() == ObjectKind::Video && !flag(&v, "アルファチャンネルを読み込む");
                        let t = comp.textures.get_mut(&slot).unwrap();
                        if t.opaque != opaque {
                            t.opaque = opaque;
                            t.fx = None;
                        }
                        true
                    }
                    None => {
                        report.waiting = true;
                        comp.textures.contains_key(&slot)
                    }
                }
            }
            ObjectKind::Scene => {
                let index = num(&v, "scene", 1.0).max(0.0) as u32;
                if nest.stack.contains(&index) || nest.stack.len() >= MAX_NEST {
                    report.errors.push(format!("{} が自分自身を含んでいるため描画できません", project.scene_name(index)));
                    continue;
                }
                let Some(sub) = project.view(index) else {
                    report.errors.push(format!("シーン {index} がありません"));
                    continue;
                };
                let len = sub.length();
                if len == 0 {
                    continue;
                }
                // フレームレートは全シーン共通なので、フレーム単位で対応させる
                let mut f = num(&v, "再生位置", 1.0) - 1.0 + v.local_frame as f64 * num(&v, "再生速度", 100.0) / 100.0;
                f = if flag(&v, "ループ再生") { f.rem_euclid(len as f64) } else { f.clamp(0.0, (len - 1) as f64) };
                let (saved, limit) = (nest.salt, nest.layer_limit.take());
                nest.stack.push(index);
                nest.salt = hash_of((saved, slot));
                comp.render_scene_to_slot(slot, project, &sub, f.floor() as Frame, media, ps, sub.alpha, nest, &mut report);
                nest.stack.pop();
                nest.salt = saved;
                nest.layer_limit = limit;
                true
            }
            ObjectKind::SceneChange => {
                // 上のレイヤーの、開始直前と終了直後の絵(止まった絵)を作り、ここまでの合成結果と置き換える
                let (s, e) = (v.object.start, v.object.end);
                let t = (frame - s + 1) as f64 / (e - s + 2) as f64;
                let mut still = |tag: &str, at: Option<Frame>| -> Option<u64> {
                    let at = at?;
                    let target = hash_of((slot, tag));
                    let (saved, limit) = (nest.salt, nest.layer_limit);
                    nest.salt = hash_of((saved, target));
                    nest.layer_limit = Some(v.object.layer);
                    comp.render_scene_to_slot(target, project, scene, at, media, ps, true, nest, &mut report);
                    nest.salt = saved;
                    nest.layer_limit = limit;
                    Some(target)
                };
                let a = still("before", s.checked_sub(1));
                let b = still("after", Some(e + 1));
                items.clear();
                layers.clear();
                let kind = num(&v, "type", 0.0).max(0.0) as usize;
                for item in transition_items(comp, slot, kind, flag(&v, "反転"), t, a, b, (pw, ph)) {
                    items.push(item);
                    layers.push(v.object.layer);
                }
                continue;
            }
            ObjectKind::Audio
            | ObjectKind::SceneAudio
            | ObjectKind::GroupControl
            | ObjectKind::Camera
            | ObjectKind::FilterObject
            | ObjectKind::TimeControl
            | ObjectKind::PrevObject
            | ObjectKind::PartialFilter
            | ObjectKind::Other => continue,
        };
        if !ready {
            continue;
        }
        let fps = project.settings.rate.fps();
        emit_item(comp, &v, slot, v.world, background, &prev_fx, &mut items, &mut layers, &mut report, (pw, ph), fps);
    }
    report.errors.dedup();
    (items, report)
}
