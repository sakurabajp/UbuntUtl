//! 動画ファイル出力のダイアログと、バックグラウンドの書き出しジョブ。

use crate::app::UtlApp;
use eframe::egui::{self, DragValue};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use utl_export::{ExportOptions, ExportProgress, ExportReport};
use utl_media::{OutputFormat, VideoEncoder};

const PRESETS: [&str; 9] = ["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"];

/// 出力設定ダイアログの入力内容(1 始まりの表示用フレーム)
pub struct ExportForm {
    whole: bool,
    start: u64,
    end: u64,
    crf: u8,
    /// ビットレート(kbps)。None なら CRF
    bitrate: Option<u32>,
    preset: String,
    audio: bool,
    encoder: VideoEncoder,
    /// 動画の形式。None なら連番 PNG
    format: ExportKind,
    transparent: bool,
}

impl Default for ExportForm {
    fn default() -> Self {
        Self {
            whole: true,
            start: 1,
            end: 1,
            crf: 20,
            bitrate: None,
            preset: "medium".into(),
            audio: true,
            encoder: VideoEncoder::X264,
            format: ExportKind::Video(OutputFormat::Mp4),
            transparent: false,
        }
    }
}

/// 出力の種類(動画・連番 PNG・音声のみ)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Video(OutputFormat),
    Png,
    Gif,
    Wav,
}

impl ExportKind {
    pub const ALL: [ExportKind; 6] = [
        ExportKind::Video(OutputFormat::Mp4),
        ExportKind::Video(OutputFormat::MovProRes),
        ExportKind::Video(OutputFormat::WebmVp9),
        ExportKind::Gif,
        ExportKind::Png,
        ExportKind::Wav,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ExportKind::Video(f) => f.label(),
            ExportKind::Png => "連番 PNG(透過可・音声なし)",
            ExportKind::Gif => "アニメーション GIF(透過可・音声なし)",
            ExportKind::Wav => "音声のみ(WAV)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ExportKind::Video(f) => f.extension(),
            ExportKind::Png => "png",
            ExportKind::Gif => "gif",
            ExportKind::Wav => "wav",
        }
    }

    pub fn key(self) -> &'static str {
        self.extension()
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == s.trim())
    }

    pub fn supports_alpha(self) -> bool {
        match self {
            ExportKind::Video(f) => f.supports_alpha(),
            ExportKind::Png | ExportKind::Gif => true,
            ExportKind::Wav => false,
        }
    }

    pub fn has_video(self) -> bool {
        self != ExportKind::Wav
    }

    /// 画質(CRF / ビットレート)の指定が効くか
    pub fn uses_quality(self) -> bool {
        matches!(self, ExportKind::Video(f) if f.uses_crf())
    }
}

fn format_label(f: ExportKind) -> &'static str {
    f.label()
}

pub struct ExportJob {
    progress: Arc<ExportProgress>,
    handle: Option<JoinHandle<Result<ExportReport, String>>>,
    path: PathBuf,
    started: Instant,
}

#[derive(Default)]
pub struct ExportState {
    /// 設定ダイアログを開いているか
    pub open: bool,
    form: ExportForm,
    form_loaded: bool,
    job: Option<ExportJob>,
}

impl ExportState {
    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}", s / 60, s % 60)
}

pub fn show(app: &mut UtlApp, ctx: &egui::Context) {
    settings_window(app, ctx);
    progress_window(app, ctx);
}

fn settings_window(app: &mut UtlApp, ctx: &egui::Context) {
    if !app.export.open {
        return;
    }
    // 開いたときは保存されている出力設定から始める
    if !app.export.form_loaded {
        let f = &mut app.export.form;
        f.crf = app.settings.export_crf;
        f.bitrate = app.settings.export_use_bitrate.then_some(app.settings.export_bitrate);
        f.preset = app.settings.export_preset.clone();
        f.audio = app.settings.export_audio;
        f.encoder = app.settings.export_encoder;
        f.format = app.settings.export_format;
        f.transparent = app.settings.export_transparent;
        app.export.form_loaded = true;
    }
    // 出力するのは常に Root
    let len = app.project.view(0).map_or(0, |v| v.length());
    let rate = app.project.settings.rate;
    let mut open = true;
    let mut start = false;
    let form = &mut app.export.form;
    egui::Window::new("動画ファイルを出力").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
        let s = &app.project.settings;
        ui.label(format!("Root  {}x{}  {:.3}fps", s.width, s.height, rate.fps()));
        ui.add_space(6.0);
        egui::Grid::new("export_form").num_columns(2).show(ui, |ui| {
            ui.label("形式");
            egui::ComboBox::from_id_salt("format").selected_text(format_label(form.format)).show_ui(ui, |ui| {
                for f in ExportKind::ALL {
                    ui.selectable_value(&mut form.format, f, format_label(f));
                }
            });
            ui.end_row();
            let alpha_ok = form.format.supports_alpha();
            ui.label("背景");
            ui.add_enabled(alpha_ok, egui::Checkbox::new(&mut form.transparent, "透過する(アルファチャンネル付き)"))
                .on_disabled_hover_text("MP4 は透過に対応していません(MOV・WebM・連番 PNG を選んでください)");
            ui.end_row();
            ui.label("範囲");
            ui.horizontal(|ui| {
                ui.radio_value(&mut form.whole, true, "全体");
                ui.radio_value(&mut form.whole, false, "指定");
            });
            ui.end_row();
            if !form.whole {
                ui.label("");
                ui.horizontal(|ui| {
                    ui.add(DragValue::new(&mut form.start).range(1..=len.max(1)));
                    ui.label("〜");
                    let lo = form.start;
                    ui.add(DragValue::new(&mut form.end).range(lo..=len.max(1)));
                    ui.label("フレーム");
                });
                ui.end_row();
            }
            ui.label("画質");
            ui.add_enabled_ui(form.format.uses_quality(), |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let mut by_rate = form.bitrate.is_some();
                        ui.radio_value(&mut by_rate, false, "品質で指定(CRF)");
                        ui.radio_value(&mut by_rate, true, "ビットレートで指定");
                        if by_rate != form.bitrate.is_some() {
                            form.bitrate = by_rate.then_some(app.settings.export_bitrate.max(100));
                        }
                    });
                    match &mut form.bitrate {
                        None => {
                            ui.horizontal(|ui| {
                                ui.add(egui::Slider::new(&mut form.crf, 0..=40));
                                ui.weak("小さいほど高画質・大きなファイル(18〜23 が目安)");
                            });
                        }
                        Some(b) => {
                            ui.horizontal(|ui| {
                                ui.add(DragValue::new(b).range(100..=200_000).suffix(" kbps"));
                                ui.weak("目安: 1080p で 8000〜12000、720p で 4000〜6000");
                            });
                        }
                    }
                });
            });
            ui.end_row();
            ui.label("速度");
            egui::ComboBox::from_id_salt("preset").selected_text(form.preset.as_str()).show_ui(ui, |ui| {
                for p in PRESETS {
                    ui.selectable_value(&mut form.preset, p.to_string(), p);
                }
            });
            ui.end_row();
            ui.label("エンコーダ");
            ui.add_enabled_ui(form.format == ExportKind::Video(OutputFormat::Mp4), |ui| egui::ComboBox::from_id_salt("encoder").selected_text(form.encoder.label()).show_ui(ui, |ui| {
                for e in VideoEncoder::ALL {
                    ui.selectable_value(&mut form.encoder, e, e.label());
                }
            })
            .response
            .on_hover_text("ハードウェアエンコーダは速い代わりに、同じ画質設定でもファイルが大きくなりがちです。使えない環境では x264 で書き出します(MP4 のみ)"));
            ui.end_row();
            ui.label("音声");
            ui.add_enabled(form.format.has_video(), egui::Checkbox::new(&mut form.audio, "含める"));
            ui.end_row();
        });
        ui.add_space(6.0);
        if !s.width.is_multiple_of(2) || !s.height.is_multiple_of(2) {
            ui.colored_label(egui::Color32::LIGHT_RED, "画像サイズは縦横とも偶数にしてください(プロジェクト設定で変更)");
        } else if len == 0 {
            ui.colored_label(egui::Color32::LIGHT_RED, "オブジェクトがありません");
        } else if ui.button("出力先を選んで開始…").clicked() {
            start = true;
        }
    });
    app.export.open = open && !start;
    if start {
        start_job(app);
    }
}

fn start_job(app: &mut UtlApp) {
    let Some((device, queue)) = app.gpu.as_ref().map(|g| g.device_queue()) else {
        app.dialogs.show_message("出力できません", vec!["GPU を初期化できていません".into()]);
        return;
    };
    let stem = app
        .path
        .as_ref()
        .and_then(|p| p.file_stem())
        .map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned());
    let ext = app.export.form.format.extension();
    let filter = format_label(app.export.form.format);
    let Some(mut path) = rfd::FileDialog::new().add_filter(filter, &[ext]).set_file_name(format!("{stem}.{ext}")).save_file() else {
        return;
    };
    // 形式と拡張子をそろえる(連番 PNG は「名前_00001.png」…と書き出す)
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        path.set_extension(ext);
    }
    let f = &app.export.form;
    let mut opts = ExportOptions::whole(&app.project);
    if !f.whole {
        opts.start = f.start.saturating_sub(1);
        opts.end = f.end.saturating_sub(1).max(opts.start);
    }
    opts.crf = f.crf;
    opts.bitrate_kbps = f.bitrate.filter(|_| f.format.uses_quality());
    app.settings.export_use_bitrate = f.bitrate.is_some();
    if let Some(b) = f.bitrate {
        app.settings.export_bitrate = b;
    }
    opts.preset = f.preset.clone();
    opts.audio = f.audio;
    opts.encoder = f.encoder;
    opts.format = match f.format {
        ExportKind::Video(v) => v,
        _ => OutputFormat::Mp4,
    };
    opts.transparent = f.transparent && f.format.supports_alpha();
    app.settings.export_encoder = f.encoder;
    app.settings.export_format = f.format;
    app.settings.export_transparent = f.transparent;
    app.settings.export_crf = f.crf;
    app.settings.export_preset = f.preset.clone();
    app.settings.export_audio = f.audio;

    let progress = Arc::new(ExportProgress::default());
    let project = app.project.clone();
    let (p, out) = (progress.clone(), path.clone());
    let handle = std::thread::Builder::new()
        .name("utl-export".into())
        .spawn(move || utl_export::export(device, queue, &project, &out, &opts, &p))
        .ok();
    app.export.job = Some(ExportJob { progress, handle, path, started: Instant::now() });
    app.status = "動画を出力しています…".into();
}

fn progress_window(app: &mut UtlApp, ctx: &egui::Context) {
    let Some(job) = app.export.job.as_mut() else { return };
    // 終わっていれば結果を表示
    if job.handle.as_ref().is_none_or(|h| h.is_finished()) {
        let result = job.handle.take().map_or_else(|| Err("書き出しスレッドを起動できませんでした".into()), |h| h.join().unwrap_or_else(|_| Err("書き出し中に異常終了しました".into())));
        let path = job.path.clone();
        app.export.job = None;
        match result {
            Ok(r) => {
                let mut lines = vec![
                    format!("{}", path.display()),
                    format!("{} フレーム / 所要時間 {} / エンコーダ {}", r.frames, fmt_duration(r.elapsed), r.video_encoder),
                ];
                lines.extend(r.warnings.into_iter().map(|w| format!("警告: {w}")));
                app.status = format!("出力しました: {}", path.display());
                app.dialogs.show_message("動画ファイルを出力しました", lines);
            }
            Err(e) => {
                app.status = format!("出力できませんでした: {e}");
                app.dialogs.show_message("動画ファイルを出力できませんでした", vec![e]);
            }
        }
        return;
    }

    let p = &job.progress;
    let (done, total) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
    let elapsed = job.started.elapsed();
    egui::Window::new("出力中").collapsible(false).resizable(false).show(ctx, |ui| {
        ui.label(job.path.display().to_string());
        ui.label(p.phase());
        ui.add(egui::ProgressBar::new(p.ratio()).show_percentage().desired_width(360.0));
        let eta = if done > 0 && total > done {
            let per = elapsed.as_secs_f64() / done as f64;
            format!(" / 残り約 {}", fmt_duration(Duration::from_secs_f64(per * (total - done) as f64)))
        } else {
            String::new()
        };
        ui.label(format!("{done} / {total} フレーム  経過 {}{eta}", fmt_duration(elapsed)));
        if ui.button("中断").clicked() {
            p.cancel.store(true, Ordering::Relaxed);
        }
    });
    ctx.request_repaint_after(Duration::from_millis(100));
}
