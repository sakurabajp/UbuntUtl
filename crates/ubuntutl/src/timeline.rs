//! レイヤー型タイムライン(AviUtl 拡張編集風)。

use crate::app::UtlApp;
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use utl_core::{Frame, ObjectId, ObjectKind, MAX_LAYERS};

const LAYER_H: f32 = 22.0;
const HEADER_W: f32 = 100.0;
const RULER_H: f32 = 22.0;
/// オブジェクト端のリサイズ判定幅(px)
const EDGE: f32 = 6.0;

#[derive(Clone, Copy, Debug)]
enum Drag {
    Seek,
    Move { id: ObjectId, grab_frame: f64, grab_layer: i64 },
    ResizeStart { id: ObjectId },
    ResizeEnd { id: ObjectId },
    Midpoint { id: ObjectId, index: usize },
    /// Ctrl+ドラッグでの範囲選択
    Rubber { origin: Pos2 },
}

/// 吸着する距離(px)
const SNAP_PX: f32 = 8.0;
/// 中間点のつかみ判定幅(px)
const MID_GRAB: f32 = 4.0;

pub struct TimelineState {
    /// 1 フレームあたりのピクセル数
    pub px_per_frame: f32,
    /// 左端のフレーム
    pub scroll_frame: f32,
    /// 上端のレイヤー
    pub scroll_layer: f32,
    drag: Option<Drag>,
    /// ポインタ下のレイヤー(ファイルドロップ先に使う)
    pub hover_layer: Option<u32>,
    context_at: Option<(Frame, u32)>,
    /// 右クリックした位置の中間点(削除メニュー用)
    context_mid: Option<(ObjectId, usize)>,
    /// ドラッグ中に吸着したフレーム(ガイド線を描く)
    snap_line: Option<Frame>,
    /// 範囲選択の矩形
    rubber: Option<Rect>,
    /// 表示されているフレーム数・レイヤー数(キーボード操作で選んだものを見える位置へスクロールするため)
    pub view_frames: f32,
    pub view_layers: f32,
    /// 動画・画像のサムネイル((ファイル, 時刻 ms) → テクスチャ)
    thumbs: std::collections::HashMap<(String, i64), egui::TextureHandle>,
}

impl Default for TimelineState {
    fn default() -> Self {
        Self {
            px_per_frame: 4.0,
            scroll_frame: 0.0,
            scroll_layer: 0.0,
            drag: None,
            hover_layer: None,
            context_at: None,
            context_mid: None,
            snap_line: None,
            rubber: None,
            view_frames: 300.0,
            view_layers: 8.0,
            thumbs: Default::default(),
        }
    }
}

/// 座標変換
#[derive(Clone, Copy)]
struct Geo {
    rect: Rect,
    ppf: f32,
    sf: f32,
    sl: f32,
}

impl Geo {
    fn content(&self) -> Rect {
        Rect::from_min_max(self.rect.min + Vec2::new(HEADER_W, RULER_H), self.rect.max)
    }
    fn x_of(&self, f: f64) -> f32 {
        self.rect.left() + HEADER_W + (f as f32 - self.sf) * self.ppf
    }
    fn frame_at(&self, x: f32) -> f64 {
        (self.sf + (x - self.rect.left() - HEADER_W) / self.ppf) as f64
    }
    fn y_of(&self, layer: u32) -> f32 {
        self.rect.top() + RULER_H + (layer as f32 - self.sl) * LAYER_H
    }
    fn layer_at(&self, y: f32) -> i64 {
        (self.sl + (y - self.rect.top() - RULER_H) / LAYER_H).floor() as i64
    }
    fn obj_rect(&self, layer: u32, start: Frame, end: Frame) -> Rect {
        let y = self.y_of(layer);
        Rect::from_min_max(
            Pos2::new(self.x_of(start as f64), y + 1.0),
            Pos2::new(self.x_of((end + 1) as f64), y + LAYER_H - 1.0),
        )
    }
}

fn kind_color(kind: ObjectKind) -> Color32 {
    match kind {
        ObjectKind::Video => Color32::from_rgb(70, 110, 190),
        ObjectKind::Image => Color32::from_rgb(70, 150, 140),
        ObjectKind::Text => Color32::from_rgb(170, 110, 60),
        ObjectKind::Shape => Color32::from_rgb(140, 90, 170),
        ObjectKind::Audio => Color32::from_rgb(80, 150, 80),
        ObjectKind::GroupControl => Color32::from_rgb(150, 150, 60),
        ObjectKind::Camera => Color32::from_rgb(170, 70, 90),
        ObjectKind::Scene => Color32::from_rgb(60, 130, 170),
        ObjectKind::SceneAudio => Color32::from_rgb(60, 140, 110),
        ObjectKind::FilterObject => Color32::from_rgb(120, 120, 160),
        ObjectKind::SceneChange => Color32::from_rgb(160, 100, 140),
        ObjectKind::TimeControl => Color32::from_rgb(170, 130, 60),
        ObjectKind::PrevObject | ObjectKind::PartialFilter => Color32::from_rgb(120, 120, 160),
        ObjectKind::Other => Color32::from_rgb(110, 110, 110),
    }
}

/// ホイール操作を、タイムラインのスクロール量(x: 時間方向、y: レイヤー方向。ピクセル)にする。
/// - マウスホイール: 時間方向。レイヤー名の列の上(`on_header`)か Shift を押しながらならレイヤー方向
/// - タッチパッド(細かい量で届くもの): 縦横そのまま。Shift を押していれば縦横を入れ替える
/// - Ctrl(拡大縮小に使う)を押しているものは除く
fn wheel_scroll(events: &[(egui::MouseWheelUnit, Vec2, egui::Modifiers)], on_header: bool, line: f32, page: f32) -> Vec2 {
    let mut total = Vec2::ZERO;
    for &(unit, delta, mods) in events {
        if mods.command || mods.ctrl {
            continue;
        }
        let (d, touchpad) = match unit {
            egui::MouseWheelUnit::Point => (delta, delta.length() < 8.0),
            egui::MouseWheelUnit::Line => (delta * line, false),
            egui::MouseWheelUnit::Page => (delta * page, false),
        };
        total += if touchpad {
            if mods.shift { Vec2::new(d.y, d.x) } else { d }
        } else {
            // ホイールの回転(と横回転)をまとめて 1 方向にする
            let amount = d.x + d.y;
            if on_header || mods.shift { Vec2::new(0.0, amount) } else { Vec2::new(amount, 0.0) }
        };
    }
    total
}

/// 目盛り間隔(フレーム数)を、ラベル同士が詰まりすぎないように選ぶ
fn tick_step(ppf: f32, fps: f64) -> u64 {
    let fps = fps.round().max(1.0) as u64;
    let candidates = [1, 2, 5, 10, fps, fps * 2, fps * 5, fps * 10, fps * 30, fps * 60, fps * 300, fps * 600, fps * 1800];
    candidates.into_iter().find(|&s| s as f32 * ppf >= 80.0).unwrap_or(fps * 3600)
}

pub fn show(app: &mut UtlApp, ui: &mut egui::Ui) {
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let visuals = ui.visuals().clone();
    let pointer = ui.input(|i| i.pointer.hover_pos());

    // ---- スクロール / ズーム ----
    if resp.hovered() {
        let zoom = ui.input(|i| i.zoom_delta());
        let on_header = pointer.is_some_and(|p| p.x < rect.left() + HEADER_W);
        let (line, page) = (ui.ctx().options(|o| o.input_options.line_scroll_speed), rect.height());
        let wheels: Vec<(egui::MouseWheelUnit, Vec2, egui::Modifiers)> = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel { unit, delta, modifiers } => Some((*unit, *delta, *modifiers)),
                    _ => None,
                })
                .collect()
        });
        let scroll = wheel_scroll(&wheels, on_header, line, page);
        let ts = &mut app.timeline;
        if zoom != 1.0 {
            // ポインタ位置のフレームを固定したまま拡大縮小
            let anchor_x = pointer.map_or(0.0, |p| (p.x - rect.left() - HEADER_W).max(0.0));
            let anchor_f = ts.scroll_frame + anchor_x / ts.px_per_frame;
            ts.px_per_frame = (ts.px_per_frame * zoom).clamp(0.02, 64.0);
            ts.scroll_frame = (anchor_f - anchor_x / ts.px_per_frame).max(0.0);
        }
        ts.scroll_frame = (ts.scroll_frame - scroll.x / ts.px_per_frame).max(0.0);
        ts.scroll_layer = (ts.scroll_layer - scroll.y / LAYER_H).clamp(0.0, (MAX_LAYERS - 1) as f32);
    }
    let geo = Geo {
        rect,
        ppf: app.timeline.px_per_frame,
        sf: app.timeline.scroll_frame,
        sl: app.timeline.scroll_layer,
    };
    let content = geo.content();
    app.timeline.view_frames = content.width() / app.timeline.px_per_frame.max(0.01);
    app.timeline.view_layers = content.height() / LAYER_H;
    crate::keyboard::pane_frame(app, ui, crate::keyboard::Pane::Timeline);
    app.timeline.hover_layer = pointer
        .filter(|p| content.contains(*p))
        .map(|p| geo.layer_at(p.y).clamp(0, MAX_LAYERS as i64 - 1) as u32);

    // ---- 当たり判定 ----
    let hit = |app: &UtlApp, pos: Pos2| -> Option<(ObjectId, Drag)> {
        if !content.contains(pos) {
            return None;
        }
        let layer = geo.layer_at(pos.y);
        app.project.objects().iter().find_map(|o| {
            if o.layer as i64 != layer || app.project.is_locked(o.layer) {
                return None;
            }
            let r = geo.obj_rect(o.layer, o.start, o.end);
            if !(r.left() - 1.0..=r.right() + 1.0).contains(&pos.x) {
                return None;
            }
            if let Some(index) = o.midpoints.iter().position(|&m| (geo.x_of(m as f64) - pos.x).abs() <= MID_GRAB) {
                return Some((o.id, Drag::Midpoint { id: o.id, index }));
            }
            let edge = EDGE.min(r.width() / 3.0);
            let d = if pos.x <= r.left() + edge {
                Drag::ResizeStart { id: o.id }
            } else if pos.x >= r.right() - edge {
                Drag::ResizeEnd { id: o.id }
            } else {
                Drag::Move {
                    id: o.id,
                    grab_frame: geo.frame_at(pos.x) - o.start as f64,
                    grab_layer: layer - o.layer as i64,
                }
            };
            Some((o.id, d))
        })
    };

    // カーソル形状
    if let Some(p) = pointer {
        match app.timeline.drag.or_else(|| hit(app, p).map(|(_, d)| d)) {
            Some(Drag::ResizeStart { .. } | Drag::ResizeEnd { .. } | Drag::Midpoint { .. }) => {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal)
            }
            Some(Drag::Move { .. }) if app.timeline.drag.is_some() => ui.ctx().set_cursor_icon(CursorIcon::Grabbing),
            _ => {}
        }
    }

    // ---- ドラッグ ----
    if resp.drag_started()
        && let Some(origin) = ui.input(|i| i.pointer.press_origin())
    {
        let ctrl = ui.input(|i| i.modifiers.command);
        app.timeline.drag = match hit(app, origin) {
            Some((id, d)) => {
                // 選択済みのものを掴んだら複数選択のまま動かす
                if !app.is_selected(id) {
                    if ctrl {
                        app.toggle_select(id);
                    } else {
                        app.select_only(id);
                    }
                }
                app.selected = Some(id);
                app.begin_edit();
                Some(d)
            }
            None if ctrl && content.contains(origin) => Some(Drag::Rubber { origin }),
            None if origin.x > rect.left() + HEADER_W => Some(Drag::Seek),
            None => None,
        };
    }
    if resp.dragged()
        && let (Some(drag), Some(p)) = (app.timeline.drag, resp.interact_pointer_pos())
    {
        let f = geo.frame_at(p.x);
        // Alt を押している間はスナップしない
        let snapping = !ui.input(|i| i.modifiers.alt);
        let moving: Vec<ObjectId> = match drag {
            Drag::Move { .. } => app.selected_ids(),
            _ => drag_id(drag).into_iter().collect(),
        };
        let snap = Snap::new(app, &moving, snapping, SNAP_PX / geo.ppf);
        let mut snapped = None;
        match drag {
            Drag::Seek => {
                let target = f.max(0.0).round() as Frame;
                if target != app.frame {
                    app.seek(target);
                    app.scrub_audio();
                }
            }
            Drag::Move { id, grab_frame, grab_layer } => {
                if let Some(o) = app.project.get(id) {
                    let len = o.end - o.start;
                    let raw = (f - grab_frame).round().max(0.0) as i64;
                    // 先頭と末尾のどちらか近い方を吸着させる
                    let (start, line) = match (snap.find(raw), snap.find(raw + len as i64 + 1)) {
                        (Some((_, da)), Some((b, db))) if db < da => (b - len as i64 - 1, Some(b)),
                        (Some((a, _)), _) => (a, Some(a)),
                        (None, Some((b, _))) => (b - len as i64 - 1, Some(b)),
                        (None, None) => (raw, None),
                    };
                    let start = start.max(0);
                    let layer = (geo.layer_at(p.y) - grab_layer).clamp(0, MAX_LAYERS as i64 - 1);
                    // 選択中の全オブジェクトを同じだけ動かす。置けなければフレームだけ / レイヤーだけを試す
                    let (df, dl) = (start - o.start as i64, layer - o.layer as i64);
                    let ids = if moving.contains(&id) { moving.clone() } else { vec![id] };
                    if let Some(&(df2, dl2)) = [(df, dl), (df, 0), (0, dl)].iter().find(|(f, l)| (*f, *l) != (0, 0) && app.can_move_many(&ids, *f, *l)) {
                        app.move_many(&ids, df2, dl2);
                        snapped = line.filter(|_| df2 == df).map(|l| l as Frame);
                    }
                }
            }
            Drag::ResizeStart { id } => {
                if let Some(o) = app.project.get(id) {
                    let raw = f.round().max(0.0) as i64;
                    let (s, line) = snap.find(raw).map_or((raw, None), |(v, _)| (v, Some(v)));
                    let s = (s.max(0) as Frame).min(o.end);
                    if app.project.can_place(o.layer, s, o.end, Some(id)) {
                        let o = app.project.get_mut(id).unwrap();
                        let end = o.end;
                        o.set_range(s, end);
                        snapped = line.map(|l| l as Frame);
                    }
                }
            }
            Drag::ResizeEnd { id } => {
                if let Some(o) = app.project.get(id) {
                    let raw = f.round() as i64;
                    let (edge, line) = snap.find(raw).map_or((raw, None), |(v, _)| (v, Some(v)));
                    let e = ((edge - 1).max(o.start as i64)) as Frame;
                    if app.project.can_place(o.layer, o.start, e, Some(id)) {
                        let o = app.project.get_mut(id).unwrap();
                        let start = o.start;
                        o.set_range(start, e);
                        snapped = line.map(|l| l as Frame);
                    }
                }
            }
            Drag::Rubber { origin } => {
                app.timeline.rubber = Some(Rect::from_two_pos(origin, p).intersect(content));
            }
            Drag::Midpoint { id, index } => {
                let raw = f.round().max(0.0) as i64;
                let (m, line) = snap.find(raw).map_or((raw, None), |(v, _)| (v, Some(v)));
                if let Some(o) = app.project.get_mut(id)
                    && o.move_midpoint(index, m.max(0) as Frame)
                {
                    snapped = line.map(|l| l as Frame);
                }
            }
        }
        app.timeline.snap_line = snapped;
    }
    if resp.drag_stopped() {
        // 範囲選択: 矩形にかかったオブジェクトを選択に加える
        if let Some(r) = app.timeline.rubber.take() {
            let ids: Vec<ObjectId> = app
                .project
                .objects()
                .iter()
                .filter(|o| !app.project.is_locked(o.layer) && geo.obj_rect(o.layer, o.start, o.end).intersects(r))
                .map(|o| o.id)
                .collect();
            app.add_to_selection(ids);
        }
        app.timeline.drag = None;
        app.timeline.snap_line = None;
    }

    // ---- クリック ----
    if resp.clicked()
        && let Some(p) = resp.interact_pointer_pos()
    {
        let ctrl = ui.input(|i| i.modifiers.command);
        match hit(app, p) {
            Some((id, _)) if ctrl => app.toggle_select(id),
            Some((id, _)) => app.select_only(id),
            None if p.x > rect.left() + HEADER_W => {
                if content.contains(p) && !ctrl {
                    app.clear_selection();
                }
                app.seek(geo.frame_at(p.x).max(0.0).round() as Frame);
            }
            None => {}
        }
    }
    if resp.secondary_clicked()
        && let Some(p) = resp.interact_pointer_pos()
    {
        app.timeline.context_mid = None;
        if let Some((id, d)) = hit(app, p) {
            if !app.is_selected(id) {
                app.select_only(id);
            }
            app.selected = Some(id);
            if let Drag::Midpoint { id, index } = d {
                app.timeline.context_mid = Some((id, index));
            }
        }
        let layer = geo.layer_at(p.y).clamp(0, MAX_LAYERS as i64 - 1) as u32;
        app.timeline.context_at = Some((geo.frame_at(p.x).max(0.0).round() as Frame, layer));
    }
    resp.context_menu(|ui| context_menu(app, ui));

    // ---- 描画 ----
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);

    let first_layer = geo.sl.floor().max(0.0) as u32;
    let last_layer = ((geo.sl + content.height() / LAYER_H).ceil() as u32).min(MAX_LAYERS);
    let layer_painter = painter.with_clip_rect(Rect::from_min_max(
        Pos2::new(rect.left(), content.top()),
        rect.max,
    ));
    for l in first_layer..last_layer {
        let y = geo.y_of(l);
        let row = Rect::from_min_max(Pos2::new(content.left(), y), Pos2::new(rect.right(), y + LAYER_H));
        if l % 2 == 1 {
            layer_painter.rect_filled(row, 0.0, visuals.faint_bg_color);
        }
        let head = Rect::from_min_max(Pos2::new(rect.left(), y), Pos2::new(content.left(), y + LAYER_H));
        layer_painter.rect_filled(head, 0.0, visuals.panel_fill);
        let state = app.project.layers.get(&l).cloned().unwrap_or_default();
        if state.hidden {
            layer_painter.rect_filled(row, 0.0, Color32::from_black_alpha(90));
        }
        let name = if state.name.is_empty() { format!("Layer {}", l + 1) } else { state.name.lines().next().unwrap_or("").to_string() };
        let text_color = if state.hidden { visuals.weak_text_color() } else { visuals.text_color() };
        layer_painter.with_clip_rect(head.intersect(Rect::from_min_max(head.min, Pos2::new(head.right() - 36.0, head.bottom()))))
            .text(head.left_center() + Vec2::new(6.0, 0.0), Align2::LEFT_CENTER, name, FontId::proportional(12.0), text_color);

        // 表示切替(●/○)とロック(鍵)のボタン
        let eye = Rect::from_center_size(Pos2::new(head.right() - 26.0, head.center().y), Vec2::splat(14.0));
        let lock = Rect::from_center_size(Pos2::new(head.right() - 9.0, head.center().y), Vec2::splat(14.0));
        if head.top() >= content.top() - 1.0 {
            // 見出しのダブルクリックで名前を変更(表示・ロックのボタンより先に登録し、ボタンを優先させる)
            let head_resp = ui.interact(head, ui.id().with(("layer_head", l)), Sense::click()).on_hover_text("ダブルクリックで名前を変更 / 右クリックでレイヤーの操作");
            if head_resp.double_clicked() {
                app.dialogs.layer_name = Some((l, state.name.clone()));
            }
            if head_resp.secondary_clicked() {
                app.timeline.context_at = Some((app.frame, l));
            }
            head_resp.context_menu(|ui| context_menu(app, ui));
            let eye_resp = ui.interact(eye, ui.id().with(("layer_eye", l)), Sense::click()).on_hover_text(if state.hidden { "表示する" } else { "非表示にする(プレビュー・音声・出力から除外)" });
            let lock_resp = ui.interact(lock, ui.id().with(("layer_lock", l)), Sense::click()).on_hover_text(if state.locked { "ロックを解除" } else { "ロックする(選択・編集できなくする)" });
            if eye_resp.clicked() {
                app.single_edit_pub();
                app.project.update_layer(l, |st| st.hidden = !st.hidden);
            }
            if lock_resp.clicked() {
                app.single_edit_pub();
                app.project.update_layer(l, |st| st.locked = !st.locked);
                if app.selected.and_then(|id| app.project.get(id)).is_some_and(|o| o.layer == l) {
                    app.selected = None;
                }
            }
            let fg = visuals.text_color();
            if state.hidden {
                layer_painter.circle_stroke(eye.center(), 4.5, Stroke::new(1.2, visuals.weak_text_color()));
            } else {
                layer_painter.circle_filled(eye.center(), 4.5, fg);
            }
            // 鍵: 本体の四角と、上のつる
            let body = Rect::from_center_size(lock.center() + Vec2::new(0.0, 2.0), Vec2::new(9.0, 6.0));
            let lock_color = if state.locked { Color32::from_rgb(255, 180, 60) } else { visuals.weak_text_color() };
            if state.locked {
                layer_painter.rect_filled(body, 1.0, lock_color);
            } else {
                layer_painter.rect_stroke(body, 1.0, Stroke::new(1.2, lock_color), StrokeKind::Inside);
            }
            layer_painter.circle_stroke(body.center_top() + Vec2::new(0.0, -1.0), 2.8, Stroke::new(1.2, lock_color));
        }
        layer_painter.hline(rect.x_range(), y + LAYER_H, Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color));
    }

    // オブジェクト
    let obj_painter = painter.with_clip_rect(content);
    let (view_f0, view_f1) = (geo.frame_at(content.left()), geo.frame_at(content.right()));
    let visible = |o: &utl_core::TimelineObject| {
        !(o.layer < first_layer || o.layer >= last_layer || (o.end + 1) as f64 <= view_f0 || o.start as f64 >= view_f1)
    };
    // 見えている動画・画像のサムネイル(作るのに app を書き換えるので、描く前にまとめて用意する)
    let thumb_targets: Vec<utl_core::TimelineObject> =
        app.project.objects().iter().filter(|o| visible(o) && matches!(o.kind(), ObjectKind::Video | ObjectKind::Image)).cloned().collect();
    let thumbs: std::collections::HashMap<ObjectId, egui::TextureHandle> =
        thumb_targets.iter().filter_map(|o| thumbnail(app, ui.ctx(), o).map(|t| (o.id, t))).collect();
    for o in app.project.objects() {
        if o.layer < first_layer || o.layer >= last_layer || (o.end + 1) as f64 <= view_f0 || o.start as f64 >= view_f1 {
            continue;
        }
        let r = geo.obj_rect(o.layer, o.start, o.end);
        let primary = app.selected == Some(o.id);
        let selected = app.is_selected(o.id);
        let mut fill = kind_color(o.kind());
        if app.project.is_hidden(o.layer) {
            fill = fill.gamma_multiply(0.35);
        } else if app.project.is_locked(o.layer) {
            fill = fill.gamma_multiply(0.7);
        }
        obj_painter.rect_filled(r, 3.0, fill);
        let stroke = if primary {
            Stroke::new(2.5, Color32::from_rgb(255, 220, 80))
        } else if selected {
            Stroke::new(2.0, Color32::from_rgb(255, 235, 150))
        } else {
            Stroke::new(1.0, Color32::from_black_alpha(120))
        };
        obj_painter.rect_stroke(r, 3.0, stroke, StrokeKind::Inside);
        // 音声の波形。選択中は名前を出さずに、波形を濃く大きく描いて見やすくする
        let focus_wave = o.audio && selected;
        if o.audio {
            draw_waveform(app, o, &geo, &obj_painter, r.intersect(content), focus_wave);
        }
        // 中間点(画面内のものだけ。走行ログ由来のオブジェクトは数千個の中間点を持つことがある)
        for &m in &o.midpoints {
            if (m as f64) < view_f0 - 1.0 || (m as f64) > view_f1 + 1.0 {
                continue;
            }
            let x = geo.x_of(m as f64);
            obj_painter.vline(x, r.y_range(), Stroke::new(1.5, Color32::from_white_alpha(200)));
            let top = Pos2::new(x, r.top());
            obj_painter.add(egui::Shape::convex_polygon(
                vec![top + Vec2::new(-4.0, 0.0), top + Vec2::new(4.0, 0.0), top + Vec2::new(0.0, 5.0)],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
        // 動画・画像は先頭のサムネイルを左端に出す(幅に余裕があるときだけ)
        let mut label_x = r.left().max(content.left()) + 4.0;
        if let Some(tex) = thumbs.get(&o.id) {
            let th = r.height() - 4.0;
            let tw = th * tex.aspect_ratio();
            if r.width() > tw * 2.5 {
                let tr = Rect::from_min_size(Pos2::new(r.left() + 2.0, r.top() + 2.0), Vec2::new(tw, th));
                obj_painter.with_clip_rect(r.intersect(content)).image(tex.id(), tr, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                label_x = label_x.max(tr.right() + 4.0);
            }
        }
        if focus_wave {
            continue;
        }
        let label_painter = obj_painter.with_clip_rect(r.intersect(content).shrink(2.0));
        let label = match o.group {
            Some(g) => format!("[G{g}] {}", o.display_name()),
            None => o.display_name(),
        };
        label_painter.text(
            Pos2::new(label_x, r.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    }

    // ルーラー
    let ruler = Rect::from_min_max(Pos2::new(content.left(), rect.top()), Pos2::new(rect.right(), content.top()));
    painter.rect_filled(ruler, 0.0, visuals.panel_fill);
    painter.rect_filled(
        Rect::from_min_max(rect.min, Pos2::new(content.left(), content.top())),
        0.0,
        visuals.panel_fill,
    );
    let rate = app.project.settings.rate;
    let step = tick_step(geo.ppf, rate.fps());
    let ruler_painter = painter.with_clip_rect(ruler);
    let mut f = (view_f0.max(0.0) as u64 / step) * step;
    while (f as f64) < view_f1 {
        let x = geo.x_of(f as f64);
        ruler_painter.vline(x, ruler.bottom() - 8.0..=ruler.bottom(), Stroke::new(1.0, visuals.text_color()));
        ruler_painter.text(
            Pos2::new(x + 3.0, ruler.top() + 2.0),
            Align2::LEFT_TOP,
            rate.timecode(f),
            FontId::monospace(10.0),
            visuals.weak_text_color(),
        );
        f += step;
    }

    // マーカー(ルーラーに三角と名前、タイムラインに細い線)
    for (&m, name) in app.project.markers.range(view_f0.max(0.0) as Frame..=view_f1.max(0.0) as Frame) {
        let x = geo.x_of(m as f64);
        let color = Color32::from_rgb(120, 220, 140);
        ruler_painter.add(egui::Shape::convex_polygon(
            vec![Pos2::new(x - 5.0, ruler.bottom() - 9.0), Pos2::new(x + 5.0, ruler.bottom() - 9.0), Pos2::new(x, ruler.bottom())],
            color,
            Stroke::NONE,
        ));
        if !name.is_empty() {
            ruler_painter.text(Pos2::new(x + 6.0, ruler.bottom() - 2.0), Align2::LEFT_BOTTOM, name, FontId::proportional(11.0), color);
        }
        painter.with_clip_rect(content).vline(x, content.y_range(), Stroke::new(1.0, color.gamma_multiply(0.5)));
    }

    // 範囲選択の矩形
    if let Some(r) = app.timeline.rubber {
        painter.rect(r, 0.0, Color32::from_rgba_unmultiplied(80, 160, 255, 30), Stroke::new(1.0, Color32::from_rgb(80, 160, 255)), StrokeKind::Inside);
    }

    // スナップのガイド線
    if let Some(f) = app.timeline.snap_line {
        let x = geo.x_of(f as f64);
        painter.vline(x, content.y_range(), Stroke::new(1.0, Color32::from_rgb(80, 200, 255)));
    }

    // 現在フレーム
    let cx = geo.x_of(app.frame as f64);
    if cx >= content.left() && cx <= rect.right() {
        painter.vline(cx, rect.top()..=rect.bottom(), Stroke::new(1.5, Color32::from_rgb(230, 60, 60)));
    }

    // 再生中はカーソルが画面外に出たら追従
    if app.is_playing() && (cx > rect.right() - 20.0 || cx < content.left()) {
        app.timeline.scroll_frame = app.frame as f32;
    }
}

fn context_menu(app: &mut UtlApp, ui: &mut egui::Ui) {
    let at = app.timeline.context_at;
    ui.menu_button("ここに追加", |ui| {
        for kind in [
            ObjectKind::Text,
            ObjectKind::Shape,
            ObjectKind::Scene,
            ObjectKind::SceneAudio,
            ObjectKind::SceneChange,
            ObjectKind::TimeControl,
            ObjectKind::PartialFilter,
            ObjectKind::PrevObject,
            ObjectKind::GroupControl,
            ObjectKind::Camera,
        ] {
            if ui.button(kind.label()).clicked() {
                let (f, l) = at.unwrap_or((app.frame, 0));
                app.add_object(kind, f, Some(l), None);
                ui.close();
            }
        }
        ui.menu_button("フィルタオブジェクト", |ui| {
            for def in utl_core::registry::effects(false).chain(utl_core::registry::effects(true)) {
                if ui.button(def.name).clicked() {
                    let (f, l) = at.unwrap_or((app.frame, 0));
                    app.add_filter_object(def.name, f, Some(l));
                    ui.close();
                }
            }
        });
        ui.weak("動画・画像・音声はファイルをドロップ");
    });
    ui.separator();
    let has_sel = app.selected.is_some();
    // 中間点
    let at_frame = at.map(|(f, _)| f);
    let can_add = app.selected.and_then(|id| app.project.get(id)).zip(at_frame).is_some_and(|(o, f)| f > o.start && f <= o.end);
    if ui.add_enabled(can_add, egui::Button::new("ここに中間点を追加")).clicked() {
        if let (Some(id), Some(f)) = (app.selected, at_frame) {
            app.add_midpoint(id, f);
        }
        ui.close();
    }
    let mid = app.timeline.context_mid;
    if ui.add_enabled(mid.is_some(), egui::Button::new("中間点を削除")).clicked() {
        if let Some((id, index)) = mid {
            app.remove_midpoint(id, index);
        }
        ui.close();
    }
    ui.separator();
    let videos = app.selected_video_paths();
    if !videos.is_empty() {
        let done = videos.iter().all(|p| app.proxies.has_proxy(p));
        if ui.add_enabled(!done, egui::Button::new(if done { "プロキシ作成済み" } else { "プロキシを作成" })).clicked() {
            app.create_proxies(videos);
            ui.close();
        }
        ui.separator();
    }
    if ui.add_enabled(has_sel, egui::Button::new("現在フレームで分割")).clicked() {
        app.split_selected();
        ui.close();
    }
    if ui.add_enabled(has_sel, egui::Button::new("削除")).clicked() {
        app.delete_selected();
        ui.close();
    }
    if ui.add_enabled(has_sel, egui::Button::new("削除して詰める (Shift+Delete)")).clicked() {
        app.ripple_delete_selected();
        ui.close();
    }
    ui.separator();
    let marker_at = at.map(|(f, _)| f).unwrap_or(app.frame);
    let near = app.project.markers.keys().copied().find(|&m| m.abs_diff(marker_at) <= 2);
    match near {
        Some(m) => {
            if ui.button("マーカーの名前を変更…").clicked() {
                app.dialogs.marker_name = Some((m, app.project.markers.get(&m).cloned().unwrap_or_default()));
                ui.close();
            }
            if ui.button("マーカーを削除").clicked() {
                app.single_edit_pub();
                app.project.markers.remove(&m);
                ui.close();
            }
        }
        None => {
            if ui.button("ここにマーカーを追加 (M)").clicked() {
                app.single_edit_pub();
                app.project.toggle_marker(marker_at);
                ui.close();
            }
        }
    }
    ui.separator();
    if ui.add_enabled(has_sel, egui::Button::new("エイリアスとして保存…")).clicked() {
        let name = app.selected.and_then(|id| app.project.get(id)).map(|o| o.display_name()).unwrap_or_default();
        app.dialogs.preset_name = Some(name.chars().take(30).collect());
        ui.close();
    }
    let list = crate::presets::list(&crate::presets::default_dir());
    if !list.is_empty() {
        ui.menu_button("エイリアスを追加", |ui| {
            for (name, path) in &list {
                if ui.button(name).clicked() {
                    if let Some((f, _)) = at {
                        app.seek(f);
                    }
                    app.add_preset(path);
                    ui.close();
                }
            }
        });
        ui.add_enabled_ui(has_sel, |ui| {
            ui.menu_button("選択中に装飾を適用", |ui| {
                for (name, path) in &list {
                    if ui.button(name).clicked() {
                        app.apply_preset_style(path);
                        ui.close();
                    }
                }
            })
        });
    }
    if let Some((_, layer)) = at {
        ui.separator();
        ui.menu_button(format!("レイヤー {}", layer + 1), |ui| {
            if ui.button("名前を変更…").clicked() {
                let name = app.project.layers.get(&layer).map(|l| l.name.clone()).unwrap_or_default();
                app.dialogs.layer_name = Some((layer, name));
                ui.close();
            }
            if ui.button("ここにレイヤーを挿入").clicked() {
                app.insert_layer(layer);
                ui.close();
            }
            if ui.button("このレイヤーを削除(オブジェクトごと)").clicked() {
                app.delete_layer(layer);
                ui.close();
            }
        });
    }
}

fn drag_id(d: Drag) -> Option<ObjectId> {
    match d {
        Drag::Seek | Drag::Rubber { .. } => None,
        Drag::Move { id, .. } | Drag::ResizeStart { id } | Drag::ResizeEnd { id } | Drag::Midpoint { id, .. } => Some(id),
    }
}

/// スナップ先(他オブジェクトの端・中間点、現在フレーム、先頭)
struct Snap {
    targets: Vec<i64>,
    /// 吸着する距離(フレーム)
    range: f32,
}

impl Snap {
    fn new(app: &UtlApp, ignore: &[ObjectId], enabled: bool, range: f32) -> Self {
        let mut targets = Vec::new();
        if enabled {
            targets.push(0);
            targets.push(app.frame as i64);
            targets.extend(app.project.markers.keys().map(|&m| m as i64));
            for o in app.project.objects() {
                if ignore.contains(&o.id) {
                    continue;
                }
                targets.push(o.start as i64);
                targets.push(o.end as i64 + 1);
                targets.extend(o.midpoints.iter().map(|&m| m as i64));
            }
        }
        Self { targets, range }
    }

    /// `frame` の近くにスナップ先があれば、その位置と距離を返す
    fn find(&self, frame: i64) -> Option<(i64, i64)> {
        self.targets
            .iter()
            .map(|&t| (t, (t - frame).abs()))
            .filter(|&(_, d)| d as f32 <= self.range)
            .min_by_key(|&(_, d)| d)
    }
}

/// オブジェクト先頭のサムネイル。まだ無ければデコードを頼み、届いたら小さなテクスチャにする
fn thumbnail(app: &mut UtlApp, ctx: &egui::Context, o: &utl_core::TimelineObject) -> Option<egui::TextureHandle> {
    use utl_core::Value;
    let src = o.source()?;
    let path = src.get("file").and_then(Value::as_str).filter(|p| !p.is_empty())?.to_string();
    let secs = if o.kind() == ObjectKind::Video {
        src.get("再生位置").and_then(Value::as_f64).unwrap_or(0.0).max(0.0)
    } else {
        0.0
    };
    let key = (path.clone(), (secs * 1000.0).round() as i64);
    if let Some(t) = app.timeline.thumbs.get(&key) {
        return Some(t.clone());
    }
    if app.media.error(std::path::Path::new(&path)).is_some() {
        return None;
    }
    // サムネイル用のスロット(プレビューのデコーダと混ざらないように)
    let slot = key.0.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)) | (1 << 62);
    let f = app.media.get(slot, std::path::Path::new(&path), secs).filter(|f| (f.time - secs).abs() < 0.2 || o.kind() == ObjectKind::Image)?;
    // 高さ 40px 程度に縮小する(近傍の画素を取る)
    let th = 40u32.min(f.height.max(1));
    let tw = ((f.width as f32 * th as f32 / f.height.max(1) as f32).round() as u32).max(1);
    let mut px = Vec::with_capacity((tw * th * 4) as usize);
    for y in 0..th {
        let sy = (y * f.height / th).min(f.height - 1);
        for x in 0..tw {
            let sx = (x * f.width / tw).min(f.width - 1);
            let i = ((sy * f.width + sx) * 4) as usize;
            px.extend_from_slice(&f.rgba[i..i + 4]);
        }
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &px);
    let tex = ctx.load_texture(format!("thumb:{}:{}", key.0, key.1), image, egui::TextureOptions::LINEAR);
    // 古いものから捨てて、数を抑える
    if app.timeline.thumbs.len() > 256 {
        app.timeline.thumbs.clear();
    }
    app.timeline.thumbs.insert(key, tex.clone());
    Some(tex)
}

/// 音声オブジェクトに波形を描く(1 ピクセル列ごとに、その範囲のピークの最大を縦線で)。
/// `focus` なら(選択中)、背景を暗くし、見えている範囲の最大が高さいっぱいになるよう拡大して濃く描く
fn draw_waveform(app: &UtlApp, o: &utl_core::TimelineObject, geo: &Geo, painter: &egui::Painter, visible: Rect, focus: bool) {
    use utl_core::Value;
    let Some(src) = o.source() else { return };
    let Some(path) = src.get("file").and_then(Value::as_str).filter(|p| !p.is_empty()) else { return };
    let clip = app.audio_library.clip(std::path::Path::new(path));
    let Some(peaks) = clip.peaks() else {
        // デコード中: 終わったら描けるように少し後で再描画する
        if clip.error().is_none() {
            painter.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        return;
    };
    if peaks.is_empty() || visible.width() < 1.0 {
        return;
    }
    let num = |key: &str, d: f64| match src.get(key) {
        Some(Value::Track(t)) => t.start,
        Some(v) => v.as_f64().unwrap_or(d),
        None => d,
    };
    let offset = num("再生位置", 0.0);
    let speed = num("再生速度", 100.0) / 100.0;
    let looped = matches!(src.get("ループ再生"), Some(Value::Bool(true)));
    let fps = app.project.settings.rate.fps();
    let block_secs = utl_audio::PEAK_BLOCK as f64 / clip.rate as f64;
    let dur = peaks.len() as f64 * block_secs;
    // タイムライン上の位置 → 素材内のピーク番号
    let index_at = |x: f32| -> Option<f64> {
        let local = (geo.frame_at(x) - o.start as f64) / fps;
        let mut t = offset + local * speed;
        if looped && dur > 0.0 {
            t = t.rem_euclid(dur);
        }
        (t >= 0.0).then_some(t / block_secs)
    };
    let (cy, half) = (visible.center().y, visible.height() / 2.0 - if focus { 3.0 } else { 2.0 });
    let color = if focus {
        // 枠線の内側を暗くして、波形を目立たせる
        painter.rect_filled(visible.shrink(2.5), 2.0, Color32::from_black_alpha(110));
        Color32::from_rgb(170, 255, 200)
    } else {
        Color32::from_white_alpha(110)
    };
    // 1 ピクセル列ごとのピーク
    let mut cols = Vec::new();
    let mut x = visible.left().floor();
    while x < visible.right() {
        if let (Some(a), Some(b)) = (index_at(x), index_at(x + 1.0)) {
            let (i0, i1) = (a.min(b) as usize, (a.max(b).ceil() as usize).max(a.min(b) as usize + 1));
            let peak = peaks.get(i0..i1.min(peaks.len())).map_or(0.0, |s| s.iter().fold(0.0f32, |m, v| m.max(*v)));
            if peak > 0.0 {
                cols.push((x, peak.min(1.0)));
            }
        }
        x += 1.0;
    }
    let gain = if focus {
        let max = cols.iter().fold(0.0f32, |m, (_, p)| m.max(*p));
        if max > 0.0 { (1.0 / max).min(8.0) } else { 1.0 }
    } else {
        1.0
    };
    for (x, peak) in cols {
        let h = ((peak * gain).min(1.0) * half).max(0.5);
        painter.vline(x + 0.5, (cy - h)..=(cy + h), Stroke::new(1.0, color));
    }
}

#[cfg(test)]
mod wheel_tests {
    use super::*;
    use egui::{Modifiers, MouseWheelUnit};

    #[test]
    fn wheel_scrolls_time_and_layers() {
        let line = 40.0;
        let down = |m| [(MouseWheelUnit::Line, Vec2::new(0.0, -1.0), m)];
        // タイムライン上のホイール → 時間方向(下に回すと右へ進む)
        assert_eq!(wheel_scroll(&down(Modifiers::NONE), false, line, 300.0), Vec2::new(-40.0, 0.0));
        // Shift またはレイヤー名の列の上 → レイヤー方向
        assert_eq!(wheel_scroll(&down(Modifiers::SHIFT), false, line, 300.0), Vec2::new(0.0, -40.0));
        assert_eq!(wheel_scroll(&down(Modifiers::NONE), true, line, 300.0), Vec2::new(0.0, -40.0));
        // Ctrl は拡大縮小なので動かさない
        assert_eq!(wheel_scroll(&down(Modifiers::CTRL), false, line, 300.0), Vec2::ZERO);
        // タッチパッドは縦横そのまま
        let pad = [(MouseWheelUnit::Point, Vec2::new(2.0, -3.0), Modifiers::NONE)];
        assert_eq!(wheel_scroll(&pad, false, line, 300.0), Vec2::new(2.0, -3.0));
    }
}
