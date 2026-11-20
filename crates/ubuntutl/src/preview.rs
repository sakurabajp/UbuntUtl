//! プレビュー。utl-render のコンポジタが GPU で合成した画像を表示する。

use crate::app::UtlApp;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2};
use crate::settings::PreviewQuality;
use eframe::egui_wgpu;
use std::time::Instant;
use utl_core::{Frame, Project};
use utl_render::{wgpu, Compositor, RenderReport};

const LEVELS: [f32; 3] = [1.0, 0.5, 0.25];

pub struct GpuPreview {
    render_state: egui_wgpu::RenderState,
    compositor: Compositor,
    /// egui に登録したテクスチャと、その時点の出力テクスチャの世代
    texture: Option<(egui::TextureId, u64)>,
    /// 再生中のコマ落ち検出(前回の描画時刻・遅れが続いた回数・自動で下げた段数)
    last_draw: Option<Instant>,
    slow_frames: u32,
    drop_level: usize,
    /// 実際に使った縮小率(ツールバー表示用)
    pub current_scale: f32,
    /// 前回の合成の入力と結果。入力が同じなら合成し直さない
    last: Option<LastRender>,
}

struct LastRender {
    project: Project,
    frame: Frame,
    scale: f32,
    media_generation: u64,
    report: RenderReport,
}

impl LastRender {
    /// 前回と同じ絵になるか(デコード待ちがあった場合は、届いたか確かめるため合成し直す)
    fn still_valid(&self, project: &Project, frame: Frame, scale: f32, media_generation: u64) -> bool {
        !self.report.waiting
            && self.frame == frame
            && self.scale == scale
            && self.media_generation == media_generation
            && self.project == *project
    }
}

impl GpuPreview {
    pub fn new(render_state: &egui_wgpu::RenderState) -> Self {
        let compositor = Compositor::new(render_state.device.clone(), render_state.queue.clone());
        Self {
            render_state: render_state.clone(),
            compositor,
            texture: None,
            last_draw: None,
            slow_frames: 0,
            drop_level: 0,
            current_scale: 1.0,
            last: None,
        }
    }

    /// 合成の縮小率を決める。自動のときは表示サイズ(物理ピクセル)以上の解像度では合成せず、
    /// 再生中にコマ落ちが続けばさらに 1 段下げる
    fn choose_scale(&mut self, quality: PreviewQuality, display_ratio: f32, playing: bool, fps: f64) -> f32 {
        let now = Instant::now();
        if playing {
            if let Some(last) = self.last_draw {
                let budget = 1.25 / fps.max(1.0);
                if now.duration_since(last).as_secs_f64() > budget {
                    self.slow_frames += 1;
                } else {
                    self.slow_frames = self.slow_frames.saturating_sub(1);
                }
                if self.slow_frames >= 10 && self.drop_level + 1 < LEVELS.len() {
                    self.drop_level += 1;
                    self.slow_frames = 0;
                }
            }
            self.last_draw = Some(now);
        } else {
            self.last_draw = None;
            self.slow_frames = 0;
            self.drop_level = 0;
        }
        match quality {
            PreviewQuality::Full => 1.0,
            PreviewQuality::Half => 0.5,
            PreviewQuality::Quarter => 0.25,
            PreviewQuality::Auto => {
                // 表示サイズを満たす最小の段
                let base = LEVELS.iter().rposition(|&l| l >= display_ratio.min(1.0)).unwrap_or(0);
                LEVELS[(base + self.drop_level).min(LEVELS.len() - 1)]
            }
        }
    }

    /// 動画出力など、別スレッドで GPU を使うためのデバイス
    pub fn device_queue(&self) -> (wgpu::Device, wgpu::Queue) {
        (self.render_state.device.clone(), self.render_state.queue.clone())
    }

    /// 出力テクスチャを egui に登録する(サイズ変更で作り直されたら差し替える)
    fn texture_id(&mut self) -> egui::TextureId {
        let generation = self.compositor.output_generation();
        let view = self.compositor.output_view();
        let device = &self.render_state.device;
        let mut renderer = self.render_state.renderer.write();
        match self.texture {
            Some((id, g)) if g == generation => id,
            Some((id, _)) => {
                renderer.update_egui_texture_from_wgpu_texture(device, view, wgpu::FilterMode::Linear, id);
                self.texture = Some((id, generation));
                id
            }
            None => {
                let id = renderer.register_native_texture(device, view, wgpu::FilterMode::Linear);
                self.texture = Some((id, generation));
                id
            }
        }
    }
}

/// プレビューの表示倍率とスクロール
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PreviewView {
    /// 画面の物理ピクセルに対する倍率(1.0 = 等倍)。None なら全体が収まる大きさ
    pub zoom: Option<f32>,
    /// 中央からのずれ(画面のポイント)
    pub pan: Vec2,
}

pub const ZOOM_LEVELS: [f32; 6] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0];

/// 表示倍率から、画面上の映像の位置と「1 シーンピクセルあたりの画面ポイント」を求める
pub fn layout(avail: Rect, (w, h): (f32, f32), pixels_per_point: f32, view: &PreviewView) -> (Rect, f32) {
    let fit = ((avail.width() - 16.0) / w).min((avail.height() - 16.0) / h).max(0.01);
    let k = view.zoom.map_or(fit, |z| (z / pixels_per_point).max(0.001));
    let pan = if view.zoom.is_some() { view.pan } else { Vec2::ZERO };
    (Rect::from_center_size(avail.center() + pan, Vec2::new(w * k, h * k)), k)
}

/// 表示倍率の操作: Ctrl+ホイールで拡大縮小(ポインタの位置を固定)、中ボタンのドラッグでスクロール
fn handle_view(app: &mut UtlApp, ui: &egui::Ui, resp: &egui::Response, avail: Rect, size: (f32, f32)) {
    let ppp = ui.ctx().pixels_per_point();
    if resp.hovered() {
        let (zoom, ctrl) = ui.input(|i| (i.zoom_delta(), i.modifiers.command));
        if ctrl && zoom != 1.0 {
            let (screen, k) = layout(avail, size, ppp, &app.preview_view);
            let current = k * ppp;
            let next = (current * zoom).clamp(0.05, 16.0);
            if let Some(p) = resp.hover_pos() {
                // ポインタの下のシーン座標が動かないよう、ずれを直す
                let scene = (p - screen.min) / k;
                let new_k = next / ppp;
                let new_min = p - scene * new_k;
                let new_center = new_min + Vec2::new(size.0, size.1) * new_k / 2.0;
                app.preview_view.pan = new_center - avail.center();
            }
            app.preview_view.zoom = Some(next);
        }
    }
    if resp.dragged_by(egui::PointerButton::Middle) {
        if app.preview_view.zoom.is_none() {
            let (_, k) = layout(avail, size, ppp, &app.preview_view);
            app.preview_view.zoom = Some(k * ppp);
        }
        app.preview_view.pan += resp.drag_delta();
    }
}

/// グリッドとセーフエリア(シーン座標で描く)
fn draw_guides(painter: &egui::Painter, screen: Rect, k: f32, (w, h): (f32, f32), grid: Option<f32>, safe: bool) {
    if let Some(step) = grid.filter(|s| *s * k >= 4.0) {
        let line = Stroke::new(1.0, Color32::from_white_alpha(40));
        // 中心から外へ
        let (cx, cy) = (w / 2.0, h / 2.0);
        let mut d = step;
        while d <= w.max(h) / 2.0 {
            for x in [cx - d, cx + d] {
                if (0.0..=w).contains(&x) {
                    painter.vline(screen.min.x + x * k, screen.y_range(), line);
                }
            }
            for y in [cy - d, cy + d] {
                if (0.0..=h).contains(&y) {
                    painter.hline(screen.x_range(), screen.min.y + y * k, line);
                }
            }
            d += step;
        }
        let axis = Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 200, 255, 110));
        painter.vline(screen.center().x, screen.y_range(), axis);
        painter.hline(screen.x_range(), screen.center().y, axis);
    }
    if safe {
        // アクションセーフ 90%・タイトルセーフ 80%
        for (ratio, color) in [(0.9, Color32::from_rgba_unmultiplied(255, 220, 80, 120)), (0.8, Color32::from_rgba_unmultiplied(255, 120, 80, 140))] {
            painter.rect_stroke(
                Rect::from_center_size(screen.center(), screen.size() * ratio),
                0.0,
                Stroke::new(1.0, color),
                egui::StrokeKind::Middle,
            );
        }
    }
}

pub fn show(app: &mut UtlApp, ui: &mut egui::Ui) {
    let avail = ui.available_rect_before_wrap();
    let resp = ui.allocate_rect(avail, Sense::click_and_drag());
    let (sw, sh) = app.project.scene_size();
    let (w, h) = (sw.max(1) as f32, sh.max(1) as f32);
    handle_view(app, ui, &resp, avail, (w, h));
    let (screen, k) = layout(avail, (w, h), ui.ctx().pixels_per_point(), &app.preview_view);
    let painter = ui.painter_at(avail);
    let playing = app.is_playing();
    let quality = app.settings.preview_quality;
    let fps = app.project.settings.rate.fps();
    // 1 プロジェクトピクセルあたりの物理ピクセル数
    let display_ratio = k * ui.ctx().pixels_per_point();

    let Some(gpu) = app.gpu.as_mut() else {
        painter.rect_filled(screen, 0.0, Color32::BLACK);
        painter.text(screen.center(), Align2::CENTER_CENTER, "GPU を初期化できなかったためプレビューできません", FontId::proportional(16.0), Color32::LIGHT_RED);
        return;
    };

    // 再生中は次の 0.5 秒ほどの動画フレームを先読みさせる
    gpu.compositor.prefetch_frames = if playing { 15 } else { 0 };
    let scale = gpu.choose_scale(quality, display_ratio, playing, fps);
    gpu.current_scale = scale;
    // 何も変わっていなければ(マウス移動などによる再描画)合成を省く
    let media_generation = app.media.generation();
    let report = match &gpu.last {
        Some(last) if last.still_valid(&app.project, app.frame, scale, media_generation) => last.report.clone(),
        _ => {
            let report = gpu.compositor.render_scaled(&app.project, app.frame, &app.media, scale);
            gpu.last = Some(LastRender {
                project: app.project.clone(),
                frame: app.frame,
                scale,
                media_generation,
                report: report.clone(),
            });
            report
        }
    };
    let tex = gpu.texture_id();
    painter.image(tex, screen, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    let grid = app.settings.preview_grid.then_some(app.settings.grid_size as f32);
    draw_guides(&painter, screen, k, (w, h), grid, app.settings.preview_safe);

    handle_input(app, ui, &resp, screen, k, &report.bounds);

    // 選択オブジェクトの枠
    for (id, corners) in &report.bounds {
        if !app.is_selected(*id) {
            continue;
        }
        let pts: Vec<Pos2> = corners.iter().map(|c| screen.min + Vec2::new(c[0], c[1]) * k).collect();
        let width = if app.selected == Some(*id) { 1.5 } else { 1.0 };
        painter.add(Shape::closed_line(pts, Stroke::new(width, Color32::from_rgb(255, 220, 80))));
    }

    // 状態表示
    let mut notes = Vec::new();
    if report.waiting {
        notes.push("デコード中…".to_string());
    }
    notes.extend(report.errors.iter().cloned());
    for (i, n) in notes.iter().enumerate() {
        painter.text(
            screen.left_top() + Vec2::new(8.0, 8.0 + i as f32 * 18.0),
            Align2::LEFT_TOP,
            n,
            FontId::proportional(13.0),
            Color32::from_rgb(255, 200, 120),
        );
    }
}

/// プレビュー上のドラッグ(標準描画の X/Y を動かす)
pub struct PreviewDrag {
    origin: Pos2,
    /// 動かすオブジェクトと、ドラッグ開始時の X/Y
    targets: Vec<(utl_core::ObjectId, Option<utl_core::Track>, Option<utl_core::Track>)>,
}

/// 凸四角形の内側か
fn inside(quad: &[[f32; 2]; 4], p: [f32; 2]) -> bool {
    let mut sign = 0.0f32;
    for i in 0..4 {
        let (a, b) = (quad[i], quad[(i + 1) % 4]);
        let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
        if cross != 0.0 {
            if sign != 0.0 && cross.signum() != sign {
                return false;
            }
            sign = cross.signum();
        }
    }
    true
}

fn draw_track_mut<'a>(o: &'a mut utl_core::TimelineObject, key: &str) -> Option<&'a mut utl_core::Track> {
    let f = o
        .filters
        .iter_mut()
        .rev()
        .find(|f| f.name == utl_core::registry::STANDARD_DRAW || f.name == utl_core::registry::EXTENDED_DRAW)?;
    match f.get_mut(key)? {
        utl_core::Value::Track(t) => Some(t),
        _ => None,
    }
}

/// クリックで選択、ドラッグで移動(移動の軌跡全体を平行移動する)
fn handle_input(app: &mut UtlApp, ui: &egui::Ui, resp: &egui::Response, screen: Rect, k: f32, bounds: &[(utl_core::ObjectId, [[f32; 2]; 4])]) {
    let to_project = |p: Pos2| [(p.x - screen.min.x) / k, (p.y - screen.min.y) / k];
    // 手前(後に描いたもの)から探す。ロックされたレイヤーは対象外
    let hit = |app: &UtlApp, p: Pos2| {
        bounds
            .iter()
            .rev()
            .filter(|(id, _)| app.project.get(*id).is_some_and(|o| !app.project.is_locked(o.layer)))
            .find(|(_, q)| inside(q, to_project(p)))
            .map(|(id, _)| *id)
    };

    let ctrl = ui.input(|i| i.modifiers.command);
    if resp.clicked()
        && let Some(p) = resp.interact_pointer_pos()
    {
        match hit(app, p) {
            Some(id) if ctrl => app.toggle_select(id),
            Some(id) => app.select_only(id),
            None if !ctrl => app.clear_selection(),
            None => {}
        }
    }
    if resp.drag_started()
        && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        && let Some(id) = hit(app, origin)
    {
        // 選択済みのものを掴んだら、選択中の全オブジェクトを一緒に動かす
        if !app.is_selected(id) {
            app.select_only(id);
        }
        app.selected = Some(id);
        let ids = app.selected_ids();
        let targets: Vec<_> = ids
            .iter()
            .filter_map(|&oid| {
                let o = app.project.get_mut(oid)?;
                let (x, y) = (draw_track_mut(o, "X").cloned(), draw_track_mut(o, "Y").cloned());
                (x.is_some() || y.is_some()).then_some((oid, x, y))
            })
            .collect();
        if !targets.is_empty() {
            app.preview_drag = Some(PreviewDrag { origin, targets });
            app.begin_edit();
        }
    }
    if resp.dragged()
        && let (Some(d), Some(p)) = (app.preview_drag.as_ref(), resp.interact_pointer_pos())
    {
        // Shift で水平・垂直のどちらかに固定
        let mut delta = (p - d.origin) / k;
        if ui.input(|i| i.modifiers.shift) {
            if delta.x.abs() > delta.y.abs() {
                delta.y = 0.0;
            } else {
                delta.x = 0.0;
            }
        }
        let shifted = |t: &utl_core::Track, dv: f32| {
            let mut t = t.clone();
            let round = |v: f64| (v * 10.0).round() / 10.0;
            for i in 0..t.point_count() {
                let v = t.point(i) + dv as f64;
                *t.point_mut(i) = round(v);
            }
            t
        };
        let updates: Vec<_> = d
            .targets
            .iter()
            .map(|(id, x, y)| (*id, x.as_ref().map(|t| shifted(t, delta.x)), y.as_ref().map(|t| shifted(t, delta.y))))
            .collect();
        for (id, nx, ny) in updates {
            if let Some(o) = app.project.get_mut(id) {
                if let (Some(n), Some(t)) = (nx, draw_track_mut(o, "X")) {
                    *t = n;
                }
                if let (Some(n), Some(t)) = (ny, draw_track_mut(o, "Y")) {
                    *t = n;
                }
            }
        }
    }
    if resp.drag_stopped() {
        app.preview_drag = None;
    }
    if app.preview_drag.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
}

#[cfg(test)]
mod tests {
    use super::{inside, LastRender, Project, RenderReport};
    use eframe::egui::{Pos2, Rect, Vec2};

    #[test]
    fn view_layout() {
        let avail = Rect::from_min_size(Pos2::ZERO, Vec2::new(1016.0, 616.0));
        // 全体表示: 1000x600 の枠に 1920x1080 が収まる
        let (screen, k) = super::layout(avail, (1920.0, 1080.0), 1.0, &super::PreviewView::default());
        assert!((k - 1000.0 / 1920.0).abs() < 1e-6 && (screen.center() - avail.center()).length() < 1e-3);
        // 等倍(画面の倍率 2 なら 1 シーンピクセル = 0.5 ポイント)、ずれ付き
        let view = super::PreviewView { zoom: Some(1.0), pan: Vec2::new(30.0, -10.0) };
        let (screen, k) = super::layout(avail, (1920.0, 1080.0), 2.0, &view);
        assert_eq!(k, 0.5);
        assert_eq!(screen.center(), avail.center() + Vec2::new(30.0, -10.0));
    }

    #[test]
    fn reuse_last_render() {
        let p = Project::new(utl_core::ProjectSettings::default());
        let mut last = LastRender { project: p.clone(), frame: 3, scale: 0.5, media_generation: 7, report: RenderReport::default() };
        assert!(last.still_valid(&p, 3, 0.5, 7));
        assert!(!last.still_valid(&p, 4, 0.5, 7));
        assert!(!last.still_valid(&p, 3, 1.0, 7));
        assert!(!last.still_valid(&p, 3, 0.5, 8));
        let mut edited = p.clone();
        edited.settings.width += 2;
        assert!(!last.still_valid(&edited, 3, 0.5, 7));
        last.report.waiting = true;
        assert!(!last.still_valid(&p, 3, 0.5, 7));
    }

    #[test]
    fn quad_hit() {
        let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        assert!(inside(&sq, [5.0, 5.0]));
        assert!(!inside(&sq, [11.0, 5.0]));
        // 45° 回転した正方形
        let d = [[5.0, -2.0], [12.0, 5.0], [5.0, 12.0], [-2.0, 5.0]];
        assert!(inside(&d, [5.0, 5.0]));
        assert!(!inside(&d, [0.0, 0.0]));
    }
}
