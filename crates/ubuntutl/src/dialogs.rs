//! ダイアログ類(未保存確認・メッセージ・プロジェクト設定・.exo エクスポート)。

use crate::app::{Pending, UtlApp};
use crate::backup::{self, BackupSettings, ProjectBackups};
use eframe::egui::{self, DragValue};
use std::path::{Path, PathBuf};
use utl_core::{FrameRate, ProjectSettings, Value};
use utl_format::PathRule;

#[derive(Default)]
pub struct DialogState {
    pub confirm: Option<(Pending, Option<PathBuf>)>,
    message: Option<(String, Vec<String>)>,
    settings: Option<ProjectSettings>,
    /// 見つからない素材(再指定の画面)
    pub missing: Option<Vec<String>>,
    /// マーカーの名前の変更(フレーム, 編集中の名前)
    pub marker_name: Option<(utl_core::Frame, String)>,
    /// エイリアスの名前の入力
    pub preset_name: Option<String>,
    /// レイヤー名の変更(レイヤー, 編集中の名前)
    pub layer_name: Option<(u32, String)>,
    /// シーンの設定(番号, 編集中の値)
    scene: Option<(u32, utl_core::SceneInfo)>,
    pub exo_export: bool,
    /// 復元候補(異常終了時の自動保存)
    pub recovery: Vec<crate::autosave::Orphan>,
    /// 世代バックアップの設定(編集中の値)
    pub backup_settings: Option<BackupSettings>,
    /// バックアップから開く画面(一覧, 選んでいるプロジェクト)
    backups: Option<(Vec<ProjectBackups>, usize)>,
}

impl DialogState {
    pub fn show_message(&mut self, title: impl Into<String>, lines: Vec<String>) {
        self.message = Some((title.into(), lines));
    }

    pub fn open_settings(&mut self, current: &ProjectSettings) {
        self.settings = Some(current.clone());
    }

    /// バックアップの一覧を開く。最初は、編集中のプロジェクトのものを表示する
    pub fn open_backups(&mut self, current: Option<&Path>) {
        let list = backup::list(&backup::root_dir());
        let index = list.iter().position(|p| backup::is_same_project(p, current)).unwrap_or(0);
        self.backups = Some((list, index));
    }

    pub fn open_scene(&mut self, index: u32, project: &utl_core::Project) {
        if let Some(info) = project.scene_info(index) {
            self.scene = Some((index, info.clone()));
        }
    }
}

pub fn show(app: &mut UtlApp, ctx: &egui::Context) {
    recovery_dialog(app, ctx);
    confirm_dialog(app, ctx);
    message_dialog(app, ctx);
    settings_dialog(app, ctx);
    scene_dialog(app, ctx);
    missing_dialog(app, ctx);
    layer_name_dialog(app, ctx);
    preset_name_dialog(app, ctx);
    marker_name_dialog(app, ctx);
    exo_dialog(app, ctx);
    backup_settings_dialog(app, ctx);
    backups_dialog(app, ctx);
}

fn backup_settings_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some(mut s) = app.dialogs.backup_settings.take() else { return };
    let mut open = true;
    let mut apply = false;
    egui::Window::new("バックアップ設定").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        ui.checkbox(&mut s.enabled, "編集中のプロジェクトのバックアップを残す");
        ui.add_enabled_ui(s.enabled, |ui| {
            egui::Grid::new("backup_settings").num_columns(2).show(ui, |ui| {
                ui.label("残す世代数");
                ui.add(DragValue::new(&mut s.generations).range(BackupSettings::GENERATIONS).suffix(" 世代"));
                ui.end_row();
                ui.label("残す間隔");
                ui.add(DragValue::new(&mut s.interval_secs).range(BackupSettings::INTERVAL_SECS).suffix(" 秒ごと"));
                ui.end_row();
            });
        });
        ui.add_space(6.0);
        ui.weak("変更があったときだけ残します。上書き保存の前の版も残します。");
        ui.weak("世代数はプロジェクトごとです。超えた分は、次に残すときに古いものから消します。");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("適用").clicked() {
                apply = true;
            }
            let d = BackupSettings::default();
            if ui
                .add_enabled(s != d, egui::Button::new("デフォルトに戻す"))
                .on_hover_text(format!("{} 世代・{} 秒ごとに戻します(「適用」で反映)", d.generations, d.interval_secs))
                .clicked()
            {
                s = d;
            }
        });
    });
    if apply {
        app.settings.backup = s;
        app.status = "バックアップの設定を変更しました".into();
    } else if open {
        app.dialogs.backup_settings = Some(s);
    }
}

fn backups_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some((list, mut index)) = app.dialogs.backups.take() else { return };
    let mut open = true;
    let mut pick: Option<PathBuf> = None;
    let name = |p: &ProjectBackups| p.origin.as_ref().map_or_else(|| "無題のプロジェクト".to_string(), |o| o.display().to_string());
    egui::Window::new("バックアップから開く").open(&mut open).collapsible(false).default_width(520.0).show(ctx, |ui| {
        let Some(current) = list.get(index) else {
            ui.label("バックアップはまだありません。");
            return;
        };
        egui::ComboBox::from_id_salt("backup_project").width(ui.available_width()).selected_text(name(current)).show_ui(ui, |ui| {
            for (i, p) in list.iter().enumerate() {
                ui.selectable_value(&mut index, i, name(p));
            }
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
            for e in &current.entries {
                ui.horizontal(|ui| {
                    if ui.button("開く").clicked() {
                        pick = Some(e.file.clone());
                    }
                    ui.label(&e.when);
                    if e.before_save {
                        ui.weak("上書き保存の前の版");
                    }
                });
            }
        });
        ui.add_space(4.0);
        ui.weak("開いただけでは元のファイルは変わりません。上書き保存すると、開いた版の内容になります。");
    });
    if let Some(file) = pick {
        app.request(Pending::Backup, Some(file));
    } else if open {
        app.dialogs.backups = Some((list, index));
    }
}

fn missing_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some(list) = app.dialogs.missing.take() else { return };
    let mut open = true;
    let mut search = false;
    let mut pick: Option<String> = None;
    egui::Window::new("見つからない素材").open(&mut open).collapsible(false).default_width(560.0).show(ctx, |ui| {
        ui.label(format!("{} 個の素材ファイルが見つかりません。移動した先のフォルダを指定すると、同じ名前のファイルを探して置き換えます。", list.len()));
        ui.add_space(4.0);
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            for p in &list {
                ui.horizontal(|ui| {
                    if ui.small_button("指定…").on_hover_text("このファイルの代わりを選ぶ").clicked() {
                        pick = Some(p.clone());
                    }
                    ui.label(p);
                });
            }
        });
        ui.add_space(6.0);
        if ui.button("フォルダを指定して探す…").clicked() {
            search = true;
        }
    });
    if search {
        if let Some(dir) = rfd::FileDialog::new().set_title("素材を探すフォルダ").pick_folder() {
            app.relink_from(&dir);
            return;
        }
    } else if let Some(from) = pick {
        let name = from.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        if let Some(to) = rfd::FileDialog::new().set_title(format!("{name} の代わりのファイル")).pick_file() {
            app.relink_one(&from, &to);
            return;
        }
    }
    if open {
        app.dialogs.missing = Some(list);
    }
}

fn marker_name_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some((frame, mut name)) = app.dialogs.marker_name.take() else { return };
    let mut open = true;
    let mut apply = false;
    egui::Window::new(format!("マーカー({} フレーム)の名前", frame + 1)).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        let r = ui.text_edit_singleline(&mut name);
        r.request_focus();
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            apply = true;
        }
        if ui.button("適用").clicked() {
            apply = true;
        }
    });
    if apply {
        if app.project.markers.get(&frame) != Some(&name) {
            app.begin_edit();
            app.project.markers.insert(frame, name);
        }
    } else if open {
        app.dialogs.marker_name = Some((frame, name));
    }
}

fn preset_name_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some(mut name) = app.dialogs.preset_name.take() else { return };
    let mut open = true;
    let mut apply = false;
    let exists = crate::presets::list(&crate::presets::default_dir()).iter().any(|(n, _)| *n == name.trim());
    egui::Window::new("エイリアスとして保存").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        ui.label("名前");
        let r = ui.text_edit_singleline(&mut name);
        r.request_focus();
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            apply = true;
        }
        if exists {
            ui.colored_label(egui::Color32::from_rgb(255, 180, 80), "同じ名前のエイリアスを上書きします");
        }
        ui.weak(format!("選択中の {} 個のオブジェクトを、位置関係ごと保存します", app.selection.len()));
        if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("保存")).clicked() {
            apply = true;
        }
    });
    if apply && !name.trim().is_empty() {
        app.save_preset(name.trim());
    } else if open {
        app.dialogs.preset_name = Some(name);
    }
}

fn layer_name_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some((layer, mut name)) = app.dialogs.layer_name.take() else { return };
    let mut open = true;
    let mut apply = false;
    egui::Window::new(format!("レイヤー {} の名前", layer + 1)).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        let r = ui.text_edit_singleline(&mut name);
        r.request_focus();
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            apply = true;
        }
        ui.weak("空にすると「Layer N」の表示に戻ります");
        if ui.button("適用").clicked() {
            apply = true;
        }
    });
    if apply {
        let current = app.project.layers.get(&layer).map(|l| l.name.clone()).unwrap_or_default();
        if current != name {
            app.begin_edit();
            app.project.update_layer(layer, |l| l.name = name);
        }
    } else if open {
        app.dialogs.layer_name = Some((layer, name));
    }
}

fn scene_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some((index, mut info)) = app.dialogs.scene.take() else { return };
    let mut open = true;
    let mut apply = false;
    egui::Window::new(format!("シーン {index} の設定")).open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        egui::Grid::new("scene_settings").num_columns(2).show(ui, |ui| {
            ui.label("名前");
            ui.text_edit_singleline(&mut info.name);
            ui.end_row();
            ui.label("画像サイズ");
            ui.horizontal(|ui| {
                ui.add(DragValue::new(&mut info.width).range(16..=8192));
                ui.label("×");
                ui.add(DragValue::new(&mut info.height).range(16..=8192));
                if ui.small_button("Root と同じ").clicked() {
                    info.width = app.project.settings.width;
                    info.height = app.project.settings.height;
                }
            });
            ui.end_row();
            ui.label("背景");
            ui.checkbox(&mut info.alpha, "透明にする(アルファチャンネルあり)");
            ui.end_row();
        });
        ui.add_space(6.0);
        ui.weak("シーンは「シーン」オブジェクト(番号で指定)で他のシーンに配置できます。");
        if ui.button("適用").clicked() {
            apply = true;
        }
    });
    if apply {
        if app.project.scene_info(index) != Some(&info) {
            app.begin_edit();
            app.project.set_scene_info(index, info);
        }
    } else if open {
        app.dialogs.scene = Some((index, info));
    }
}

fn recovery_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    if app.dialogs.recovery.is_empty() || app.dialogs.confirm.is_some() {
        return;
    }
    let mut action: Option<(usize, bool)> = None;
    let mut later = false;
    egui::Modal::new(egui::Id::new("recovery")).show(ctx, |ui| {
        ui.heading("前回、保存されずに終了したプロジェクトがあります");
        ui.label("自動保存された内容から復元できます。");
        ui.add_space(6.0);
        for (i, o) in app.dialogs.recovery.iter().enumerate() {
            ui.horizontal(|ui| {
                let name = o.original.as_ref().map_or_else(|| "無題のプロジェクト".to_string(), |p| p.display().to_string());
                let when = o
                    .modified
                    .and_then(|m| m.elapsed().ok())
                    .map(|d| format!("({} 分前)", d.as_secs() / 60))
                    .unwrap_or_default();
                ui.label(format!("{name} {when}"));
                if ui.button("復元").clicked() {
                    action = Some((i, true));
                }
                if ui.button("破棄").clicked() {
                    action = Some((i, false));
                }
            });
        }
        ui.add_space(6.0);
        if ui.button("あとで(次回の起動時に再度確認)").clicked() {
            later = true;
        }
    });
    if let Some((i, restore)) = action {
        let orphan = app.dialogs.recovery.remove(i);
        if restore {
            // 復元は 1 つだけ。残りは次回に回す
            app.restore(&orphan);
            app.dialogs.recovery.clear();
        } else {
            orphan.discard();
        }
    }
    if later {
        app.dialogs.recovery.clear();
    }
}

fn confirm_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some((action, path)) = app.dialogs.confirm.clone() else { return };
    let mut close = false;
    egui::Modal::new(egui::Id::new("confirm")).show(ctx, |ui| {
        ui.heading("未保存の変更があります");
        ui.label("変更を保存しますか?");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("保存する").clicked() {
                close = true;
                if app.save() {
                    app.perform(action, path.clone());
                }
            }
            if ui.button("保存しない").clicked() {
                close = true;
                app.dirty = false;
                app.perform(action, path.clone());
            }
            if ui.button("キャンセル").clicked() {
                close = true;
            }
        });
    });
    if close {
        app.dialogs.confirm = None;
    }
}

fn message_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some((title, lines)) = &app.dialogs.message else { return };
    let mut close = false;
    egui::Modal::new(egui::Id::new("message")).show(ctx, |ui| {
        ui.heading(title.as_str());
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for l in lines {
                ui.label(format!("・{l}"));
            }
        });
        ui.add_space(8.0);
        if ui.button("OK").clicked() {
            close = true;
        }
    });
    if close {
        app.dialogs.message = None;
    }
}

fn settings_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    let Some(mut s) = app.dialogs.settings.take() else { return };
    let mut open = true;
    let mut apply = false;
    egui::Window::new("プロジェクト設定").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        egui::Grid::new("settings").num_columns(2).show(ui, |ui| {
            ui.label("画像サイズ");
            ui.horizontal(|ui| {
                ui.add(DragValue::new(&mut s.width).range(16..=8192));
                ui.label("×");
                ui.add(DragValue::new(&mut s.height).range(16..=8192));
            });
            ui.end_row();
            ui.label("フレームレート");
            ui.horizontal(|ui| {
                ui.add(DragValue::new(&mut s.rate.rate).range(1..=240_000));
                ui.label("/");
                ui.add(DragValue::new(&mut s.rate.scale).range(1..=10_000));
                ui.label(format!("= {:.3} fps", s.rate.fps()));
            });
            ui.end_row();
            ui.label("");
            ui.horizontal(|ui| {
                for (label, r) in [("24", FrameRate::new(24, 1)), ("29.97", FrameRate::new(30000, 1001)), ("30", FrameRate::new(30, 1)), ("60", FrameRate::new(60, 1))] {
                    if ui.small_button(label).clicked() {
                        s.rate = r;
                    }
                }
            });
            ui.end_row();
            ui.label("音声サンプリングレート");
            egui::ComboBox::from_id_salt("audio_rate").selected_text(format!("{} Hz", s.audio_rate)).show_ui(ui, |ui| {
                for r in [44100, 48000] {
                    ui.selectable_value(&mut s.audio_rate, r, format!("{r} Hz"));
                }
            });
            ui.end_row();
        });
        ui.add_space(6.0);
        ui.weak("フレームレートを変更しても、オブジェクトのフレーム位置は変わりません。");
        if ui.button("適用").clicked() {
            apply = true;
        }
    });
    if apply {
        if s != app.project.settings {
            app.begin_edit();
            app.project.settings = s;
        }
    } else if open {
        app.dialogs.settings = Some(s);
    }
}

fn exo_dialog(app: &mut UtlApp, ctx: &egui::Context) {
    if !app.dialogs.exo_export {
        return;
    }
    let mut open = true;
    let mut export = false;
    egui::Window::new("AviUtl .exo エクスポート").open(&mut open).collapsible(false).default_width(560.0).show(ctx, |ui| {
        ui.label("AviUtl(Windows)側で素材ファイルを参照できるよう、パスの置き換えルールを設定します。");
        ui.weak("例: /home/user/videos → D:\\videos  (一致しない場合の扱いは下のチェックで指定)");
        ui.add_space(6.0);
        let map = &mut app.settings.path_map;
        let mut remove = None;
        egui::Grid::new("rules").num_columns(3).striped(true).show(ui, |ui| {
            ui.strong("Linux 側のフォルダ");
            ui.strong("Windows 側のフォルダ");
            ui.label("");
            ui.end_row();
            for (i, r) in map.rules.iter_mut().enumerate() {
                ui.text_edit_singleline(&mut r.linux);
                ui.text_edit_singleline(&mut r.windows);
                if ui.small_button("削除").clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });
        if let Some(i) = remove {
            map.rules.remove(i);
        }
        if ui.button("ルールを追加").clicked() {
            map.rules.push(PathRule { linux: String::new(), windows: String::new() });
        }
        ui.checkbox(&mut map.wine_fallback, "一致しないパスは Wine 形式 (Z:\\home\\…) にする");

        // 変換結果のプレビュー
        let files: Vec<String> = app
            .project
            .objects()
            .iter()
            .filter_map(|o| match o.source().and_then(|f| f.get("file")) {
                Some(Value::Path(p)) if !p.is_empty() => Some(p.clone()),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if !files.is_empty() {
            ui.separator();
            ui.strong("変換結果");
            egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                for f in files {
                    ui.monospace(format!("{f}\n  → {}", app.settings.path_map.to_windows(&f)));
                }
            });
        }
        ui.separator();
        ui.weak(".aup(AviUtl プロジェクト)の直接出力は未対応です。AviUtl で新規プロジェクトを作成し、\n書き出した .exo をタイムラインへドラッグ&ドロップしてから .aup として保存してください。");
        if ui.button("エクスポート…").clicked() {
            export = true;
        }
    });
    if export {
        app.export_exo();
    }
    app.dialogs.exo_export = open && !export;
}
