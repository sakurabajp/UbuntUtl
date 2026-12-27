//! 選択オブジェクトのプロパティ(AviUtl の「設定ダイアログ」に相当)。

use crate::app::UtlApp;
use eframe::egui::{self, DragValue};
use utl_core::registry::{self, FilterRole, ParamKind};
use utl_core::{Filter, Motion, ObjectId, Track, Value};
use utl_render::raster::FontFamily;

/// フォント一覧に出す見本の画像(そのフォントで描いた名前)。一覧を開いたときに、見えている分だけ作る
#[derive(Default)]
pub struct FontPreviews {
    raster: Option<utl_render::raster::TextRasterizer>,
    textures: std::collections::HashMap<String, Option<egui::TextureHandle>>,
}

impl FontPreviews {
    fn get(&mut self, ctx: &egui::Context, name: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.textures.get(name) {
            return t.clone();
        }
        let raster = self.raster.get_or_insert_with(utl_render::raster::TextRasterizer::new);
        let style = utl_render::raster::TextStyle {
            text: format!("{name}  あア亜 Abc"),
            size: 17.0,
            font: name.to_string(),
            color: utl_core::Color::WHITE,
            color2: utl_core::Color::default(),
            decoration: 0,
            bold: false,
            italic: false,
            align: 0,
            spacing_x: 0.0,
            spacing_y: 0.0,
            speed: 0.0,
            time: 0.0,
        };
        let tex = raster.render(&style).map(|img| {
            let image = egui::ColorImage::from_rgba_unmultiplied([img.width as usize, img.height as usize], &img.rgba);
            ctx.load_texture(format!("font:{name}"), image, egui::TextureOptions::LINEAR)
        });
        self.textures.insert(name.to_string(), tex.clone());
        tex
    }
}

pub fn show(app: &mut UtlApp, ui: &mut egui::Ui) {
    crate::keyboard::pane_frame(app, ui, crate::keyboard::Pane::Properties);
    let fonts = app.fonts.clone();
    let previews = app.font_previews.clone();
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

    // 動画素材のフレームレート(再生位置を素材の 1 フレームずつ動かし、フレーム番号を併記するのに使う)
    let video_fps = (orig.kind() == utl_core::ObjectKind::Video)
        .then(|| orig.source()?.get("file").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string))
        .flatten()
        .and_then(|p| app.media.probe(std::path::Path::new(&p)).ok())
        .map(|i| i.fps())
        .filter(|f| *f > 0.0);

    let locked = app.project.is_locked(orig.layer);
    if locked {
        ui.colored_label(egui::Color32::from_rgb(255, 180, 60), "ロックされたレイヤーです(編集するにはロックを解除)");
    }
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.add_enabled_ui(!locked, |ui| {
        ui.heading(obj.display_name());
        let others = app.selection.iter().filter(|s| **s != id).count();
        if others > 0 {
            ui.checkbox(&mut app.settings.batch_edit, format!("選択中のほか {others} 個にも同じ変更を反映"))
                .on_hover_text("値を変えると、同じフィルタを持つ他の選択オブジェクトにも同じ値を設定します(位置・長さ・レイヤーは除く)");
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
                    filter_params(ui, id, fi, seg, f, fonts.get().map(Vec::as_slice), &previews, hl, focus_fi == Some(fi), video_fps);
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
        // 複数選択中は、変えた値を他のオブジェクトにも反映する
        if app.settings.batch_edit && app.selection.len() > 1 {
            let changes = changed_params(&orig, &obj);
            let others: Vec<ObjectId> = app.selection.iter().copied().filter(|s| *s != id).collect();
            for other in others {
                let locked = app.project.get(other).is_some_and(|o| app.project.is_locked(o.layer));
                if let (false, Some(o)) = (locked, app.project.get_mut(other)) {
                    apply_changes(o, &changes);
                }
            }
        }
        if let Some(o) = app.project.get_mut(id) {
            *o = obj;
        }
    }
}

/// 1 つの値の変更: (フィルタ名, 同じ名前のフィルタの何番目か, キー, 新しい値)。フラグ類はフィルタ名を空にする
type Change = (String, usize, String, Value);

/// `before` → `after` で変わったパラメータとフラグ
pub fn changed_params(before: &utl_core::TimelineObject, after: &utl_core::TimelineObject) -> Vec<Change> {
    let mut v = Vec::new();
    for (fi, (fb, fa)) in before.filters.iter().zip(&after.filters).enumerate() {
        if fb.name != fa.name {
            continue;
        }
        let nth = before.filters[..fi].iter().filter(|f| f.name == fb.name).count();
        for (key, value) in &fa.params {
            if fb.get(key) != Some(value) {
                v.push((fa.name.clone(), nth, key.clone(), value.clone()));
            }
        }
    }
    for (key, b, a) in [("camera", before.camera, after.camera), ("clipping", before.clipping, after.clipping)] {
        if a != b {
            v.push((String::new(), 0, key.into(), Value::Bool(a)));
        }
    }
    v
}

/// 変更を `o` に当てる(同じ名前のフィルタの同じ順番のもの・同じキーがあるときだけ)
pub fn apply_changes(o: &mut utl_core::TimelineObject, changes: &[Change]) {
    for (name, nth, key, value) in changes {
        if name.is_empty() {
            let flag = matches!(value, Value::Bool(true));
            match key.as_str() {
                "camera" => o.camera = flag,
                "clipping" => o.clipping = flag,
                _ => {}
            }
            continue;
        }
        // テキストの本文・素材ファイルはオブジェクトごとの内容なので、まとめて変えない
        if key == "text" || key == "file" {
            continue;
        }
        if let Some(f) = o.filters.iter_mut().filter(|f| f.name == *name).nth(*nth)
            && f.get(key).is_some()
        {
            f.set(key, value.clone());
        }
    }
    o.normalize_tracks();
}

#[allow(clippy::too_many_arguments)]
fn filter_params(
    ui: &mut egui::Ui,
    id: ObjectId,
    fi: usize,
    seg: usize,
    f: &mut Filter,
    fonts: Option<&[FontFamily]>,
    previews: &std::sync::Mutex<FontPreviews>,
    highlight: Option<&crate::keyboard::Row>,
    focus_text: bool,
    video_fps: Option<f64>,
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
            // 再生位置(秒)。動画は素材の 1 フレームずつ動かし、素材のフレーム番号を併記する
            if key == "再生位置"
                && matches!(f.name.as_str(), registry::VIDEO_FILE | registry::AUDIO_FILE | registry::SCENE_AUDIO)
                && let Value::Track(t) = value
            {
                let fps = video_fps.filter(|_| f.name == registry::VIDEO_FILE);
                ui.push_id(("param", id.0, fi, pi), |ui| {
                    ui.vertical(|ui| {
                        track_widget_with_speed(ui, t, seg, 3, 0.0, 9_999_999.0, fps.map_or(0.01, |f| 1.0 / f));
                        let shown = if t.motion == Motion::Fixed { t.start } else { t.point(seg.min(t.mids.len())) };
                        match fps {
                            Some(fps) => ui.weak(format!("秒(素材の {} フレーム目 / {fps:.3} fps)", (shown * fps).round() as i64 + 1)),
                            None if f.name == registry::VIDEO_FILE => ui.weak("秒(素材のフレームレートが分かりません)"),
                            None => ui.weak("秒"),
                        };
                    });
                });
                ui.end_row();
                continue;
            }
            // テキストのフォントはシステムのフォント一覧から選ぶ
            if f.name == registry::TEXT
                && key == "font"
                && let Value::Str(name) = value
            {
                font_widget(ui, id, name, fonts, previews);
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
fn font_widget(ui: &mut egui::Ui, id: ObjectId, value: &mut String, fonts: Option<&[FontFamily]>, previews: &std::sync::Mutex<FontPreviews>) {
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
        // 各行は、そのフォントで描いた見本(見えている行だけ作る)
        let mut previews = previews.lock().unwrap_or_else(|e| e.into_inner());
        for f in fonts.iter().filter(|f| q.is_empty() || f.label.to_lowercase().contains(&q)) {
            let selected = *value == f.name;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width().max(260.0), 26.0), egui::Sense::click());
            if ui.is_rect_visible(rect) {
                let visuals = ui.style().interact_selectable(&resp, selected);
                if selected || resp.hovered() {
                    ui.painter().rect_filled(rect, 3.0, visuals.weak_bg_fill);
                }
                match previews.get(ui.ctx(), &f.name) {
                    Some(tex) => {
                        let size = tex.size_vec2() * (20.0 / tex.size_vec2().y.max(1.0));
                        let r = egui::Rect::from_min_size(rect.left_center() + egui::vec2(4.0, -size.y / 2.0), size);
                        ui.painter().with_clip_rect(rect).image(tex.id(), r, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), visuals.text_color());
                    }
                    None => {
                        ui.painter().text(rect.left_center() + egui::vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, &f.label, egui::FontId::proportional(13.0), visuals.text_color());
                    }
                }
            }
            if resp.on_hover_text(&f.label).clicked() {
                *value = f.name.clone();
                ui.close();
            }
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
    track_widget_with_speed(ui, t, seg, decimals, min, max, ((max - min) / 2000.0).clamp(0.01, 10.0));
}

/// [`track_widget`] の、ドラッグ 1 ピクセルあたりの変化量 `speed` を指定する版
fn track_widget_with_speed(ui: &mut egui::Ui, t: &mut Track, seg: usize, decimals: u8, min: f64, max: f64, speed: f64) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{ObjectKind, TimelineObject, Track};

    #[test]
    fn font_preview_cache() {
        let ctx = egui::Context::default();
        let mut p = FontPreviews::default();
        let fonts = utl_render::raster::system_font_families();
        let Some(first) = fonts.first() else { return };
        let a = p.get(&ctx, &first.name).expect("見本ができる");
        assert!(a.size()[0] > a.size()[1]);
        // 2 回目はキャッシュ(同じテクスチャ)
        assert_eq!(p.get(&ctx, &first.name).unwrap().id(), a.id());
        // 無いフォントは既定のフォントで描く
        assert!(p.get(&ctx, "存在しないフォント").is_some());
    }

    #[test]
    fn batch_changes() {
        let mut a = TimelineObject::new(ObjectKind::Text, 0, 0, 9);
        a.source_mut().unwrap().set("text", Value::Text("A".into()));
        let mut edited = a.clone();
        edited.source_mut().unwrap().set("サイズ", Value::Track(Track::fixed(80.0)));
        edited.source_mut().unwrap().set("text", Value::Text("A2".into()));
        edited.filters.last_mut().unwrap().set("Y", Value::Track(Track::fixed(300.0)));
        edited.clipping = true;
        let changes = changed_params(&a, &edited);
        assert_eq!(changes.len(), 4);

        // 中間点のある別のテキスト: 本文はそのまま、大きさ・Y・クリッピングが変わる
        let mut b = TimelineObject::new(ObjectKind::Text, 1, 0, 29);
        b.source_mut().unwrap().set("text", Value::Text("B".into()));
        b.add_midpoint(10);
        apply_changes(&mut b, &changes);
        let src = b.source().unwrap();
        assert_eq!(src.get("text"), Some(&Value::Text("B".into())));
        assert!(matches!(src.get("サイズ"), Some(Value::Track(t)) if t.start == 80.0 && t.mids.len() == 1));
        assert!(matches!(b.filters.last().unwrap().get("Y"), Some(Value::Track(t)) if t.start == 300.0));
        assert!(b.clipping);
        // 図形には同じフィルタ(テキスト)が無いので、標準描画の Y とクリッピングだけ
        let mut shape = TimelineObject::new(ObjectKind::Shape, 2, 0, 9);
        apply_changes(&mut shape, &changes);
        assert!(matches!(shape.filters.last().unwrap().get("Y"), Some(Value::Track(t)) if t.start == 300.0));
        assert!(shape.source().unwrap().get("サイズ").is_some_and(|v| v.as_f64() != Some(80.0)));
    }
}
