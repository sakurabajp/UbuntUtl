//! キーボード操作モード: ノートパソコンでマウス(トラックパッド)をほとんど使わずに編集する。
//!
//! 画面を「タイムライン」と「プロパティ」の 2 つの面に分け、Tab で切り替える。
//! - タイムライン: ←→ フレーム移動、[ ] 同じレイヤーの前後のオブジェクト、↑↓ 上下のレイヤーのオブジェクト、
//!   Alt+矢印 で選択オブジェクトを移動、Insert でテキストを追加、Enter でプロパティへ
//! - プロパティ: ↑↓ 項目の移動、←→ 値の増減(Shift ×10・Alt ×0.1)、Enter で直接入力、Esc で戻る
//! - どこでも: T で選択中のテキストの入力欄へ、F1 で操作の一覧、F2 でモードの切り替え

use crate::app::UtlApp;
use eframe::egui::{self, Key, Modifiers};
use utl_core::registry::{self, ParamKind};
use utl_core::{Frame, ObjectId, ObjectKind, TimelineObject, Value};

/// キーボードが効く面
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    Timeline,
    Properties,
}

/// トラックのどの値を操作するか
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// 移動しない値(トラックの移動無し・数値・チェックなど)
    Value,
    /// 移動するトラックの、現在の区間の開始値・終了値
    Start,
    End,
}

/// プロパティの 1 項目
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub filter: usize,
    pub key: String,
    pub part: Part,
}

#[derive(Default)]
pub struct KeyboardState {
    pub pane: Pane,
    /// プロパティで選んでいる項目
    pub row: usize,
    /// 直接入力の画面(項目, 入力中の文字)
    pub input: Option<(Row, String)>,
    /// この (オブジェクト, フィルタ) のテキスト欄に入力のフォーカスを移す
    pub focus_text: Option<(ObjectId, usize)>,
    pub help: bool,
    /// 続けて同じ項目を増減しているあいだは、Undo を 1 つにまとめる
    last_adjust: Option<(ObjectId, Row)>,
}

/// オブジェクトの操作できる項目(プロパティの表示順)
pub fn rows(obj: &TimelineObject) -> Vec<Row> {
    let mut v = Vec::new();
    for (fi, f) in obj.filters.iter().enumerate() {
        for (key, value) in &f.params {
            let row = |part| Row { filter: fi, key: key.clone(), part };
            match value {
                Value::Track(t) if t.motion != utl_core::Motion::Fixed => {
                    v.push(row(Part::Start));
                    v.push(row(Part::End));
                }
                Value::Raw(_) => {}
                _ => v.push(row(Part::Value)),
            }
        }
    }
    v
}

/// 値の増減の刻み(Shift で 10 倍、Alt で 1/10)
fn step(mods: Modifiers) -> f64 {
    if mods.shift {
        10.0
    } else if mods.alt {
        0.1
    } else {
        1.0
    }
}

/// 項目 `row` の値を `delta`(刻み数)だけ変える。区間 `seg` は中間点のある移動トラック用。変えたら true
pub fn adjust(obj: &mut TimelineObject, row: &Row, seg: usize, delta: f64) -> bool {
    let Some(f) = obj.filters.get_mut(row.filter) else { return false };
    let kind = f.def().and_then(|d| d.param(&row.key)).map(|p| p.kind);
    let choices = registry::choices(&f.name, &row.key);
    let Some(value) = f.get_mut(&row.key) else { return false };
    match value {
        Value::Track(t) => {
            let (min, max, decimals) = match kind {
                Some(ParamKind::Track { min, max, decimals }) => (min, max, decimals.max(2)),
                _ => (-1e9, 1e9, 2),
            };
            let seg = seg.min(t.mids.len());
            let i = match row.part {
                Part::Value => 0,
                Part::Start => seg,
                Part::End => seg + 1,
            };
            let v = (t.point(i) + delta).clamp(min, max);
            let unit = 10f64.powi(i32::from(decimals));
            *t.point_mut(i) = (v * unit).round() / unit;
            if t.motion == utl_core::Motion::Fixed {
                // 移動しない値は全ての点を同じにしておく
                let s = t.start;
                t.end = s;
                t.mids.iter_mut().for_each(|m| *m = s);
            }
            true
        }
        Value::Int(i) => {
            let (min, max) = match (choices, kind) {
                (Some(names), _) => (0, names.len() as i64 - 1),
                (None, Some(ParamKind::Int { min, max })) => (min, max),
                _ => (i64::MIN, i64::MAX),
            };
            let d = delta.signum() as i64 * (delta.abs().max(1.0) as i64);
            // 選択肢は端で反対側へ回る
            *i = match choices {
                Some(_) if *i + d > max => min,
                Some(_) if *i + d < min => max,
                _ => i.saturating_add(d).clamp(min, max),
            };
            true
        }
        Value::Bool(b) => {
            *b = !*b;
            true
        }
        _ => false,
    }
}

/// 直接入力の初期値
pub fn current_text(obj: &TimelineObject, row: &Row, seg: usize) -> String {
    let Some(v) = obj.filters.get(row.filter).and_then(|f| f.get(&row.key)) else { return String::new() };
    match v {
        Value::Track(t) => {
            let seg = seg.min(t.mids.len());
            let i = match row.part {
                Part::Value => 0,
                Part::Start => seg,
                Part::End => seg + 1,
            };
            utl_core::value::format_num(t.point(i), 2)
        }
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Color(c) => c.to_hex(),
        Value::Text(s) | Value::Str(s) | Value::Path(s) | Value::Raw(s) => s.clone(),
    }
}

/// 直接入力した文字で値を置き換える。読めなければ Err(理由)
pub fn set_from_text(obj: &mut TimelineObject, row: &Row, seg: usize, text: &str) -> Result<(), String> {
    let num = || text.trim().parse::<f64>().map_err(|_| format!("数値を入力してください: {text}"));
    let (is_track, choices) = {
        let f = obj.filters.get(row.filter).ok_or("項目がありません")?;
        (matches!(f.get(&row.key), Some(Value::Track(_))), registry::choices(&f.name, &row.key))
    };
    if is_track {
        // トラックは増減と同じ処理(範囲の制限・移動しない値の点をそろえる)で設定する
        let current = current_text(obj, row, seg).parse::<f64>().unwrap_or(0.0);
        adjust(obj, row, seg, num()? - current);
        return Ok(());
    }
    let value = obj.filters.get_mut(row.filter).and_then(|f| f.get_mut(&row.key)).ok_or("項目がありません")?;
    match value {
        Value::Int(i) => {
            // 選択肢は名前でも入力できる
            *i = match choices.and_then(|names| names.iter().position(|n| *n == text.trim())) {
                Some(k) => k as i64,
                None => num()?.round() as i64,
            };
        }
        Value::Bool(b) => *b = matches!(text.trim(), "1" | "on" | "true" | "はい"),
        Value::Color(c) => {
            *c = utl_core::Color::parse_hex(text.trim().trim_start_matches('#')).ok_or("色は 16 進 6 桁で入力してください(例 ff0000)")?
        }
        Value::Text(s) | Value::Str(s) | Value::Path(s) | Value::Raw(s) => *s = text.to_string(),
        Value::Track(_) => {}
    }
    Ok(())
}

/// 同じレイヤーで、`obj` の前(dir < 0)/ 後(dir > 0)にあるオブジェクト
pub fn neighbor_on_layer(objs: &[TimelineObject], obj: &TimelineObject, dir: i32) -> Option<ObjectId> {
    let same = objs.iter().filter(|o| o.layer == obj.layer && o.id != obj.id);
    if dir < 0 {
        same.filter(|o| o.start < obj.start).max_by_key(|o| o.start).map(|o| o.id)
    } else {
        same.filter(|o| o.start > obj.start).min_by_key(|o| o.start).map(|o| o.id)
    }
}

/// `from` のレイヤーから上(dir < 0)/ 下(dir > 0)へ探して、最初にオブジェクトのあるレイヤーの、
/// `frame` に最も近いオブジェクト
pub fn nearest_on_other_layer(objs: &[TimelineObject], from: i64, frame: Frame, dir: i32) -> Option<ObjectId> {
    let mut layer = from + i64::from(dir.signum());
    while (0..i64::from(utl_core::MAX_LAYERS)).contains(&layer) {
        let dist = |o: &&TimelineObject| {
            if o.contains(frame) {
                0
            } else if frame < o.start {
                o.start - frame
            } else {
                frame - o.end
            }
        };
        if let Some(o) = objs.iter().filter(|o| i64::from(o.layer) == layer).min_by_key(dist) {
            return Some(o.id);
        }
        layer += i64::from(dir.signum());
    }
    None
}

impl UtlApp {
    /// キーボード操作でオブジェクトを選ぶ。現在フレームがその範囲外なら先頭へ移動し、タイムラインに見えるようにする
    fn kb_select(&mut self, id: ObjectId) {
        self.select_only(id);
        if let Some(o) = self.project.get(id)
            && !o.contains(self.frame)
        {
            let start = o.start;
            self.seek(start);
        }
        self.reveal_selected();
        self.keyboard.row = 0;
    }

    /// 選択オブジェクトと現在フレームがタイムラインの表示範囲に入るようにスクロールする
    pub fn reveal_selected(&mut self) {
        let ts = &mut self.timeline;
        let frames = ts.view_frames.max(10.0);
        let f = self.frame as f32;
        if f < ts.scroll_frame || f > ts.scroll_frame + frames * 0.9 {
            ts.scroll_frame = (f - frames * 0.2).max(0.0);
        }
        if let Some(o) = self.selected.and_then(|id| self.project.get(id)) {
            let (l, layers) = (o.layer as f32, ts.view_layers.max(2.0));
            if l < ts.scroll_layer || l + 1.0 > ts.scroll_layer + layers {
                ts.scroll_layer = (l - layers / 2.0 + 0.5).max(0.0).floor();
            }
        }
    }

    /// 選択中のテキストオブジェクトのテキスト欄へ入力を移す
    fn kb_focus_text(&mut self) {
        let Some(id) = self.selected else { return };
        let Some(o) = self.project.get(id) else { return };
        if let Some(fi) = o.filters.iter().position(|f| f.name == registry::TEXT) {
            self.keyboard.pane = Pane::Properties;
            self.keyboard.focus_text = Some((id, fi));
            if let Some(r) = rows(o).iter().position(|r| r.filter == fi && r.key == "text") {
                self.keyboard.row = r;
            }
        } else {
            self.status = "テキストオブジェクトを選んでください".into();
        }
    }

    /// 現在の区間(中間点のあるオブジェクトで、現在フレームを含む区間)
    fn kb_segment(&self, o: &TimelineObject) -> usize {
        if o.contains(self.frame) { o.segment_at(self.frame as f64).0 } else { 0 }
    }

    fn kb_adjust(&mut self, delta: f64) {
        let Some(id) = self.selected else { return };
        let Some(o) = self.project.get(id) else { return };
        if self.project.is_locked(o.layer) {
            self.status = "ロックされたレイヤーのオブジェクトは編集できません".into();
            return;
        }
        let Some(row) = rows(o).get(self.keyboard.row).cloned() else { return };
        let seg = self.kb_segment(o);
        // 動画の再生位置(秒)は、1 刻みで素材の 1 フレーム動かす
        let delta = match (o.filters.get(row.filter), o.source().and_then(|f| f.get("file")).and_then(Value::as_str)) {
            (Some(f), Some(path)) if f.name == registry::VIDEO_FILE && row.key == "再生位置" => {
                let fps = self.media.probe(std::path::Path::new(path)).map(|i| i.fps()).ok().filter(|f| *f > 0.0);
                delta / fps.unwrap_or(self.project.settings.rate.fps())
            }
            _ => delta,
        };
        let mut edited = o.clone();
        if !adjust(&mut edited, &row, seg, delta) {
            return;
        }
        // 同じ項目を続けて増減している間は 1 つの Undo にまとめる
        if self.keyboard.last_adjust.as_ref() != Some(&(id, row.clone())) {
            self.single_edit_pub();
            self.keyboard.last_adjust = Some((id, row));
        } else {
            self.dirty = true;
        }
        if let Some(o) = self.project.get_mut(id) {
            *o = edited;
        }
    }

    /// キーボード操作モードのキーを処理する(モードが無効なら何もしない)。処理したら true
    pub fn handle_keyboard_mode(&mut self, ctx: &egui::Context) -> bool {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F2)) {
            self.settings.keyboard_mode = !self.settings.keyboard_mode;
            self.status = if self.settings.keyboard_mode { "キーボード操作モード(F1 で操作の一覧)" } else { "キーボード操作モードを終了しました" }.into();
        }
        if !self.settings.keyboard_mode {
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            self.keyboard.help = !self.keyboard.help;
        }
        // テキスト入力中・直接入力の画面では、その入力欄に任せる
        if ctx.wants_keyboard_input() || self.keyboard.input.is_some() {
            return true;
        }
        let pressed = |ctx: &egui::Context, m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let any = |ctx: &egui::Context, k: Key| ctx.input(|i| i.key_pressed(k).then_some(i.modifiers));

        if pressed(ctx, Modifiers::NONE, Key::Tab) || pressed(ctx, Modifiers::SHIFT, Key::Tab) {
            self.keyboard.pane = match self.keyboard.pane {
                Pane::Timeline if self.selected.is_some() => Pane::Properties,
                _ => Pane::Timeline,
            };
        }
        if pressed(ctx, Modifiers::NONE, Key::T) {
            self.kb_focus_text();
            return true;
        }
        match self.keyboard.pane {
            Pane::Timeline => self.kb_timeline(ctx, &pressed, &any),
            Pane::Properties => self.kb_properties(ctx, &pressed, &any),
        }
        true
    }

    fn kb_timeline(
        &mut self,
        ctx: &egui::Context,
        pressed: &dyn Fn(&egui::Context, Modifiers, Key) -> bool,
        any: &dyn Fn(&egui::Context, Key) -> Option<Modifiers>,
    ) {
        // Alt+矢印: 選択オブジェクトを動かす(Shift と一緒なら 10 フレーム)
        for (key, df, dl) in [(Key::ArrowLeft, -1i64, 0i64), (Key::ArrowRight, 1, 0), (Key::ArrowUp, 0, -1), (Key::ArrowDown, 0, 1)] {
            if let Some(m) = any(ctx, key)
                && m.alt
            {
                let k = if m.shift { 10 } else { 1 };
                let ids = self.selected_ids();
                if !ids.is_empty() && self.can_move_many(&ids, df * k, dl) {
                    self.single_edit_pub();
                    self.move_many(&ids, df * k, dl);
                    self.reveal_selected();
                }
                ctx.input_mut(|i| i.consume_key(m, key));
                return;
            }
        }
        // ←→: フレーム移動(Shift で 10 フレーム)
        for (key, d) in [(Key::ArrowLeft, -1i64), (Key::ArrowRight, 1)] {
            if let Some(m) = any(ctx, key) {
                if m.command {
                    // Ctrl+←→ は前後のマーカーへ
                    self.jump_marker(d as i32);
                } else {
                    let k = if m.shift { 10 } else { 1 };
                    self.seek((self.frame as i64 + d * k).max(0) as Frame);
                    self.reveal_selected();
                }
                ctx.input_mut(|i| i.consume_key(m, key));
            }
        }
        // [ ]: 同じレイヤーの前後のオブジェクト。↑↓: 上下のレイヤーのオブジェクト
        let current = self.selected.and_then(|id| self.project.get(id)).cloned();
        let objs = self.project.objects();
        let mut target = None;
        if pressed(ctx, Modifiers::NONE, Key::OpenBracket) {
            target = current.as_ref().and_then(|o| neighbor_on_layer(objs, o, -1));
        }
        if pressed(ctx, Modifiers::NONE, Key::CloseBracket) {
            target = current.as_ref().and_then(|o| neighbor_on_layer(objs, o, 1));
        }
        let from = current.as_ref().map_or(-1, |o| i64::from(o.layer));
        if pressed(ctx, Modifiers::NONE, Key::ArrowUp) {
            target = nearest_on_other_layer(objs, if current.is_some() { from } else { i64::from(utl_core::MAX_LAYERS) }, self.frame, -1);
        }
        if pressed(ctx, Modifiers::NONE, Key::ArrowDown) {
            target = nearest_on_other_layer(objs, from, self.frame, 1);
        }
        if let Some(id) = target {
            self.kb_select(id);
        }
        // Insert: 現在フレームにテキストを追加して、すぐ入力できるようにする
        if pressed(ctx, Modifiers::NONE, Key::Insert) {
            let layer = current.map(|o| o.layer);
            if let Some(id) = self.add_object(ObjectKind::Text, self.frame, layer, None) {
                self.kb_select(id);
                self.kb_focus_text();
            }
        }
        if pressed(ctx, Modifiers::NONE, Key::Enter) && self.selected.is_some() {
            self.keyboard.pane = Pane::Properties;
        }
        if pressed(ctx, Modifiers::NONE, Key::Escape) {
            self.clear_selection();
        }
    }

    fn kb_properties(
        &mut self,
        ctx: &egui::Context,
        pressed: &dyn Fn(&egui::Context, Modifiers, Key) -> bool,
        any: &dyn Fn(&egui::Context, Key) -> Option<Modifiers>,
    ) {
        let Some(obj) = self.selected.and_then(|id| self.project.get(id)).cloned() else {
            self.keyboard.pane = Pane::Timeline;
            return;
        };
        let list = rows(&obj);
        if list.is_empty() {
            return;
        }
        self.keyboard.row = self.keyboard.row.min(list.len() - 1);
        if pressed(ctx, Modifiers::NONE, Key::Escape) {
            self.keyboard.pane = Pane::Timeline;
            return;
        }
        if pressed(ctx, Modifiers::NONE, Key::ArrowUp) {
            self.keyboard.row = self.keyboard.row.saturating_sub(1);
        }
        if pressed(ctx, Modifiers::NONE, Key::ArrowDown) {
            self.keyboard.row = (self.keyboard.row + 1).min(list.len() - 1);
        }
        // PageUp / PageDown: 前後のフィルタの先頭の項目へ
        let fi = list[self.keyboard.row].filter;
        if pressed(ctx, Modifiers::NONE, Key::PageUp)
            && let Some(r) = list.iter().position(|r| r.filter + 1 == fi).or_else(|| list.iter().position(|r| r.filter == fi))
        {
            self.keyboard.row = list.iter().position(|x| x.filter == list[r].filter).unwrap_or(0);
        }
        if pressed(ctx, Modifiers::NONE, Key::PageDown)
            && let Some(r) = list.iter().position(|r| r.filter > fi)
        {
            self.keyboard.row = r;
        }
        for (key, sign) in [(Key::ArrowLeft, -1.0), (Key::ArrowRight, 1.0)] {
            if let Some(m) = any(ctx, key) {
                self.kb_adjust(sign * step(m));
                ctx.input_mut(|i| i.consume_key(m, key));
            }
        }
        if pressed(ctx, Modifiers::NONE, Key::Enter) {
            let row = list[self.keyboard.row].clone();
            match obj.filters.get(row.filter).and_then(|f| f.get(&row.key)) {
                Some(Value::Text(_)) => self.keyboard.focus_text = Some((obj.id, row.filter)),
                Some(Value::Bool(_)) => self.kb_adjust(1.0),
                Some(_) => {
                    let text = current_text(&obj, &row, self.kb_segment(&obj));
                    self.keyboard.input = Some((row, text));
                }
                None => {}
            }
        }
    }
}

/// 直接入力の画面と、操作の一覧
pub fn show(app: &mut UtlApp, ctx: &egui::Context) {
    if let Some((row, mut text)) = app.keyboard.input.take() {
        let mut close = false;
        let mut apply = false;
        let label = match row.part {
            Part::Value => row.key.clone(),
            Part::Start => format!("{}(開始)", row.key),
            Part::End => format!("{}(終了)", row.key),
        };
        egui::Window::new("値の入力").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(label);
            let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(240.0));
            r.request_focus();
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                apply = true;
            }
            if ui.input(|i| i.key_pressed(Key::Escape)) {
                close = true;
            }
            ui.weak("Enter で決定 / Esc で取り消し");
        });
        if apply {
            if let Some(id) = app.selected
                && let Some(o) = app.project.get(id)
            {
                let seg = if o.contains(app.frame) { o.segment_at(app.frame as f64).0 } else { 0 };
                let mut edited = o.clone();
                match set_from_text(&mut edited, &row, seg, &text) {
                    Ok(()) => {
                        app.single_edit_pub();
                        if let Some(o) = app.project.get_mut(id) {
                            *o = edited;
                        }
                    }
                    Err(e) => app.status = e,
                }
            }
        } else if !close {
            app.keyboard.input = Some((row, text));
        }
    }

    if app.settings.keyboard_mode && app.keyboard.help {
        let mut open = true;
        egui::Window::new("キーボード操作の一覧").open(&mut open).collapsible(false).default_width(460.0).show(ctx, |ui| {
            egui::Grid::new("kb_help").num_columns(2).striped(true).show(ui, |ui| {
                for (k, d) in [
                    ("F2", "キーボード操作モードの切り替え"),
                    ("Tab", "タイムライン ⇔ プロパティ"),
                    ("T", "選択中のテキストの入力欄へ(Esc で抜ける)"),
                    ("Space", "再生 / 停止"),
                    ("", ""),
                    ("【タイムライン】", ""),
                    ("← / →", "1 フレーム移動(Shift で 10 フレーム)"),
                    ("[ / ]", "同じレイヤーの前 / 次のオブジェクト"),
                    ("↑ / ↓", "上 / 下のレイヤーのオブジェクト(現在フレームに近いもの)"),
                    ("Alt + 矢印", "選択オブジェクトを移動(Shift で 10 フレーム)"),
                    ("Insert", "現在フレームにテキストを追加して入力"),
                    ("Enter", "プロパティへ"),
                    ("S / P / Delete", "分割 / 中間点 / 削除"),
                    ("M / Ctrl + ← →", "マーカーを付ける・外す / 前後のマーカーへ"),
                    ("Esc", "選択を解除"),
                    ("", ""),
                    ("【プロパティ】", ""),
                    ("↑ / ↓", "項目を選ぶ"),
                    ("PageUp / PageDown", "前 / 次のフィルタへ"),
                    ("← / →", "値を増減(Shift ×10・Alt ×0.1)。選択肢は切り替え、チェックは反転"),
                    ("Enter", "値を直接入力(テキストは入力欄へ)"),
                    ("Esc", "タイムラインへ戻る"),
                ] {
                    ui.label(egui::RichText::new(k).strong());
                    ui.label(d);
                    ui.end_row();
                }
            });
        });
        app.keyboard.help = open;
    }
}

/// 面の枠(キーボードが効いている面を強調する)
pub fn pane_frame(app: &UtlApp, ui: &egui::Ui, pane: Pane) {
    if app.settings.keyboard_mode && app.keyboard.pane == pane {
        ui.painter().rect_stroke(
            ui.max_rect().shrink(1.0),
            2.0,
            egui::Stroke::new(2.0, egui::Color32::from_rgb(90, 170, 255)),
            egui::StrokeKind::Inside,
        );
    }
}

/// ステータスバーに出す、いまの面で使えるキー
pub fn hint(app: &UtlApp) -> &'static str {
    match app.keyboard.pane {
        Pane::Timeline => "[キーボード] ←→ フレーム / [ ] 前後 / ↑↓ 上下のレイヤー / Alt+矢印 移動 / Enter プロパティ / Insert テキスト追加 / F1 一覧",
        Pane::Properties => "[キーボード] ↑↓ 項目 / ←→ 増減(Shift ×10・Alt ×0.1)/ Enter 直接入力 / T テキスト / Esc 戻る / F1 一覧",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{Motion, Track};

    fn shape(layer: u32, start: Frame, end: Frame) -> TimelineObject {
        TimelineObject::new(ObjectKind::Shape, layer, start, end)
    }

    #[test]
    fn rows_and_adjust() {
        let mut o = shape(0, 0, 29);
        o.filters.last_mut().unwrap().set("X", Value::Track(Track::new(0.0, 100.0, Motion::Linear)));
        let list = rows(&o);
        let x = list.iter().position(|r| r.key == "X").unwrap();
        assert_eq!((list[x].part, list[x + 1].part), (Part::Start, Part::End));
        // 終了値を +10
        assert!(adjust(&mut o, &list[x + 1], 0, 10.0));
        assert!(matches!(o.filters.last().unwrap().get("X"), Some(Value::Track(t)) if t.end == 110.0 && t.start == 0.0));
        // 移動しない値(Y)は全ての点がそろう
        let y = list.iter().position(|r| r.key == "Y").unwrap();
        assert!(adjust(&mut o, &list[y], 0, -2.5));
        assert!(matches!(o.filters.last().unwrap().get("Y"), Some(Value::Track(t)) if t.start == -2.5 && t.end == -2.5));
        // 透明度は 0〜100 に収まる
        let alpha = list.iter().position(|r| r.key == "透明度").unwrap();
        adjust(&mut o, &list[alpha], 0, -5.0);
        assert!(matches!(o.filters.last().unwrap().get("透明度"), Some(Value::Track(t)) if t.start == 0.0));
        // 図形の種類(選択肢)は端で回る
        let kind = list.iter().position(|r| r.key == "type").unwrap();
        adjust(&mut o, &list[kind], 0, 1.0); // 1 → 2
        set_from_text(&mut o, &list[kind], 0, "星型").unwrap();
        assert_eq!(o.source().unwrap().get("type"), Some(&Value::Int(6)));
        adjust(&mut o, &list[kind], 0, 1.0);
        assert_eq!(o.source().unwrap().get("type"), Some(&Value::Int(0)));
        // 直接入力: 数値・色
        set_from_text(&mut o, &list[x], 0, "-30").unwrap();
        assert!(matches!(o.filters.last().unwrap().get("X"), Some(Value::Track(t)) if t.start == -30.0));
        let color = list.iter().position(|r| r.key == "color").unwrap();
        set_from_text(&mut o, &list[color], 0, "#00ff00").unwrap();
        assert!(set_from_text(&mut o, &list[color], 0, "みどり").is_err());
        assert!(set_from_text(&mut o, &list[x], 0, "abc").is_err());
    }

    #[test]
    fn navigation() {
        let mut objs = vec![shape(0, 0, 9), shape(0, 20, 29), shape(0, 40, 49), shape(3, 0, 9), shape(3, 25, 35)];
        for (i, o) in objs.iter_mut().enumerate() {
            o.id = ObjectId(i as u64 + 1);
        }
        let id = |i: usize| objs[i].id;
        assert_eq!(neighbor_on_layer(&objs, &objs[1], -1), Some(id(0)));
        assert_eq!(neighbor_on_layer(&objs, &objs[1], 1), Some(id(2)));
        assert_eq!(neighbor_on_layer(&objs, &objs[2], 1), None);
        // レイヤー 0 から下へ: 空のレイヤー 1・2 を飛ばしてレイヤー 3 の、フレーム 22 に近いもの
        assert_eq!(nearest_on_other_layer(&objs, 0, 22, 1), Some(id(4)));
        assert_eq!(nearest_on_other_layer(&objs, 0, 3, 1), Some(id(3)));
        assert_eq!(nearest_on_other_layer(&objs, 3, 45, -1), Some(id(2)));
        assert_eq!(nearest_on_other_layer(&objs, 3, 0, 1), None);
    }
}
