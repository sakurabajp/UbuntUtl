//! アプリケーション状態・メニュー・ショートカット・ファイル操作。

use crate::settings::Settings;
use crate::{autosave, backup, dialogs, export_ui, fonts, keyboard, media_files, presets, preview, properties, proxy_ui, timeline};
use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, Vec2};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use utl_core::{Frame, History, ObjectId, ObjectKind, Project, ProjectSettings, TimelineObject, Value};
use utl_format::{exo, native, ExoOptions};
use utl_audio::{AudioEngine, AudioLibrary};
use utl_media::FrameServer;

const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
const REDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
const REDO2: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const NEW: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);

/// 未保存確認が必要な操作
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    New,
    Open,
    /// 世代バックアップを開く
    Backup,
    Quit,
}

/// 静止画の保存スレッド(結果は画像の大きさ)
type StillJob = std::thread::JoinHandle<Result<(u32, u32), String>>;

/// 音声クリップを保持するサンプルレート(出力時はデバイスのレートへ補間する)
const AUDIO_CLIP_RATE: u32 = 48000;

struct Playback {
    /// 音声デバイスが無いときの代替クロック
    started: Instant,
    start_frame: Frame,
    /// 音声エンジンに渡しているプロジェクト(編集されたら差し替える)
    snapshot: Arc<Project>,
}

pub struct UtlApp {
    pub project: Project,
    pub path: Option<PathBuf>,
    pub dirty: bool,
    history: History,
    /// 連続した編集(ドラッグ中・テキスト入力中)を 1 つの Undo 単位にまとめるためのフラグ
    in_edit: bool,
    /// 主選択(プロパティに表示する)
    pub selected: Option<ObjectId>,
    /// 選択中の全オブジェクト(主選択を含む)
    pub selection: BTreeSet<ObjectId>,
    /// コピーしたオブジェクト(アプリ内)
    clipboard: Vec<TimelineObject>,
    /// 現在フレーム(0 始まり)
    pub frame: Frame,
    playback: Option<Playback>,
    pub timeline: timeline::TimelineState,
    /// 動画・画像のデコード(バックグラウンドスレッド)
    pub media: Arc<FrameServer>,
    /// GPU 合成プレビュー(wgpu が使えない場合は None)
    pub gpu: Option<preview::GpuPreview>,
    pub preview_drag: Option<preview::PreviewDrag>,
    /// プレビューの表示倍率とスクロール
    pub preview_view: preview::PreviewView,
    pub audio_library: Arc<AudioLibrary>,
    /// 音声出力(デバイスが無い場合は None。そのときは無音で実時間クロックを使う)
    audio: Option<AudioEngine>,
    /// 保存される設定(.exo パス変換・出力設定・最近使ったファイルなど)
    pub settings: Settings,
    /// 最後にファイルへ書いた設定(変更検知用)
    settings_saved: Settings,
    autosave: autosave::Autosave,
    backup: backup::Backup,
    pub dialogs: dialogs::DialogState,
    pub export: export_ui::ExportState,
    /// プロキシの作成と適用
    pub proxies: proxy_ui::ProxyManager,
    /// キーボード操作モードの状態
    pub keyboard: keyboard::KeyboardState,
    /// スクラブの音を止める時刻
    scrub_until: Option<Instant>,
    /// フォント一覧の見本画像
    pub font_previews: Arc<std::sync::Mutex<properties::FontPreviews>>,
    /// システムのフォント一覧(起動時に別スレッドで読み込む。読み終わるまでは空)
    pub fonts: Arc<std::sync::OnceLock<Vec<utl_render::raster::FontFamily>>>,
    /// 静止画の保存(バックグラウンド)
    still_job: Option<(StillJob, PathBuf)>,
    pub status: String,
    allow_close: bool,
    title: String,
}

impl UtlApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        fonts::install_japanese_font(&cc.egui_ctx);
        let media = Arc::new(FrameServer::new(utl_media::default_backend()));
        let ctx = cc.egui_ctx.clone();
        media.set_notify(Arc::new(move || ctx.request_repaint()));
        let gpu = cc.wgpu_render_state.as_ref().map(preview::GpuPreview::new);
        let audio_library = Arc::new(AudioLibrary::new(utl_media::default_backend(), AUDIO_CLIP_RATE));
        let (audio, status) = match AudioEngine::new(audio_library.clone()) {
            Ok(engine) => (Some(engine), "準備完了".to_string()),
            Err(e) => (None, format!("音声出力を開けません(無音で再生します): {e}")),
        };
        let settings = Settings::load();
        let mut app = Self {
            project: Project::new(ProjectSettings::default()),
            path: None,
            dirty: false,
            history: History::default(),
            in_edit: false,
            selected: None,
            selection: BTreeSet::new(),
            clipboard: Vec::new(),
            frame: 0,
            playback: None,
            timeline: timeline::TimelineState::default(),
            media,
            gpu,
            preview_drag: None,
            preview_view: preview::PreviewView::default(),
            audio_library,
            audio,
            settings: settings.clone(),
            settings_saved: settings,
            autosave: autosave::Autosave::default(),
            backup: backup::Backup::default(),
            dialogs: dialogs::DialogState::default(),
            export: export_ui::ExportState::default(),
            proxies: proxy_ui::ProxyManager::default(),
            keyboard: keyboard::KeyboardState::default(),
            scrub_until: None,
            still_job: None,
            font_previews: Default::default(),
            fonts: {
                let fonts = Arc::new(std::sync::OnceLock::new());
                let (slot, ctx) = (fonts.clone(), cc.egui_ctx.clone());
                std::thread::spawn(move || {
                    let _ = slot.set(utl_render::raster::system_font_families());
                    ctx.request_repaint();
                });
                fonts
            },
            status,
            allow_close: false,
            title: String::new(),
        };
        if let Some(p) = initial_file {
            app.open_path(&p);
        }
        // 前回異常終了したプロジェクトがあれば復元を提案する
        app.dialogs.recovery = autosave::find_orphans();
        app
    }

    // ------------------------------------------------------------ 編集

    /// プロジェクトを変更する直前に呼ぶ(Undo 用のスナップショットを取る)。
    pub fn begin_edit(&mut self) {
        if !self.in_edit {
            self.history.checkpoint(&self.project);
            self.in_edit = true;
        }
        self.dirty = true;
    }

    /// 単発の編集(削除・分割など)用。前の編集とまとめないよう区切る。
    fn single_edit(&mut self) {
        self.in_edit = false;
        self.begin_edit();
        self.in_edit = false;
    }

    pub fn single_edit_pub(&mut self) {
        self.single_edit();
    }

    /// 選択中のオブジェクトがロックされたレイヤーにあるか(あればステータスに表示)
    fn selected_locked(&mut self) -> bool {
        let locked = self.selected.and_then(|id| self.project.get(id)).is_some_and(|o| self.project.is_locked(o.layer));
        if locked {
            self.status = "ロックされたレイヤーのオブジェクトは編集できません".into();
        }
        locked
    }

    pub fn undo(&mut self) {
        self.in_edit = false;
        if self.history.undo(&mut self.project) {
            self.dirty = true;
            self.fix_selection();
            self.status = "元に戻しました".into();
        }
    }

    pub fn redo(&mut self) {
        self.in_edit = false;
        if self.history.redo(&mut self.project) {
            self.dirty = true;
            self.fix_selection();
            self.status = "やり直しました".into();
        }
    }

    fn fix_selection(&mut self) {
        let project = &self.project;
        self.selection.retain(|id| project.get(*id).is_some());
        if self.selected.is_some_and(|id| project.get(id).is_none()) {
            self.selected = self.selection.iter().next().copied();
        }
    }

    // ------------------------------------------------------------ 選択

    /// `id` と同じグループのオブジェクト(ロックされたレイヤーは除く)
    fn group_of(&self, id: ObjectId) -> Vec<ObjectId> {
        let Some(g) = self.project.get(id).and_then(|o| o.group) else { return vec![id] };
        self.project
            .objects()
            .iter()
            .filter(|o| o.group == Some(g) && (o.id == id || !self.project.is_locked(o.layer)))
            .map(|o| o.id)
            .collect()
    }

    /// `id`(とそのグループ)だけを選択する
    pub fn select_only(&mut self, id: ObjectId) {
        self.selection = self.group_of(id).into_iter().collect();
        self.selection.insert(id);
        self.selected = Some(id);
    }

    /// 選択に追加/選択から外す(Ctrl+クリック)
    pub fn toggle_select(&mut self, id: ObjectId) {
        let members = self.group_of(id);
        if self.is_selected(id) {
            for m in members {
                self.selection.remove(&m);
            }
            if self.selected.is_some_and(|s| !self.selection.contains(&s)) {
                self.selected = self.selection.iter().next().copied();
            }
        } else {
            self.selection.extend(members);
            self.selection.insert(id);
            self.selected = Some(id);
        }
    }

    pub fn add_to_selection(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        for id in ids {
            self.selection.insert(id);
            if self.selected.is_none() {
                self.select_only(id);
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.selection.clear();
    }

    pub fn is_selected(&self, id: ObjectId) -> bool {
        self.selected == Some(id) || self.selection.contains(&id)
    }

    /// 選択中のオブジェクト(存在し、ロックされていないもの)
    pub fn selected_ids(&self) -> Vec<ObjectId> {
        let mut ids: BTreeSet<ObjectId> = self.selection.clone();
        ids.extend(self.selected);
        ids.into_iter()
            .filter(|id| self.project.get(*id).is_some_and(|o| !self.project.is_locked(o.layer)))
            .collect()
    }

    pub fn select_all(&mut self) {
        let ids: Vec<ObjectId> = self.project.objects().iter().filter(|o| !self.project.is_locked(o.layer)).map(|o| o.id).collect();
        self.selection = ids.iter().copied().collect();
        self.selected = ids.first().copied().filter(|_| self.selected.is_none()).or(self.selected);
    }

    pub fn can_move_many(&self, ids: &[ObjectId], dframe: i64, dlayer: i64) -> bool {
        self.project.can_move_many(ids, dframe, dlayer)
    }

    pub fn move_many(&mut self, ids: &[ObjectId], dframe: i64, dlayer: i64) {
        self.project.move_many(ids, dframe, dlayer);
    }

    // ------------------------------------------------------------ クリップボード

    pub fn copy_selection(&mut self) -> bool {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return false;
        }
        self.clipboard = ids.iter().filter_map(|id| self.project.get(*id).cloned()).collect();
        self.status = format!("{} 個のオブジェクトをコピーしました", self.clipboard.len());
        true
    }

    pub fn cut_selection(&mut self) {
        if self.copy_selection() {
            self.delete_selected();
        }
    }

    /// 現在フレームに貼り付ける。元のレイヤーから下へ、全体が重ならずに置ける場所を探す
    pub fn paste(&mut self) {
        if self.clipboard.is_empty() {
            return;
        }
        if let Some(ids) = self.insert_objects(self.clipboard.clone(), self.frame) {
            self.status = format!("{} 個のオブジェクトを貼り付けました", ids.len());
        }
    }

    /// 選択中のオブジェクトをエイリアス `name` として保存する
    pub fn save_preset(&mut self, name: &str) {
        let objs: Vec<TimelineObject> = self.selected_ids().iter().filter_map(|id| self.project.get(*id).cloned()).collect();
        self.status = match presets::save(&presets::default_dir(), name, &objs, &self.project.settings) {
            Ok(p) => format!("エイリアスを保存しました: {}", p.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default()),
            Err(e) => format!("エイリアスを保存できませんでした: {e}"),
        };
    }

    /// エイリアスを現在フレームに追加する
    pub fn add_preset(&mut self, path: &Path) {
        match presets::load(path, &self.format_opts()) {
            Ok(objs) => {
                if let Some(ids) = self.insert_objects(objs, self.frame) {
                    self.status = format!("エイリアスを追加しました({} 個のオブジェクト)", ids.len());
                }
            }
            Err(e) => self.status = e,
        }
    }

    /// 選択中のオブジェクトに、エイリアスの装飾を適用する(内容・長さ・位置はそのまま)
    pub fn apply_preset_style(&mut self, path: &Path) {
        let preset = match presets::load(path, &self.format_opts()) {
            Ok(objs) if objs.len() == 1 => objs.into_iter().next().unwrap(),
            Ok(_) => {
                self.status = "複数のオブジェクトのエイリアスは、装飾の適用には使えません(追加してください)".into();
                return;
            }
            Err(e) => {
                self.status = e;
                return;
            }
        };
        if self.selected_locked() {
            return;
        }
        let ids = self.selected_ids();
        let targets: Vec<ObjectId> = ids.iter().copied().filter(|id| self.project.get(*id).is_some_and(|o| o.kind() == preset.kind())).collect();
        if targets.is_empty() {
            self.status = format!("{}のエイリアスです。同じ種類のオブジェクトを選んでください", preset.kind().label());
            return;
        }
        self.single_edit();
        for id in &targets {
            if let Some(o) = self.project.get_mut(*id) {
                presets::apply_style(o, &preset);
            }
        }
        let skipped = ids.len() - targets.len();
        self.status = if skipped > 0 {
            format!("{} 個に装飾を適用しました(種類の違う {skipped} 個はそのまま)", targets.len())
        } else {
            format!("{} 個に装飾を適用しました", targets.len())
        };
    }

    /// AviUtl のエイリアス(.exa)を読み込んでエイリアスに加える
    pub fn import_exa_files(&mut self, paths: &[PathBuf]) {
        let opts = self.format_opts();
        let mut names = Vec::new();
        let mut problems = Vec::new();
        for p in paths {
            match presets::import_exa(&presets::default_dir(), p, &opts, &self.project.settings) {
                Ok((name, warnings)) => {
                    names.push(name);
                    problems.extend(warnings);
                }
                Err(e) => problems.push(e),
            }
        }
        self.status = format!("{} 個のエイリアスを読み込みました: {}", names.len(), names.join("、"));
        if !problems.is_empty() {
            self.dialogs.show_message("エイリアスの読み込み", problems);
        }
    }

    /// エイリアスを AviUtl 用(.exa)に書き出す(1 つのオブジェクトのもののみ)
    fn export_exa(&mut self, name: &str, path: &Path) {
        let objs = match presets::load(path, &self.format_opts()) {
            Ok(o) if o.len() == 1 => o,
            Ok(_) => {
                self.status = "複数のオブジェクトのエイリアスは .exa にできません(AviUtl のエイリアスは 1 オブジェクト)".into();
                return;
            }
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let Some(mut out) = rfd::FileDialog::new().add_filter("AviUtl エイリアス", &["exa"]).set_file_name(format!("{name}.exa")).save_file() else {
            return;
        };
        if out.extension().is_none() {
            out.set_extension("exa");
        }
        let opts = self.format_opts();
        match utl_format::exa::export(&objs[0], &self.project.settings, &out, &opts) {
            Ok(warnings) => {
                self.status = format!(".exa を書き出しました: {}", out.display());
                if !warnings.is_empty() {
                    self.dialogs.show_message(".exa の書き出し", warnings);
                }
            }
            Err(e) => self.status = format!(".exa を書き出せませんでした: {e}"),
        }
    }

    fn preset_menu(&mut self, ui: &mut egui::Ui) {
        let has_sel = !self.selection.is_empty();
        if ui.add_enabled(has_sel, egui::Button::new("選択中のオブジェクトを保存…")).on_hover_text("複数選ぶと、位置関係ごと 1 つのエイリアスになります(字幕 + フィルタオブジェクトなど)").clicked() {
            let name = self.selected.and_then(|id| self.project.get(id)).map(|o| o.display_name()).unwrap_or_default();
            self.dialogs.preset_name = Some(name.chars().take(30).collect());
            ui.close();
        }
        ui.separator();
        let list = presets::list(&presets::default_dir());
        if list.is_empty() {
            ui.weak("保存したエイリアスはありません");
        }
        for (name, path) in list {
            ui.menu_button(&name, |ui| {
                if ui.button("現在フレームに追加").clicked() {
                    self.add_preset(&path);
                    ui.close();
                }
                if ui.add_enabled(has_sel, egui::Button::new("選択中のオブジェクトに装飾を適用")).on_hover_text("テキストなどの内容・長さ・位置は残して、装飾と効果だけを置き換えます").clicked() {
                    self.apply_preset_style(&path);
                    ui.close();
                }
                if ui.button("AviUtl 用に書き出す(.exa)…").clicked() {
                    self.export_exa(&name, &path);
                    ui.close();
                }
                ui.separator();
                if ui.button("削除").clicked() {
                    self.status = match std::fs::remove_file(&path) {
                        Ok(()) => format!("エイリアス「{name}」を削除しました"),
                        Err(e) => format!("削除できませんでした: {e}"),
                    };
                    ui.close();
                }
            });
        }
        ui.separator();
        if ui.button("AviUtl のエイリアス(.exa)を読み込む…").clicked() {
            if let Some(files) = rfd::FileDialog::new().add_filter("AviUtl エイリアス", &["exa"]).pick_files() {
                self.import_exa_files(&files);
            }
            ui.close();
        }
        if ui.button("保存先のフォルダを開く").clicked() {
            let dir = presets::default_dir();
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
            ui.close();
        }
    }

    /// `objs` を相対位置を保ったまま、先頭が `at` になるよう空いているレイヤーに置いて選択する
    /// (貼り付け・エイリアスの追加)。置けなければ None
    pub fn insert_objects(&mut self, objs: Vec<TimelineObject>, at: Frame) -> Option<Vec<ObjectId>> {
        let base_start = objs.iter().map(|o| o.start).min()?;
        let base_layer = objs.iter().map(|o| o.layer).min()?;
        let Some(top) = self.project.find_paste_layer(&objs, at) else {
            self.status = "置ける場所がありません".into();
            return None;
        };
        self.single_edit();
        // グループ番号は新しく振り直す(元のグループと混ざらないように)
        let mut next_group = self.project.objects().iter().filter_map(|o| o.group).max().unwrap_or(0) + 1;
        let mut remap = std::collections::HashMap::new();
        let mut new_ids = Vec::new();
        for o in objs {
            let mut n = o.clone();
            n.layer = o.layer - base_layer + top;
            n.move_to(o.start - base_start + at);
            n.group = o.group.map(|g| {
                *remap.entry(g).or_insert_with(|| {
                    next_group += 1;
                    next_group - 1
                })
            });
            new_ids.push(self.project.add(n));
        }
        self.clear_selection();
        self.add_to_selection(new_ids.iter().copied());
        Some(new_ids)
    }

    /// 選択中のオブジェクトを 1 つのグループにする / グループを解除する
    pub fn set_group(&mut self, grouped: bool) {
        let ids = self.selected_ids();
        if ids.is_empty() || (grouped && ids.len() < 2) {
            self.status = "グループ化するには 2 つ以上選択してください".into();
            return;
        }
        self.single_edit();
        let g = grouped.then(|| self.project.objects().iter().filter_map(|o| o.group).max().unwrap_or(0) + 1);
        for id in &ids {
            if let Some(o) = self.project.get_mut(*id) {
                o.group = g;
            }
        }
        self.status = if grouped { format!("{} 個をグループ化しました", ids.len()) } else { "グループを解除しました".into() };
    }

    /// 現在フレームにオブジェクトを追加する。
    pub fn add_object(&mut self, kind: ObjectKind, at: Frame, layer: Option<u32>, file: Option<&Path>) -> Option<ObjectId> {
        self.add_object_with(kind, at, layer, file, None)
    }

    /// フィルタ効果 `name` のフィルタオブジェクトを追加する
    pub fn add_filter_object(&mut self, name: &str, at: Frame, layer: Option<u32>) -> Option<ObjectId> {
        let effect = utl_core::Filter::new(name)?;
        self.add_object_with(ObjectKind::FilterObject, at, layer, None, Some(effect))
    }

    fn add_object_with(
        &mut self,
        kind: ObjectKind,
        at: Frame,
        layer: Option<u32>,
        file: Option<&Path>,
        effect: Option<utl_core::Filter>,
    ) -> Option<ObjectId> {
        // 動画・音声は素材の長さに合わせる。分からなければ 5 秒
        let duration = match (kind, file) {
            (ObjectKind::Video | ObjectKind::Audio, Some(f)) => match self.media.probe(f) {
                Ok(info) => info.duration_secs,
                Err(e) => {
                    self.status = format!("{}: {e}", f.display());
                    None
                }
            },
            // シーンチェンジは短く
            (ObjectKind::SceneChange, _) => Some(1.0),
            _ => None,
        };
        let len = self.project.settings.rate.secs_to_frame(duration.unwrap_or(5.0)).max(1);
        let (start, end) = (at, at + len - 1);
        let layer = match layer {
            Some(l) if self.project.can_place(l, start, end, None) => l,
            _ => match self.project.first_free_layer(start, end) {
                Some(l) => l,
                None => {
                    self.status = "空いているレイヤーがありません".into();
                    return None;
                }
            },
        };
        let mut obj = TimelineObject::new(kind, layer, start, end);
        if let Some(effect) = effect {
            obj = TimelineObject::new_filter_object(effect, layer, start, end);
        }
        if let (Some(f), Some(src)) = (file, obj.source_mut()) {
            src.set("file", Value::Path(f.to_string_lossy().into_owned()));
        }
        if kind == ObjectKind::Text
            && let Some(src) = obj.source_mut()
        {
            src.set("text", Value::Text("テキスト".into()));
        }
        self.single_edit();
        let id = self.project.add(obj);
        self.select_only(id);
        self.status = format!("{}を追加しました", kind.label());
        Some(id)
    }

    /// ファイルをドロップしたときの追加。動画は音声とグループ化して 2 レイヤーに置く(AviUtl と同じ挙動)。
    fn add_file(&mut self, path: &Path, layer: Option<u32>) {
        let Some(kind) = utl_media::guess_kind(path) else {
            match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
                Some("utl" | "exo" | "aup2") => self.request(Pending::Open, Some(path.to_path_buf())),
                // AviUtl と同じく、.exa をドロップしたらそのオブジェクトを置く
                Some("exa") => match utl_format::exa::import(path, &self.format_opts()) {
                    Ok((obj, _)) => {
                        let mut obj = obj;
                        if let Some(l) = layer {
                            obj.layer = l;
                        }
                        if self.insert_objects(vec![obj], self.frame).is_some() {
                            self.status = format!("エイリアスを置きました: {}", path.display());
                        }
                    }
                    Err(e) => self.status = format!("{}: {e}", path.display()),
                },
                _ => self.status = format!("未対応のファイルです: {}", path.display()),
            }
            return;
        };
        let at = self.frame;
        let Some(id) = self.add_object(kind, at, layer, Some(path)) else { return };
        let has_audio = self.media.probe(path).is_ok_and(|i| i.has_audio);
        if kind == ObjectKind::Video && has_audio {
            let video_layer = self.project.get(id).map(|o| o.layer);
            if let Some(aid) = self.add_object(ObjectKind::Audio, at, video_layer.map(|l| l + 1), Some(path)) {
                let group = self.project.objects().iter().filter_map(|o| o.group).max().unwrap_or(0) + 1;
                for oid in [id, aid] {
                    if let Some(o) = self.project.get_mut(oid) {
                        o.group = Some(group);
                    }
                }
                self.selected = Some(id);
            }
        }
    }

    pub fn delete_selected(&mut self) {
        if self.selected_locked() {
            return;
        }
        let ids = self.selected_ids();
        if ids.is_empty() {
            return;
        }
        self.single_edit();
        for id in &ids {
            self.project.remove(*id);
        }
        self.clear_selection();
        self.status = format!("{} 個のオブジェクトを削除しました", ids.len());
    }

    /// 選択オブジェクトを削除し、同じレイヤーの後ろを詰める
    pub fn ripple_delete_selected(&mut self) {
        if self.selected_locked() {
            return;
        }
        let ids = self.selected_ids();
        // 詰める先のレイヤーがロックされていたら行わない
        let layers: BTreeSet<u32> = ids.iter().filter_map(|id| self.project.get(*id)).map(|o| o.layer).collect();
        if layers.iter().any(|&l| self.project.is_locked(l)) {
            self.status = "ロックされたレイヤーは詰められません".into();
            return;
        }
        if ids.is_empty() {
            return;
        }
        self.single_edit();
        let n = self.project.ripple_delete(&ids);
        self.clear_selection();
        self.status = format!("{n} 個のオブジェクトを削除して詰めました");
    }

    /// レイヤー `at` に空のレイヤーを挿入する
    pub fn insert_layer(&mut self, at: u32) {
        self.begin_edit();
        if self.project.insert_layer(at) {
            self.status = format!("レイヤー {} に挿入しました", at + 1);
        } else {
            self.status = "最下段のレイヤーにオブジェクトがあるため挿入できません".into();
        }
    }

    /// レイヤー `at` をオブジェクトごと削除する
    pub fn delete_layer(&mut self, at: u32) {
        if self.project.is_locked(at) {
            self.status = "ロックされたレイヤーは削除できません".into();
            return;
        }
        self.begin_edit();
        let n = self.project.delete_layer(at);
        self.fix_selection();
        self.status = format!("レイヤー {} を削除しました(オブジェクト {n} 個)", at + 1);
    }

    /// 見つからない素材があれば再指定の画面を出す(`quiet` なら無いときは何もしない)
    pub fn check_missing_media(&mut self, quiet: bool) {
        let lost = media_files::missing(&self.project);
        if lost.is_empty() {
            if !quiet {
                self.status = "見つからない素材はありません".into();
            }
        } else {
            self.dialogs.missing = Some(lost);
        }
    }

    /// 見つからない素材を `dir` 以下から探して置き換える
    pub fn relink_from(&mut self, dir: &Path) {
        let mut p = self.project.clone();
        let (fixed, still) = media_files::relink(&mut p, dir);
        if fixed > 0 {
            self.begin_edit();
            self.project = p;
            self.media.clear_errors();
        }
        self.status = format!("{fixed} 個の素材を見つけました(残り {} 個)", still.len());
        self.dialogs.missing = (!still.is_empty()).then_some(still);
    }

    /// 素材 `from` を `to` に差し替える
    pub fn relink_one(&mut self, from: &str, to: &Path) {
        self.begin_edit();
        let n = self.project.replace_media_path(from, &to.to_string_lossy());
        self.media.clear_errors();
        self.status = format!("{n} 個のオブジェクトの素材を差し替えました");
        let still = media_files::missing(&self.project);
        self.dialogs.missing = (!still.is_empty()).then_some(still);
    }

    /// 素材をフォルダにまとめ、プロジェクトもそこへ保存する
    pub fn collect_media(&mut self) {
        let Some(dir) = rfd::FileDialog::new().set_title("素材とプロジェクトをまとめるフォルダ").pick_folder() else { return };
        let mut p = self.project.clone();
        let result = media_files::collect(&mut p, &dir.join("素材"));
        match result {
            Ok((copied, lost)) => {
                let stem = self.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| "project".into(), |s| s.to_string_lossy().into_owned());
                self.begin_edit();
                self.project = p;
                self.media.clear_errors();
                if self.save_to(&dir.join(format!("{stem}.{}", native::EXTENSION))) {
                    self.status = format!("素材 {copied} 個をコピーし、{} に保存しました", dir.display());
                }
                if !lost.is_empty() {
                    let mut lines = vec!["次の素材は見つからなかったためコピーしていません:".to_string()];
                    lines.extend(lost);
                    self.dialogs.show_message("素材の収集", lines);
                }
            }
            Err(e) => self.dialogs.show_message("素材を収集できませんでした", vec![e]),
        }
    }

    pub fn add_midpoint(&mut self, id: ObjectId, frame: Frame) {
        if self.project.get(id).is_some_and(|o| self.project.is_locked(o.layer)) {
            self.status = "ロックされたレイヤーのオブジェクトは編集できません".into();
            return;
        }
        let ok = self.project.get(id).is_some_and(|o| frame > o.start && frame <= o.end && !o.midpoints.contains(&frame));
        if ok {
            self.single_edit();
            if let Some(o) = self.project.get_mut(id) {
                o.add_midpoint(frame);
            }
            self.status = "中間点を追加しました".into();
        } else {
            self.status = "ここには中間点を追加できません".into();
        }
    }

    pub fn remove_midpoint(&mut self, id: ObjectId, index: usize) {
        if self.project.get(id).is_some_and(|o| index < o.midpoints.len()) {
            self.single_edit();
            if let Some(o) = self.project.get_mut(id) {
                o.remove_midpoint(index);
            }
            self.status = "中間点を削除しました".into();
        }
    }

    /// ファイルの読み書きの設定(パス変換と、動画の再生位置の 秒 ⇔ フレーム番号 の換算に使う素材の fps)
    pub fn format_opts(&self) -> ExoOptions {
        let media = self.media.clone();
        let video_fps = utl_format::VideoFps(Arc::new(move |path: &str| {
            (!path.is_empty()).then(|| media.probe(Path::new(path)).ok()).flatten().map(|i| i.fps()).filter(|f| *f > 0.0)
        }));
        ExoOptions { path_map: self.settings.path_map.clone(), video_fps: Some(video_fps) }
    }

    /// 現在フレームで、選択中のオブジェクト(グループならグループ全体)をまとめて分割する。
    /// 分割したオブジェクトを含むグループは、既定では解除する(設定で、前後を別のグループにすることもできる)
    pub fn split_selected(&mut self) {
        if self.selected_locked() {
            return;
        }
        let frame = self.frame;
        let ids = self.selected_ids();
        if !ids.iter().any(|id| self.project.get(*id).is_some_and(|o| frame > o.start && frame <= o.end)) {
            self.status = "現在フレームが選択オブジェクトの範囲外のため分割できません".into();
            return;
        }
        self.single_edit();
        let n = self.project.split_many(&ids, frame, self.settings.keep_group_on_split);
        self.fix_selection();
        self.status = if n == 1 { "分割しました".into() } else { format!("{n} 個をまとめて分割しました") };
    }

    /// 別のプロジェクト(.utl / .exo / .aup2)の中身を、現在フレームの空いているレイヤーに置く
    /// (シーンも含めて。詳しくは [`Project::insert_project`])
    pub fn insert_project_file(&mut self, path: &Path) {
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        let opts = self.format_opts();
        let loaded = match ext.as_deref() {
            Some("exo") => exo::import(path, &opts),
            Some("aup2") => utl_format::aup2::import(path, &opts),
            _ => native::load_with(path, &opts),
        };
        let loaded = match loaded {
            Ok(l) => l,
            Err(e) => {
                self.dialogs.show_message("挿入できませんでした", vec![format!("{}: {e}", path.display())]);
                return;
            }
        };
        // 失敗したら元に戻せるよう、複製に対して試す
        let mut trial = self.project.clone();
        match trial.insert_project(loaded.project, self.frame) {
            Ok(report) => {
                self.single_edit();
                self.project = trial;
                self.clear_selection();
                self.add_to_selection(report.ids.iter().copied());
                let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                self.status = format!("{name} を挿入しました(オブジェクト {} 個・シーン {} 個)", report.ids.len(), report.scenes);
                let warnings: Vec<String> = loaded.warnings.into_iter().chain(report.warnings).collect();
                if !warnings.is_empty() {
                    self.dialogs.show_message("挿入時の注意", warnings);
                }
                self.check_missing_media(true);
            }
            Err(e) => self.dialogs.show_message("挿入できませんでした", vec![format!("{}: {e}", path.display())]),
        }
    }

    // ------------------------------------------------------------ 再生

    pub fn is_playing(&self) -> bool {
        self.playback.is_some()
    }

    pub fn toggle_play(&mut self) {
        if self.playback.is_some() {
            self.stop_playback();
            return;
        }
        if self.frame + 1 >= self.project.length() {
            self.frame = 0;
        }
        self.start_playback(self.frame);
    }

    fn start_playback(&mut self, from: Frame) {
        let snapshot = Arc::new(self.project.clone());
        if let Some(audio) = &self.audio {
            audio.play(snapshot.clone(), self.project.settings.rate.frame_to_secs(from));
        }
        self.playback = Some(Playback { started: Instant::now(), start_frame: from, snapshot });
    }

    fn stop_playback(&mut self) {
        self.playback = None;
        if let Some(audio) = &self.audio {
            audio.stop();
        }
    }

    /// 編集するシーンを切り替える(編集操作ではないので Undo には積まない)
    pub fn switch_scene(&mut self, index: u32) {
        if index == self.project.current_scene() {
            return;
        }
        self.stop_playback();
        self.clear_selection();
        self.in_edit = false;
        if self.project.switch_scene(index) {
            self.frame = self.frame.min(self.project.length().saturating_sub(1));
            self.status = format!("{} を編集中", self.project.scene_name(index));
        }
    }

    /// 新しいシーンを作って切り替える
    pub fn new_scene(&mut self) {
        self.begin_edit();
        match self.project.add_scene() {
            Some(index) => {
                self.switch_scene(index);
                self.dialogs.open_scene(index, &self.project);
            }
            None => self.status = format!("シーンは {} 個までです", utl_core::MAX_SCENES - 1),
        }
    }

    pub fn seek(&mut self, frame: Frame) {
        self.frame = frame;
        if self.playback.is_some() {
            self.start_playback(frame);
        }
    }

    /// 使われている音声ファイルのデコードを先に始めておく(再生開始時に無音にならないように)
    fn warm_audio_clips(&self) {
        // シーン(音声)から鳴らすものも含めて、全シーンの音声を読み込んでおく
        for o in self.project.views().flat_map(|v| v.objects.iter()) {
            if o.audio
                && let Some(Value::Path(p)) = o.source().and_then(|f| f.get("file"))
                && !p.is_empty()
            {
                self.audio_library.clip(Path::new(p));
            }
        }
    }

    /// 現在フレームのマーカーを付ける / 外す
    pub fn toggle_marker(&mut self) {
        self.single_edit();
        let f = self.frame;
        self.status = if self.project.toggle_marker(f) { format!("マーカーを付けました({} フレーム)", f + 1) } else { "マーカーを外しました".into() };
    }

    /// 前後のマーカーへ移動する
    pub fn jump_marker(&mut self, dir: i32) {
        match self.project.neighbor_marker(self.frame, dir) {
            Some(f) => {
                self.seek(f);
                self.reveal_selected();
            }
            None => self.status = "その方向にマーカーはありません".into(),
        }
    }

    /// タイムラインのドラッグで位置を動かしたとき、その位置の音を短く鳴らす(スクラブ)
    pub fn scrub_audio(&mut self) {
        if self.is_playing() || !self.settings.scrub {
            return;
        }
        let Some(audio) = &self.audio else { return };
        audio.play(Arc::new(self.project.clone()), self.project.settings.rate.frame_to_secs(self.frame));
        self.scrub_until = Some(Instant::now() + std::time::Duration::from_millis(90));
    }

    fn tick_scrub(&mut self, ctx: &egui::Context) {
        let Some(until) = self.scrub_until else { return };
        if Instant::now() >= until {
            if !self.is_playing()
                && let Some(audio) = &self.audio
            {
                audio.stop();
            }
            self.scrub_until = None;
        } else {
            ctx.request_repaint_after(until - Instant::now());
        }
    }

    fn tick_playback(&mut self, ctx: &egui::Context) {
        let Some(pb) = &mut self.playback else { return };
        // 再生中の編集を音声にも反映する
        if *pb.snapshot != self.project {
            pb.snapshot = Arc::new(self.project.clone());
            if let Some(audio) = &self.audio {
                audio.set_project(pb.snapshot.clone());
            }
        }
        let rate = self.project.settings.rate;
        // 音声の再生位置を基準クロックにする(音声デバイスが無ければ実時間)
        let secs = match &self.audio {
            Some(audio) => audio.position_secs(),
            None => rate.frame_to_secs(pb.start_frame) + pb.started.elapsed().as_secs_f64(),
        };
        let f = rate.secs_to_frame(secs + 1e-6);
        let len = self.project.length();
        if f + 1 >= len {
            self.frame = len.saturating_sub(1);
            self.stop_playback();
        } else {
            self.frame = f;
            ctx.request_repaint();
        }
    }

    // ------------------------------------------------------------ ファイル

    /// 未保存の変更があれば確認してから実行する。
    pub fn request(&mut self, action: Pending, open_path: Option<PathBuf>) {
        if self.dirty {
            self.dialogs.confirm = Some((action, open_path));
        } else {
            self.perform(action, open_path);
        }
    }

    pub fn perform(&mut self, action: Pending, open_path: Option<PathBuf>) {
        match action {
            Pending::New => {
                self.replace_project(Project::new(ProjectSettings::default()), None);
                self.status = "新規プロジェクト".into();
            }
            Pending::Open => {
                let path = open_path.or_else(|| {
                    rfd::FileDialog::new()
                        .add_filter("プロジェクト / AviUtl オブジェクト・ExEdit2 プロジェクト", &[native::EXTENSION, exo::EXTENSION, utl_format::aup2::EXTENSION])
                        .pick_file()
                });
                if let Some(p) = path {
                    self.open_path(&p);
                }
            }
            Pending::Backup => {
                if let Some(p) = open_path {
                    self.open_backup(&p);
                }
            }
            Pending::Quit => self.allow_close = true,
        }
    }

    fn replace_project(&mut self, project: Project, path: Option<PathBuf>) {
        self.project = project;
        self.path = path;
        self.dirty = false;
        self.backup.reset();
        self.history.clear();
        self.in_edit = false;
        self.clear_selection();
        self.stop_playback();
        self.frame = 0;
        // 新しいプロジェクトで使わない音声クリップを解放する
        let used: std::collections::HashSet<String> = self
            .project
            .views()
            .flat_map(|v| v.objects.iter())
            .filter_map(|o| o.source().and_then(|f| f.get("file")).and_then(Value::as_str).map(str::to_string))
            .collect();
        self.audio_library.retain(|p| used.contains(p.to_string_lossy().as_ref()));
    }

    /// 自動保存から復元する(元のファイルがあればそのパスで、未保存の状態として開く)
    pub fn restore(&mut self, orphan: &autosave::Orphan) {
        match native::load_with(&orphan.file, &self.format_opts()) {
            Ok(loaded) => {
                self.replace_project(loaded.project, orphan.original.clone());
                self.dirty = true;
                orphan.discard();
                self.status = "自動保存から復元しました(保存すると元のファイルに上書きします)".into();
            }
            Err(e) => self.dialogs.show_message("復元できませんでした", vec![e.to_string()]),
        }
    }

    /// バックアップを開く(元のファイルのパスで、未保存の状態として開く)
    fn open_backup(&mut self, file: &Path) {
        match native::load_with(file, &self.format_opts()) {
            Ok(loaded) => {
                self.replace_project(loaded.project, backup::origin_of_file(file));
                self.dirty = true;
                self.status = "バックアップを開きました(上書き保存すると、元のファイルがこの内容になります)".into();
                if !loaded.warnings.is_empty() {
                    self.dialogs.show_message("読み込み時の警告", loaded.warnings);
                }
                self.check_missing_media(true);
            }
            Err(e) => self.dialogs.show_message("バックアップを開けませんでした", vec![format!("{}: {e}", file.display())]),
        }
    }

    pub fn open_path(&mut self, path: &Path) {
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        let opts = self.format_opts();
        // .exo / .aup2 はネイティブ形式ではないので、保存時は名前を付けて保存させる
        let is_exo = matches!(ext.as_deref(), Some("exo" | "aup2"));
        let result = match ext.as_deref() {
            Some("exo") => exo::import(path, &opts),
            Some("aup2") => utl_format::aup2::import(path, &opts),
            _ => native::load_with(path, &opts),
        };
        match result {
            Ok(loaded) => {
                let native_path = (!is_exo).then(|| path.to_path_buf());
                self.replace_project(loaded.project, native_path);
                if is_exo {
                    self.dirty = true;
                }
                self.status = format!("読み込みました: {}", path.display());
                self.settings.push_recent(path);
                if !loaded.warnings.is_empty() {
                    self.dialogs.show_message("読み込み時の警告", loaded.warnings);
                }
                self.check_missing_media(true);
            }
            Err(e) => self.dialogs.show_message("読み込みに失敗しました", vec![format!("{}: {e}", path.display())]),
        }
    }

    pub fn save(&mut self) -> bool {
        match self.path.clone() {
            Some(p) => self.save_to(&p),
            None => self.save_as(),
        }
    }

    pub fn save_as(&mut self) -> bool {
        let Some(mut p) = rfd::FileDialog::new()
            .add_filter("UbuntUtl プロジェクト", &[native::EXTENSION])
            .set_file_name("untitled.utl")
            .save_file()
        else {
            return false;
        };
        if p.extension().is_none() {
            p.set_extension(native::EXTENSION);
        }
        self.save_to(&p)
    }

    fn save_to(&mut self, path: &Path) -> bool {
        // バックアップに失敗しても、保存そのものは続ける
        let backup_error = self.backup.before_save(path, &self.settings.backup).err();
        match native::save(&self.project, path) {
            Ok(()) => {
                self.backup.saved(path);
                self.path = Some(path.to_path_buf());
                self.dirty = false;
                self.status = match backup_error {
                    None => format!("保存しました: {}", path.display()),
                    Some(e) => format!("保存しました(前の版のバックアップは残せませんでした: {e}): {}", path.display()),
                };
                self.settings.push_recent(path);
                true
            }
            Err(e) => {
                self.dialogs.show_message("保存に失敗しました", vec![e.to_string()]);
                false
            }
        }
    }

    pub fn export_exo(&mut self) {
        let stem = self
            .path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned());
        let Some(mut p) = rfd::FileDialog::new()
            .add_filter("AviUtl オブジェクトファイル", &[exo::EXTENSION])
            .set_file_name(format!("{stem}.exo"))
            .save_file()
        else {
            return;
        };
        if p.extension().is_none() {
            p.set_extension(exo::EXTENSION);
        }
        match exo::export(&self.project, &p, &self.format_opts()) {
            Ok(warnings) => {
                self.status = format!(".exo をエクスポートしました: {}", p.display());
                if !warnings.is_empty() {
                    self.dialogs.show_message("エクスポート時の警告", warnings);
                }
            }
            Err(e) => self.dialogs.show_message("エクスポートに失敗しました", vec![e.to_string()]),
        }
    }

    // ------------------------------------------------------------ UI

    fn update_title(&mut self, ctx: &egui::Context) {
        let name = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| "無題".into(), |n| n.to_string_lossy().into_owned());
        let scene = match self.project.current_scene() {
            0 => String::new(),
            i => format!(" [{}]", self.project.scene_name(i)),
        };
        let title = format!("{}{name}{scene} - UbuntUtl", if self.dirty { "*" } else { "" });
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_shortcut(&SAVE)) {
            self.save();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&OPEN)) {
            self.request(Pending::Open, None);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&NEW)) {
            self.request(Pending::New, None);
        }
        // テキスト入力中はエディタ側のキー操作を優先する
        if ctx.wants_keyboard_input() {
            return;
        }
        if ctx.input_mut(|i| i.consume_shortcut(&REDO2) || i.consume_shortcut(&REDO)) {
            self.redo();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&UNDO)) {
            self.undo();
        }
        let (space, del, left, right, home, end, split) = ctx.input(|i| {
            let p = |k| i.key_pressed(k) && i.modifiers.is_none();
            (
                p(Key::Space),
                p(Key::Delete),
                // Ctrl+←→ はマーカーへの移動に使う
                i.key_pressed(Key::ArrowLeft) && !i.modifiers.command,
                i.key_pressed(Key::ArrowRight) && !i.modifiers.command,
                p(Key::Home),
                p(Key::End),
                p(Key::S),
            )
        });
        let cmd = |key| KeyboardShortcut::new(Modifiers::COMMAND, key);
        // egui はコピー/切り取り/貼り付けをキー入力ではなく専用イベントで送ることがあるので、
        // どちらで来ても 1 回だけ実行する
        let (ev_copy, ev_cut, ev_paste) = ctx.input(|i| {
            i.events.iter().fold((false, false, false), |r, e| match e {
                egui::Event::Copy => (true, r.1, r.2),
                egui::Event::Cut => (r.0, true, r.2),
                egui::Event::Paste(_) => (r.0, r.1, true),
                _ => r,
            })
        });
        let copy = ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::C))) | ev_copy;
        let cut = ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::X))) | ev_cut;
        let paste = ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::V))) | ev_paste;
        if copy {
            self.copy_selection();
        }
        if cut {
            self.cut_selection();
        }
        if paste {
            self.paste();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::A))) {
            self.select_all();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::ArrowLeft))) {
            self.jump_marker(-1);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::ArrowRight))) {
            self.jump_marker(1);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::M)) {
            self.toggle_marker();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::SHIFT, Key::Delete))) {
            self.ripple_delete_selected();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::G))) {
            self.set_group(false);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&cmd(Key::G))) {
            self.set_group(true);
        }
        let midpoint = ctx.input(|i| i.key_pressed(Key::P) && i.modifiers.is_none());
        if midpoint && let Some(id) = self.selected {
            self.add_midpoint(id, self.frame);
        }
        if space {
            self.toggle_play();
        }
        if del {
            self.delete_selected();
        }
        if split {
            self.split_selected();
        }
        if left {
            self.seek(self.frame.saturating_sub(1));
        }
        if right {
            self.seek(self.frame + 1);
        }
        if home {
            self.seek(0);
        }
        if end {
            self.seek(self.project.length().saturating_sub(1));
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("ファイル", |ui| {
                if ui.add(egui::Button::new("新規作成").shortcut_text("Ctrl+N")).clicked() {
                    self.request(Pending::New, None);
                    ui.close();
                }
                if ui.add(egui::Button::new("開く…").shortcut_text("Ctrl+O")).clicked() {
                    self.request(Pending::Open, None);
                    ui.close();
                }
                if ui.button("プロジェクトを現在位置に挿入…").on_hover_text("別の .utl などの中身(シーンを含む)を、現在フレームの空いているレイヤーに置きます").clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .add_filter("プロジェクト / AviUtl オブジェクト・ExEdit2 プロジェクト", &[native::EXTENSION, exo::EXTENSION, utl_format::aup2::EXTENSION])
                        .pick_file()
                    {
                        self.insert_project_file(&p);
                    }
                    ui.close();
                }
                let recent = self.settings.recent.clone();
                ui.add_enabled_ui(!recent.is_empty(), |ui| {
                    ui.menu_button("最近使ったファイル", |ui| {
                        for p in recent {
                            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                            if ui.button(name).on_hover_text(p.display().to_string()).clicked() {
                                if p.exists() {
                                    self.request(Pending::Open, Some(p.clone()));
                                } else {
                                    self.settings.recent.retain(|r| *r != p);
                                    self.status = format!("ファイルが見つかりません: {}", p.display());
                                }
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button("履歴を消去").clicked() {
                            self.settings.recent.clear();
                            ui.close();
                        }
                    });
                });
                if ui.button("バックアップから開く…").on_hover_text("編集中や上書き保存の前に自動で残した、以前の版を開きます").clicked() {
                    self.dialogs.open_backups(self.path.as_deref());
                    ui.close();
                }
                ui.separator();
                if ui.add(egui::Button::new("上書き保存").shortcut_text("Ctrl+S")).clicked() {
                    self.save();
                    ui.close();
                }
                if ui.button("名前を付けて保存…").clicked() {
                    self.save_as();
                    ui.close();
                }
                ui.separator();
                if ui.button("AviUtl .exo をインポート…").clicked() {
                    self.request(Pending::Open, None);
                    ui.close();
                }
                if ui.button("AviUtl .exo をエクスポート…").clicked() {
                    self.dialogs.exo_export = true;
                    ui.close();
                }
                ui.separator();
                let busy = self.export.is_running();
                if ui.add_enabled(!busy, egui::Button::new("動画ファイルを出力…")).clicked() {
                    self.export.open = true;
                    ui.close();
                }
                if ui.add_enabled(self.still_job.is_none(), egui::Button::new("現在のフレームを画像で保存…")).clicked() {
                    self.save_still(false);
                    ui.close();
                }
                if ui.add_enabled(self.still_job.is_none(), egui::Button::new("現在のフレームを画像で保存(背景を透過)…")).clicked() {
                    self.save_still(true);
                    ui.close();
                }
                ui.separator();
                if ui.button("見つからない素材を探す…").clicked() {
                    self.check_missing_media(false);
                    ui.close();
                }
                if ui.button("素材を収集して保存…").on_hover_text("使っている素材を 1 つのフォルダにコピーし、プロジェクトもそこへ保存します").clicked() {
                    self.collect_media();
                    ui.close();
                }
                ui.separator();
                if ui.button("終了").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    ui.close();
                }
            });
            ui.menu_button("編集", |ui| {
                let undo = egui::Button::new("元に戻す").shortcut_text("Ctrl+Z");
                if ui.add_enabled(self.history.can_undo(), undo).clicked() {
                    self.undo();
                    ui.close();
                }
                let redo = egui::Button::new("やり直し").shortcut_text("Ctrl+Y");
                if ui.add_enabled(self.history.can_redo(), redo).clicked() {
                    self.redo();
                    ui.close();
                }
                ui.separator();
                let has_sel = self.selected.is_some();
                if ui.add_enabled(has_sel, egui::Button::new("現在フレームで分割").shortcut_text("S")).clicked() {
                    self.split_selected();
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(has_sel, egui::Button::new("コピー").shortcut_text("Ctrl+C")).clicked() {
                    self.copy_selection();
                    ui.close();
                }
                if ui.add_enabled(has_sel, egui::Button::new("切り取り").shortcut_text("Ctrl+X")).clicked() {
                    self.cut_selection();
                    ui.close();
                }
                if ui.add_enabled(!self.clipboard.is_empty(), egui::Button::new("現在フレームに貼り付け").shortcut_text("Ctrl+V")).clicked() {
                    self.paste();
                    ui.close();
                }
                if ui.add(egui::Button::new("すべて選択").shortcut_text("Ctrl+A")).clicked() {
                    self.select_all();
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(has_sel, egui::Button::new("グループ化").shortcut_text("Ctrl+G")).clicked() {
                    self.set_group(true);
                    ui.close();
                }
                if ui.add_enabled(has_sel, egui::Button::new("グループ解除").shortcut_text("Ctrl+Shift+G")).clicked() {
                    self.set_group(false);
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(has_sel, egui::Button::new("削除").shortcut_text("Delete")).clicked() {
                    self.delete_selected();
                    ui.close();
                }
            });
            ui.menu_button("オブジェクト追加", |ui| {
                ui.menu_button("フィルタオブジェクト", |ui| {
                    ui.weak("上のレイヤーまでの合成結果にかける");
                    for def in utl_core::registry::effects(false) {
                        if ui.button(def.name).clicked() {
                            self.add_filter_object(def.name, self.frame, None);
                            ui.close();
                        }
                    }
                    ui.separator();
                    ui.weak("音声(上のレイヤーの音にかける)");
                    for def in utl_core::registry::effects(true) {
                        if ui.button(def.name).clicked() {
                            self.add_filter_object(def.name, self.frame, None);
                            ui.close();
                        }
                    }
                });
                for kind in ObjectKind::CREATABLE {
                    if ui.button(kind.label()).clicked() {
                        let file = if kind.uses_file() { pick_media_file(kind) } else { None };
                        if !kind.uses_file() || file.is_some() {
                            match file {
                                Some(f) => self.add_file(&f, None),
                                None => {
                                    self.add_object(kind, self.frame, None, None);
                                }
                            }
                        }
                        ui.close();
                    }
                }
            });
            ui.menu_button("エイリアス", |ui| self.preset_menu(ui));
            ui.menu_button("プロキシ", |ui| self.proxy_menu(ui));
            ui.menu_button("設定", |ui| {
                if ui.button("プロジェクト設定…").clicked() {
                    self.dialogs.open_settings(&self.project.settings);
                    ui.close();
                }
                if ui.button(".exo パス変換設定…").clicked() {
                    self.dialogs.exo_export = true;
                    ui.close();
                }
                if ui.button("バックアップ設定…").clicked() {
                    self.dialogs.backup_settings = Some(self.settings.backup);
                    ui.close();
                }
                ui.separator();
                ui.checkbox(&mut self.settings.keep_group_on_split, "分割後もグループを保つ").on_hover_text(
                    "オン: 分割したグループは、切れ目の前と後ろを別々のグループにします\nオフ: 分割したオブジェクトを含むグループは解除します",
                );
                ui.checkbox(&mut self.settings.scrub, "スクラブ再生").on_hover_text("タイムラインの位置をドラッグしたとき、その位置の音を短く鳴らします");
                ui.checkbox(&mut self.settings.keyboard_mode, "キーボード操作モード (F2)")
                    .on_hover_text("マウスをほとんど使わずに編集するモード。Tab でタイムライン ⇔ プロパティ、F1 で操作の一覧");
                ui.checkbox(&mut self.settings.hw_decode, "ハードウェアデコード (VA-API)")
                    .on_hover_text(format!("状態: {}\n切り替えは、これから開く動画に効きます", utl_media::hw_decode_status()));
            });
        });
    }

    /// 現在のフレームを PNG で保存する(プレビューと同じ、編集中のシーンを原寸で)
    pub fn save_still(&mut self, transparent: bool) {
        let Some((device, queue)) = self.gpu.as_ref().map(|g| g.device_queue()) else {
            self.status = "GPU を初期化できていないため保存できません".into();
            return;
        };
        let stem = self.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned());
        let Some(mut path) = rfd::FileDialog::new()
            .add_filter("PNG 画像", &["png"])
            .set_file_name(format!("{stem}_{:05}.png", self.frame + 1))
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("png");
        }
        let (project, frame, out) = (self.project.clone(), self.frame, path.clone());
        let handle = std::thread::spawn(move || utl_export::export_still(device, queue, &project, frame, &out, transparent));
        self.still_job = Some((handle, path));
        self.status = "画像を保存しています…".into();
    }

    fn poll_still(&mut self, ctx: &egui::Context) {
        let Some((handle, _)) = &self.still_job else { return };
        if !handle.is_finished() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let (handle, path) = self.still_job.take().unwrap();
        self.status = match handle.join() {
            Ok(Ok((w, h))) => format!("画像を保存しました({w}x{h}): {}", path.display()),
            Ok(Err(e)) => format!("画像を保存できませんでした: {e}"),
            Err(_) => "画像の保存中にエラーが発生しました".into(),
        };
    }

    /// 選択中の動画オブジェクトのファイル
    pub fn selected_video_paths(&self) -> BTreeSet<PathBuf> {
        proxy_ui::video_paths(self.selected_ids().iter().filter_map(|id| self.project.get(*id)))
    }

    /// プロキシの作成を予約する
    pub fn create_proxies(&mut self, paths: BTreeSet<PathBuf>) {
        let requested = paths.len();
        let n = self.proxies.enqueue(paths);
        self.status = match (requested, n) {
            (0, _) => "動画オブジェクトがありません".into(),
            (_, 0) => "プロキシは作成済みです".into(),
            (_, n) => format!("{n} 個のプロキシを作成します"),
        };
        if !self.settings.use_proxy && n > 0 {
            self.settings.use_proxy = true;
        }
    }

    fn proxy_menu(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.settings.use_proxy, "プレビューでプロキシを使う")
            .on_hover_text("作成済みのプロキシ(縮小した編集用の動画)でプレビューします。書き出しには常に元の動画を使います");
        ui.separator();
        let selected = self.selected_video_paths();
        if ui.add_enabled(!selected.is_empty(), egui::Button::new("選択中の動画のプロキシを作成")).clicked() {
            self.create_proxies(selected);
            ui.close();
        }
        if ui.button("すべての動画のプロキシを作成").clicked() {
            self.create_proxies(proxy_ui::all_video_paths(&self.project));
            ui.close();
        }
        if ui.add_enabled(self.proxies.is_running(), egui::Button::new("作成を中止")).clicked() {
            self.proxies.cancel_all();
            ui.close();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("プロキシの高さ");
            for h in [360u32, 540, 720] {
                ui.selectable_value(&mut self.settings.proxy_height, h, format!("{h}p"));
            }
        })
        .response
        .on_hover_text("これから作成するプロキシの大きさ。小さいほど軽く、粗くなります");
        let mb = self.proxies.cache_bytes() as f64 / 1_048_576.0;
        if ui.button(format!("作成済みのプロキシを削除 ({mb:.0} MB)")).clicked() {
            self.status = match self.proxies.clear_cache(&self.media, &self.project) {
                Ok(()) => "プロキシを削除しました".into(),
                Err(e) => format!("プロキシを削除できませんでした: {e}"),
            };
            ui.close();
        }
        ui.weak(format!("保存先: {}", self.proxies.dir.display()));
        ui.separator();
        // 長い音声(10 分を超えるもの)のキャッシュ
        let audio_dir = crate::settings::cache_dir().join("audio");
        let audio_mb = std::fs::read_dir(&audio_dir)
            .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum::<u64>())
            .unwrap_or(0) as f64
            / 1_048_576.0;
        if ui.button(format!("長い音声のキャッシュを削除 ({audio_mb:.0} MB)")).on_hover_text("10 分を超える音声は、デコードした結果をここに置いて使い回します(消しても、次に使うときに作り直します)").clicked() {
            let removed = std::fs::read_dir(&audio_dir).map(|rd| rd.flatten().filter(|e| std::fs::remove_file(e.path()).is_ok()).count()).unwrap_or(0);
            self.status = format!("音声のキャッシュを削除しました({removed} 個のファイル)");
            ui.close();
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let current = self.project.current_scene();
            let mut chosen = None;
            egui::ComboBox::from_id_salt("scene")
                .selected_text(self.project.scene_name(current))
                .show_ui(ui, |ui| {
                    for i in self.project.scene_ids() {
                        let label = if i == 0 { "Root".to_string() } else { format!("{i}: {}", self.project.scene_name(i)) };
                        if ui.selectable_label(i == current, label).clicked() {
                            chosen = Some(i);
                        }
                    }
                    ui.separator();
                    if ui.selectable_label(false, "新しいシーン…").clicked() {
                        chosen = Some(u32::MAX);
                    }
                })
                .response
                .on_hover_text("編集するシーン。他のシーンは「シーン」オブジェクトで Root などに配置できます(出力は常に Root)");
            match chosen {
                Some(u32::MAX) => self.new_scene(),
                Some(i) => self.switch_scene(i),
                None => {}
            }
            if current != 0 && ui.button("⚙").on_hover_text("シーンの設定(名前・大きさ・背景の透過)").clicked() {
                self.dialogs.open_scene(current, &self.project);
            }
            ui.separator();
            if ui.button("⏮").on_hover_text("先頭へ (Home)").clicked() {
                self.seek(0);
            }
            if ui.button("◀").on_hover_text("1 フレーム戻る (←)").clicked() {
                self.seek(self.frame.saturating_sub(1));
            }
            let play = if self.is_playing() { "⏸" } else { "▶" };
            if ui.button(play).on_hover_text("再生 / 停止 (Space)").clicked() {
                self.toggle_play();
            }
            if ui.button("▶|").on_hover_text("1 フレーム進む (→)").clicked() {
                self.seek(self.frame + 1);
            }
            if ui.button("⏭").on_hover_text("末尾へ (End)").clicked() {
                self.seek(self.project.length().saturating_sub(1));
            }
            ui.separator();
            let rate = self.project.settings.rate;
            let len = self.project.length();
            ui.monospace(format!(
                "{} / {}  [{} / {}]",
                rate.timecode(self.frame),
                rate.timecode(len),
                self.frame + 1,
                len
            ));
            ui.separator();
            let s = &self.project.settings;
            let (w, h) = self.project.scene_size();
            ui.label(format!("{w}x{h}  {:.3}fps  {}Hz", rate.fps(), s.audio_rate));
            ui.separator();
            // 表示倍率(Ctrl+ホイールでも変えられる。中ボタンのドラッグでスクロール)
            let zoom_text = self.preview_view.zoom.map_or_else(|| "全体".to_string(), |z| format!("{:.0}%", z * 100.0));
            egui::ComboBox::from_id_salt("preview_zoom").selected_text(zoom_text).width(60.0).show_ui(ui, |ui| {
                if ui.selectable_label(self.preview_view.zoom.is_none(), "全体").clicked() {
                    self.preview_view = preview::PreviewView::default();
                }
                for z in preview::ZOOM_LEVELS {
                    if ui.selectable_label(self.preview_view.zoom == Some(z), format!("{:.0}%", z * 100.0)).clicked() {
                        self.preview_view = preview::PreviewView { zoom: Some(z), pan: Vec2::ZERO };
                    }
                }
            })
            .response
            .on_hover_text("表示倍率(Ctrl+ホイールで拡大縮小、中ボタンのドラッグでスクロール)");
            ui.toggle_value(&mut self.settings.preview_grid, "グリッド").on_hover_text("中心から一定間隔の線(間隔は右の数値)");
            if self.settings.preview_grid {
                ui.add(egui::DragValue::new(&mut self.settings.grid_size).range(4..=2000).suffix("px"));
            }
            ui.toggle_value(&mut self.settings.preview_safe, "セーフ").on_hover_text("アクションセーフ(90%)とタイトルセーフ(80%)の枠");
            ui.separator();
            ui.label("画質");
            let current = self.gpu.as_ref().map_or(1.0, |g| g.current_scale);
            let text = match self.settings.preview_quality {
                crate::settings::PreviewQuality::Auto => format!("自動 ({:.0}%)", current * 100.0),
                q => q.label().to_string(),
            };
            egui::ComboBox::from_id_salt("preview_quality").selected_text(text).show_ui(ui, |ui| {
                for q in crate::settings::PreviewQuality::ALL {
                    ui.selectable_value(&mut self.settings.preview_quality, q, q.label());
                }
            })
            .response
            .on_hover_text("プレビューの合成解像度。自動は表示サイズに合わせ、再生中にコマ落ちするとさらに下げます(出力には影響しません)");
            if self.settings.use_proxy && self.proxies.in_use > 0 {
                ui.label(egui::RichText::new(format!("プロキシ使用中 ({})", self.proxies.in_use)).color(egui::Color32::from_rgb(120, 200, 255)))
                    .on_hover_text("プレビューは縮小した動画で表示しています。書き出しは元の動画から行います");
            }
        });
    }
}

fn pick_media_file(kind: ObjectKind) -> Option<PathBuf> {
    let exts: &[&str] = match kind {
        ObjectKind::Video => &["mp4", "mkv", "mov", "avi", "webm", "m4v", "mpg", "ts", "m2ts", "wmv", "flv"],
        ObjectKind::Image => &["png", "jpg", "jpeg", "bmp", "gif", "webp", "tif", "tiff"],
        ObjectKind::Audio => &["wav", "mp3", "flac", "ogg", "opus", "m4a", "aac"],
        _ => &[],
    };
    rfd::FileDialog::new().add_filter(kind.label(), exts).pick_file()
}

impl eframe::App for UtlApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ウィンドウを閉じる前の未保存確認
        if ctx.input(|i| i.viewport().close_requested()) && self.dirty && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialogs.confirm = Some((Pending::Quit, None));
        }
        if self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        // ファイルのドラッグ&ドロップ
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        let drop_layer = self.timeline.hover_layer;
        for p in dropped {
            self.add_file(&p, drop_layer);
        }
        // ドラッグ中のファイルがウィンドウの上にあれば、受け付けていることを表示する
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_overlay")));
            let rect = ctx.content_rect();
            painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(140));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "ドロップして素材を追加(タイムライン上ならそのレイヤーへ)",
                egui::FontId::proportional(24.0),
                egui::Color32::WHITE,
            );
        }

        // これから開くデコーダに効く(開いているものはそのまま)
        utl_media::set_hw_decode(if self.settings.hw_decode { utl_media::HwDecode::Auto } else { utl_media::HwDecode::Off });
        // キーボード操作モードのキーを先に処理する(矢印キー・Tab などを横取りする)
        self.handle_keyboard_mode(ctx);
        self.handle_shortcuts(ctx);
        self.warm_audio_clips();
        self.tick_playback(ctx);
        self.tick_scrub(ctx);
        self.poll_still(ctx);
        if let Some(m) = self.proxies.tick(ctx, &self.project, &self.media, self.settings.use_proxy, self.settings.proxy_height) {
            self.status = m;
        }

        egui::TopBottomPanel::top("menu").show(ctx, |ui| self.menu_bar(ui));
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| self.toolbar(ui));
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match self.proxies.progress() {
                    Some((text, ratio)) => {
                        if ui.small_button("中止").clicked() {
                            self.proxies.cancel_all();
                        }
                        ui.add(egui::ProgressBar::new(ratio).desired_width(160.0).show_percentage());
                        ui.label(text);
                    }
                    None => {
                        if self.settings.keyboard_mode {
                            ui.label(egui::RichText::new(keyboard::hint(self)).color(egui::Color32::from_rgb(120, 190, 255)));
                        } else {
                            ui.weak("ドラッグ&ドロップで素材追加 / ホイール: 時間方向・Shift+ホイール: レイヤー方向・Ctrl+ホイール: 拡大縮小 / S: 分割 / P: 中間点 / Alt+ドラッグ: スナップ無効 / F2: キーボード操作モード");
                        }
                    }
                });
            });
        });
        egui::TopBottomPanel::bottom("timeline")
            .resizable(true)
            .default_height(280.0)
            .min_height(120.0)
            .show(ctx, |ui| timeline::show(self, ui));
        egui::SidePanel::right("properties")
            .resizable(true)
            .default_width(360.0)
            .min_width(260.0)
            .show(ctx, |ui| properties::show(self, ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(ctx.style().visuals.extreme_bg_color))
            .show(ctx, |ui| preview::show(self, ui));

        dialogs::show(self, ctx);
        keyboard::show(self, ctx);
        export_ui::show(self, ctx);

        // ポインタを離し、テキスト入力も終わったら編集のまとまりを区切る
        if self.in_edit && !ctx.input(|i| i.pointer.any_down()) && !ctx.wants_keyboard_input() {
            self.in_edit = false;
        }
        self.update_title(ctx);

        // 自動保存(未保存の変更があるときだけ)。保存・破棄されたら消す
        if self.dirty {
            match self.autosave.tick(&self.project, self.path.as_deref(), true) {
                Ok(true) => self.status = "自動保存しました".into(),
                Ok(false) => {}
                Err(e) => self.status = format!("自動保存できませんでした: {e}"),
            }
            ctx.request_repaint_after(autosave::INTERVAL);
            // 世代バックアップ
            let s = self.settings.backup;
            if s.enabled {
                match self.backup.tick(&self.project, self.path.as_deref(), &s) {
                    Ok(true) => self.status = "バックアップを残しました".into(),
                    Ok(false) => {}
                    Err(e) => self.status = format!("バックアップを残せませんでした: {e}"),
                }
                ctx.request_repaint_after(s.interval());
            }
        } else {
            self.autosave.clear();
        }
        // 設定が変わったら保存
        if self.settings != self.settings_saved {
            if let Err(e) = self.settings.save() {
                self.status = format!("設定を保存できませんでした: {e}");
            }
            self.settings_saved = self.settings.clone();
        }
    }

    /// 正常終了: 自動保存を消し、設定を保存する
    fn on_exit(&mut self) {
        self.autosave.clear();
        let _ = self.settings.save();
    }
}
