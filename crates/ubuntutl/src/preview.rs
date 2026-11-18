//! 簡易プレビュー。
//!
//! egui の Painter で図形・テキストを描くベース実装。動画/画像は枠のみ表示する。
//! M1〜M2 で wgpu によるコンポジタ(リニア RGB 合成・フィルタ効果をシェーダで実装)に置き換える。
//! その際も入力は `utl_core::eval::visible_objects` の結果だけにする。

use crate::app::UtlApp;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2};
use std::f32::consts::TAU;
use utl_core::eval::{visible_objects, VisibleObject};
use utl_core::{ObjectKind, Value};

pub fn show(app: &UtlApp, ui: &mut egui::Ui) {
    let avail = ui.available_rect_before_wrap();
    ui.allocate_rect(avail, Sense::hover());
    let s = &app.project.settings;
    let (w, h) = (s.width.max(1) as f32, s.height.max(1) as f32);
    let k = ((avail.width() - 16.0) / w).min((avail.height() - 16.0) / h).max(0.01);
    let screen = Rect::from_center_size(avail.center(), Vec2::new(w * k, h * k));

    let painter = ui.painter_at(screen);
    painter.rect_filled(screen, 0.0, Color32::BLACK);
    for v in visible_objects(&app.project, app.frame) {
        let bbox = draw_object(&painter, screen.center(), k, &v);
        if app.selected == Some(v.object.id)
            && let Some(b) = bbox
        {
            painter.rect_stroke(b.expand(2.0), 0.0, Stroke::new(1.0, Color32::from_rgb(255, 220, 80)), egui::StrokeKind::Outside);
        }
    }
}

fn param<'a>(v: &'a VisibleObject, key: &str) -> Option<&'a Value> {
    v.object.source().and_then(|f| f.get(key))
}

fn number(v: &VisibleObject, key: &str, default: f64) -> f64 {
    v.object.source().and_then(|f| f.number_at(key, v.progress)).unwrap_or(default)
}

fn color(v: &VisibleObject, key: &str, opacity: f64) -> Color32 {
    let c = match param(v, key) {
        Some(Value::Color(c)) => *c,
        _ => utl_core::Color::WHITE,
    };
    Color32::from_rgba_unmultiplied(c.r, c.g, c.b, (opacity * 255.0).round() as u8)
}

fn rotate(points: &mut [Pos2], center: Pos2, deg: f64) {
    if deg == 0.0 {
        return;
    }
    let (sin, cos) = (deg.to_radians() as f32).sin_cos();
    for p in points {
        let d = *p - center;
        *p = center + Vec2::new(d.x * cos - d.y * sin, d.x * sin + d.y * cos);
    }
}

fn bounds(points: &[Pos2]) -> Rect {
    Rect::from_points(points)
}

/// オブジェクトを描画し、選択枠用のバウンディングボックスを返す。
fn draw_object(painter: &egui::Painter, origin: Pos2, k: f32, v: &VisibleObject) -> Option<Rect> {
    let t = &v.transform;
    let center = origin + Vec2::new(t.x as f32, t.y as f32) * k;
    let scale = t.scale as f32 * k;
    match v.object.kind() {
        ObjectKind::Text => {
            let text = param(v, "text").and_then(Value::as_str).unwrap_or("");
            let size = (number(v, "サイズ", 34.0) as f32 * scale).round().clamp(1.0, 512.0);
            Some(painter.text(center, Align2::CENTER_CENTER, text, FontId::proportional(size), color(v, "color", t.opacity)))
        }
        ObjectKind::Shape => {
            let size = number(v, "サイズ", 100.0) as f32 * scale;
            let aspect = number(v, "縦横比", 0.0) as f32 / 100.0;
            let (sx, sy) = if aspect >= 0.0 { (1.0 - aspect, 1.0) } else { (1.0, 1.0 + aspect) };
            let (rx, ry) = (size * sx / 2.0, size * sy / 2.0);
            let fill = color(v, "color", t.opacity);
            let shape_type = param(v, "type").and_then(Value::as_f64).unwrap_or(1.0) as i64;
            if shape_type == 0 {
                // 背景: 画面全体を塗る
                painter.rect_filled(painter.clip_rect(), 0.0, fill);
                return None;
            }
            let (n, star) = match shape_type {
                1 => (64, false),
                2 => (4, false),
                3 => (3, false),
                4 => (5, false),
                5 => (6, false),
                _ => (5, true),
            };
            let pts_n = if star { n * 2 } else { n };
            // 四角形は辺が水平になるよう 45° ずらす。その他は頂点が真上
            let phase = if n == 4 { TAU / 8.0 } else { -TAU / 4.0 };
            let mut pts: Vec<Pos2> = (0..pts_n)
                .map(|i| {
                    let a = phase + TAU * i as f32 / pts_n as f32;
                    let r = if star && i % 2 == 1 { 0.4 } else if n == 4 { std::f32::consts::SQRT_2 } else { 1.0 };
                    center + Vec2::new(a.cos() * rx * r, a.sin() * ry * r)
                })
                .collect();
            rotate(&mut pts, center, t.rotation);
            let bb = bounds(&pts);
            if star {
                // 凹多角形なので中心からの扇形に分割して描く
                for i in 0..pts.len() {
                    let tri = vec![center, pts[i], pts[(i + 1) % pts.len()]];
                    painter.add(Shape::convex_polygon(tri, fill, Stroke::NONE));
                }
            } else {
                painter.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
            }
            Some(bb)
        }
        ObjectKind::Image | ObjectKind::Video => {
            // メディアバックエンド導入までは 16:9 の枠で代替表示
            let half = Vec2::new(320.0, 180.0) * scale / 2.0;
            let mut pts = vec![center - half, center + Vec2::new(half.x, -half.y), center + half, center + Vec2::new(-half.x, half.y)];
            rotate(&mut pts, center, t.rotation);
            let a = (t.opacity * 255.0) as u8;
            painter.add(Shape::convex_polygon(pts.clone(), Color32::from_rgba_unmultiplied(60, 60, 70, a), Stroke::new(1.0, Color32::from_white_alpha(a / 2))));
            painter.text(center, Align2::CENTER_CENTER, v.object.display_name(), FontId::proportional((14.0 * scale).clamp(8.0, 64.0)), Color32::from_white_alpha(a));
            Some(bounds(&pts))
        }
        ObjectKind::Audio | ObjectKind::Other => None,
    }
}
