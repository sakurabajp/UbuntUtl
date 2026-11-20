//! 選択オブジェクトのプロパティ(AviUtl の「設定ダイアログ」に相当)。

use crate::app::UtlApp;
use eframe::egui::{self, DragValue};
use utl_core::registry::{self, FilterRole, ParamKind};
use utl_core::{Filter, Motion, ObjectId, Track, Value};
use utl_render::raster::FontFamily;

pub fn show(app: &mut UtlApp, ui: &mut egui::Ui) {
    crate::keyboard::pane_frame(app, ui, crate::keyboard::Pane::Properties);
    let fonts = app.fonts.clone();
    let Some(id) = app.selected else {
        ui.add_space(8.0);
        ui.weak("タイムライン上のオブジェクトを選択すると、ここで設定を編集できます。");
        return;
    };
    let Some(orig) = app.project.get(id).cloned() else {
        app.clear_selection();
        return;
    };

    // キーボード操作モードで選んでいる項目と、入力を移すテキスト欄
    let kb_row = (app.settings.keyboard_mode && app.keyboard.pane == crate::keyboard::Pane::Properties)
        .then(|| crate::keyboard::rows(&orig).get(app.keyboard.row).cloned())
        .flatten();
    let focus_fi = app.keyboard.focus_text.take().filter(|(oid, _)| *oid == id).map(|(_, fi)| fi);

    // 選択オブジェクトのコピーを編集し、差分があれば Undo を記録して書き戻す
    let mut obj = orig.clone();
    let mut remove_filter = None;
    let mut toggle_draw = false;
    let mut add_effect: Option<&'static str> = None;
    // 中間点がある場合は、現在フレームを含む区間の値を編集する
    let seg = if obj.contains(app.frame) { obj.segment_at(app.frame as f64).0 } else { 0 };
    let seg_count = obj.midpoints.len() + 1;

    let locked = app.project.is_locked(orig.layer);
    if locked {
        ui.colored_label(egui::Color32::from_rgb(255, 180, 60), "ロックされたレイヤーです(編集するにはロックを解除)");
    }
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.add_enabled_ui(!locked, |ui| {
        ui.heading(obj.display_name());
        let others = app.selection.iter().filter(|s| **s != id).count();
        if others > 0 {
            ui.weak(format!("ほか {others} 個を選択中(タイムライン・プレビューでまとめて移動できます)"));
        }
        ui.weak(obj.kind().label());
        ui.add_space(4.0);

        egui::Grid::new("obj_range").num_columns(2).show(ui, |ui| {
            // 表示は AviUtl と同じ 1 始まり
            let mut start = obj.start + 1;
            let mut end = obj.end + 1;
            let mut layer = obj.layer + 1;
            ui.label("開始フレーム");
            ui.add(DragValue::new(&mut start).range(1..=u64::MAX));
            ui.end_row();
            ui.label("終了フレーム");
            ui.add(DragValue::new(&mut end).range(start..=u64::MAX));
            ui.end_row();
            ui.label("レイヤー");
            ui.add(DragValue::new(&mut layer).range(1..=utl_core::MAX_LAYERS));
            ui.end_row();
            if (start - 1, end - 1) != (obj.start, obj.end) {
                obj.set_range(start - 1, (end - 1).max(start - 1));
            }
            obj.layer = layer - 1;
            if !obj.audio {
                ui.label("カメラ制御の対象");
                ui.checkbox(&mut obj.camera, "");
                ui.end_row();
                ui.label("上のオブジェクトでクリッピング");
                ui.checkbox(&mut obj.clipping, "");
                ui.end_row();
            }
        });
        if seg_count > 1 {
            ui.label(format!("中間点: {} 個 / 区間 {} / {} を編集中(現在フレームの区間)", seg_count - 1, seg + 1, seg_count));
        }
        ui.separator();

        let n = obj.filters.len();
        for (fi, f) in obj.filters.iter_mut().enumerate() {
            let role = f.def().map(|d| d.role);
            egui::CollapsingHeader::new(&f.name)
                .id_salt(("filter", id.0, fi, n))
                .default_open(true)
                .show(ui, |ui| {
                    let hl = kb_row.as_ref().filter(|r| r.filter == fi);
                    filter_params(ui, id, fi, seg, f, fonts.get().map(Vec::as_slice), hl, focus_fi == Some(fi));
                    if role == Some(FilterRole::Effect) && ui.small_button("このフィルタを削除").clicked() {
                        remove_filter = Some(fi);
                    }
                    if role.is_none() {
                        ui.weak("未対応のフィルタです(値はそのまま保存・出力されます)");
                    }
                    if fi + 1 == n && (f.name == registry::STANDARD_DRAW || f.name == registry::EXTENDED_DRAW) {
                        let label = if f.name == registry::STANDARD_DRAW { "拡張描画に切り替え(X/Y 軸回転など)" } else { "標準描画に戻す" };
                        if ui.small_button(label).clicked() {
                            toggle_draw = true;
                        }
                    }
                });
        }

        ui.separator();
        egui::ComboBox::from_id_salt(("add_effect", id.0))
            .selected_text("フィルタ効果を追加…")
            .show_ui(ui, |ui| {
                for def in registry::effects(obj.audio) {
                    if ui.selectable_label(false, def.name).clicked() {
                        add_effect = Some(def.name);
                    }
                }
            });
        });
    });

    if toggle_draw {
        obj.toggle_extended_draw();
    }
    if let Some(i) = remove_filter {
        obj.filters.remove(i);
    }
    if let Some(name) = add_effect.and_then(Filter::new) {
        obj.add_effect(name);
    }
    // 他オブジェクトと重なる位置・長さへの変更は取り消す
    if !app.project.can_place(obj.layer, obj.start, obj.end, Some(id)) {
        obj.layer = orig.layer;
        obj.start = orig.start;
        obj.end = orig.end;
        // 範囲変更で消えた中間点(とトラックの値)も元に戻す
        if obj.midpoints != orig.midpoints {
            obj.midpoints = orig.midpoints.clone();
            obj.filters = orig.filters.clone();
        }
    }
    if obj != orig {
        app.begin_edit();
        if let Some(o) = app.project.get_mut(id) {
            *o = obj;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_params(
    ui: &mut egui::Ui,
    id: ObjectId,
    fi: usize,
    seg: usize,
    f: &mut Filter,
    fonts: Option<&[FontFamily]>,
    highlight: Option<&crate::keyboard::Row>,
    focus_text: bool,
) {
    let def = f.def();
    egui::Grid::new(("params", id.0, fi)).num_columns(2).striped(true).show(ui, |ui| {
        for (pi, (key, value)) in f.params.iter_mut().enumerate() {
            let kind = def.and_then(|d| d.param(key)).map(|p| p.kind);
            // キーボード操作で選んでいる項目は強調し、見える位置へスクロールする
            match highlight.filter(|r| r.key == *key) {
                Some(r) => {
                    let part = match r.part {
                        crate::keyboard::Part::Value => "",
                        crate::keyboard::Part::Start => "(開始)",
                        crate::keyboard::Part::End => "(終了)",
                    };
                    let resp = ui.label(egui::RichText::new(format!("▶ {key}{part}")).strong().color(egui::Color32::from_rgb(110, 185, 255)));
                    resp.scroll_to_me(None);
                }
                None => {
                    ui.label(key.as_str());
                }
            }
            // テキストのフォントはシステムのフォント一覧から選ぶ
            if f.name == registry::TEXT
                && key == "font"
                && let Value::Str(name) = value
            {
                font_widget(ui, id, name, fonts);
                ui.end_row();
                continue;
            }
            // 番号で持つ値(揃え位置・図形の種類など)は名前で選ぶ
            if let Some(names) = registry::choices(&f.name, key)
                && let Value::Int(i) = value
            {
                let selected = names.get(*i as usize).map_or_else(|| i.to_string(), |n| n.to_string());
                let combo = egui::ComboBox::from_id_salt(("choice", id.0, fi, pi)).selected_text(selected).show_ui(ui, |ui| {
                    for (k, name) in names.iter().enumerate() {
                        ui.selectable_value(i, k as i64, *name);
                    }
                });
                if f.name == registry::TEXT && key == "align" {
                    combo.response.on_hover_text("座標(X, Y)をテキストのどこに合わせるか。縦書きは各行を 1 列として右から左へ並べます");
                }
                ui.end_row();
                continue;
            }
            ui.push_id(("param", id.0, fi, pi), |ui| param_widget(ui, kind, seg, value, focus_text));
            ui.end_row();
        }
    });
}

/// フォントの選択(検索付き)。一覧に無い名前(.exo から読んだ Windows のフォントなど)もそのまま保持する
fn font_widget(ui: &mut egui::Ui, id: ObjectId, value: &mut String, fonts: Option<&[FontFamily]>) {
    let Some(fonts) = fonts else {
        ui.horizontal(|ui| {
            ui.text_edit_singleline(value);
            ui.spinner().on_hover_text("フォント一覧を読み込み中");
        });
        return;
    };
    let installed = fonts.iter().find(|f| f.name == *value);
    let text = installed.map_or_else(|| format!("{value}(未インストール)"), |f| f.label.clone());
    let combo = egui::ComboBox::from_id_salt(("font", id.0)).selected_text(text).width(230.0).height(360.0).show_ui(ui, |ui| {
        let search_id = ui.id().with("font_search");
        let mut query: String = ui.data_mut(|d| d.get_temp(search_id).unwrap_or_default());
        ui.add(egui::TextEdit::singleline(&mut query).hint_text("検索…").desired_width(f32::INFINITY)).request_focus();
        ui.data_mut(|d| d.insert_temp(search_id, query.clone()));
        let q = query.to_lowercase();
        for f in fonts.iter().filter(|f| q.is_empty() || f.label.to_lowercase().contains(&q)) {
            ui.selectable_value(value, f.name.clone(), &f.label);
        }
    });
    if installed.is_none() {
        combo.response.on_hover_text("このフォントはシステムに無いため、既定のフォントで表示します(名前はそのまま保存・出力します)");
    }
}

/// `focus_text` なら、テキスト欄に入力のフォーカスを移す(キーボード操作モード)
fn param_widget(ui: &mut egui::Ui, kind: Option<ParamKind>, seg: usize, value: &mut Value, focus_text: bool) {
    match (kind, value) {
        (Some(ParamKind::Track { decimals, min, max }), Value::Track(t)) => track_widget(ui, t, seg, decimals, min, max),
        (Some(ParamKind::Int { min, max }), Value::Int(i)) => {
            ui.add(DragValue::new(i).range(min..=max));
        }
        (_, Value::Bool(b)) => {
            ui.checkbox(b, "");
        }
        (_, Value::Color(c)) => {
            let mut rgb = [c.r, c.g, c.b];
            if ui.color_edit_button_srgb(&mut rgb).changed() {
                (c.r, c.g, c.b) = (rgb[0], rgb[1], rgb[2]);
            }
        }
        (_, Value::Text(s)) => {
            ui.vertical(|ui| {
                let r = ui.add(egui::TextEdit::multiline(s).desired_rows(3).desired_width(f32::INFINITY));
                if focus_text {
                    r.request_focus();
                    r.scroll_to_me(None);
                }
                ui.weak("制御文字: <#ff0000> 色 / <#ff0000,000000> 色と装飾色 / <#> 戻す / <s80> 大きさ / <s80,フォント,B> / <s> 戻す");
                ui.weak("時間: <r10> 表示速度(文字/秒) / <w2> 2 文字ぶん待つ / <w*1> 1 秒待つ / <c> 消して最初から(<c*1> は 1 秒後)");
                // 認識した制御文字と、書き間違いの指摘
                let r = utl_render::raster::tag_report(s);
                if r.colors + r.sizes + r.timing + r.ignored > 0 {
                    ui.weak(format!("認識した制御文字: 色 {} / 大きさ {} / 時間 {} / 未対応で無視(<p>){}", r.colors, r.sizes, r.timing, r.ignored));
                }
                let warn = egui::Color32::from_rgb(255, 170, 80);
                if !r.fullwidth.is_empty() {
                    ui.colored_label(warn, format!("全角のため制御文字になりません: {}(< # > などは半角で入力してください)", r.fullwidth.join(" ")));
                }
                if !r.invalid.is_empty() {
                    ui.colored_label(warn, format!("解釈できない制御文字: {}(色は 16 進 6 桁、例 <#ff0000>)", r.invalid.join(" ")));
                }
            });
        }
        (_, Value::Path(p)) => {
            ui.horizontal(|ui| {
                if ui.button("参照…").clicked()
                    && let Some(f) = rfd::FileDialog::new().pick_file()
                {
                    *p = f.to_string_lossy().into_owned();
                }
                ui.add(egui::TextEdit::singleline(p).desired_width(f32::INFINITY));
            });
        }
        (_, Value::Str(s)) => {
            ui.text_edit_singleline(s);
        }
        (_, Value::Raw(s)) => {
            ui.add(egui::TextEdit::singleline(s).code_editor())
                .on_hover_text("未対応のパラメータです(そのまま保存・出力されます)");
        }
        (_, Value::Track(t)) => track_widget(ui, t, seg, 2, -1e9, 1e9),
        (_, Value::Int(i)) => {
            ui.add(DragValue::new(i));
        }
    }
}

/// トラックバー。区間 `seg` の開始値・終了値と移動方法を編集する
fn track_widget(ui: &mut egui::Ui, t: &mut Track, seg: usize, decimals: u8, min: f64, max: f64) {
    let speed = ((max - min) / 2000.0).clamp(0.01, 10.0);
    let seg = seg.min(t.mids.len());
    ui.horizontal(|ui| {
        let was_fixed = t.motion == Motion::Fixed;
        // 移動無しはオブジェクト全体で 1 つの値
        let first = if was_fixed { 0 } else { seg };
        ui.add(DragValue::new(t.point_mut(first)).range(min..=max).fixed_decimals(decimals as usize).speed(speed));
        egui::ComboBox::from_id_salt("motion")
            .width(90.0)
            .selected_text(t.motion.label())
            .show_ui(ui, |ui| {
                for m in Motion::SELECTABLE {
                    let label = m.label().to_string();
                    ui.selectable_value(&mut t.motion, m, label);
                }
            });
        if was_fixed && t.motion != Motion::Fixed {
            // 移動を有効にしたときは、全ての点を開始値から始める
            let v = t.start;
            t.end = v;
            t.mids.iter_mut().for_each(|m| *m = v);
        }
        if t.motion != Motion::Fixed {
            ui.label("→");
            ui.add(DragValue::new(t.point_mut(seg + 1)).range(min..=max).fixed_decimals(decimals as usize).speed(speed));
        } else {
            t.accel = false;
            t.decel = false;
            t.setting = None;
            let v = t.start;
            t.end = v;
            t.mids.iter_mut().for_each(|m| *m = v);
        }
    });
    // 移動方法ごとの追加の指定
    if t.motion.supports_ease() || t.motion.uses_setting() {
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            if t.motion.supports_ease() {
                ui.checkbox(&mut t.accel, "加速").on_hover_text("ゆっくり動き出す");
                ui.checkbox(&mut t.decel, "減速").on_hover_text("ゆっくり止まる");
            }
            if t.motion.uses_setting() {
                let (label, default, hint) = match t.motion {
                    Motion::Random => ("間隔", 1, "値が変わる間隔(フレーム)"),
                    _ => ("周期", 30, "往復にかかるフレーム数"),
                };
                let mut v = t.setting.unwrap_or(default);
                ui.label(label);
                ui.add(DragValue::new(&mut v).range(1..=100_000).suffix(" F")).on_hover_text(hint);
                t.setting = Some(v);
            }
        });
    } else if !t.motion.uses_setting() && !matches!(t.motion, Motion::Script(_) | Motion::Other(_)) {
        t.accel = false;
        t.decel = false;
        t.setting = None;
    }
}
