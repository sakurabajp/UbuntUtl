//! プロジェクトを動画ファイルに書き出す。
//!
//! 1 フレームごとに GPU で合成 → CPU に読み戻し → H.264 でエンコード。音声はミキサーで生成して AAC に。
//! プレビューと違い、動画素材は「正確なフレームがデコードされるまで待って」から合成する。
//! 書き出し中のファイルは一時ファイルに書き、完了したら置き換える(中断・失敗時は削除)。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use utl_audio::AudioLibrary;
use utl_core::{Frame, Project, Value};
use utl_media::{EncodeSettings, FrameServer, Mp4Writer, OutputFormat, VideoEncoder};
use utl_render::{wgpu, Compositor};

/// 1 フレームの素材デコードを待つ上限
const FRAME_WAIT_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct ExportOptions {
    /// 書き出す範囲(両端を含む)
    pub start: Frame,
    pub end: Frame,
    /// x264 の CRF(小さいほど高画質)
    pub crf: u8,
    pub preset: String,
    pub audio: bool,
    /// 映像エンコーダ(MP4 のみ。ハードウェアが使えなければ x264 に戻る)
    pub encoder: VideoEncoder,
    /// 動画の形式(出力先の拡張子が .png なら、この指定に関係なく連番 PNG)
    pub format: OutputFormat,
    /// 背景を透過する(MOV・WebM・連番 PNG のみ)
    pub transparent: bool,
}

impl ExportOptions {
    /// プロジェクト全体(出力するのは Root なので Root の長さ)
    pub fn whole(project: &Project) -> Self {
        Self {
            start: 0,
            end: project.view(0).map_or(0, |v| v.length()).saturating_sub(1),
            crf: 20,
            preset: "medium".into(),
            audio: true,
            encoder: VideoEncoder::X264,
            format: OutputFormat::Mp4,
            transparent: false,
        }
    }
}

/// 進捗(別スレッドから読む)と中断要求
#[derive(Default)]
pub struct ExportProgress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub phase: Mutex<String>,
}

impl ExportProgress {
    fn set_phase(&self, s: &str) {
        *self.phase.lock().unwrap() = s.to_string();
    }

    pub fn phase(&self) -> String {
        self.phase.lock().unwrap().clone()
    }

    /// 0.0〜1.0
    pub fn ratio(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed).max(1);
        self.done.load(Ordering::Relaxed) as f32 / total as f32
    }
}

#[derive(Debug)]
pub struct ExportReport {
    pub frames: u64,
    pub video_encoder: String,
    pub elapsed: Duration,
    pub warnings: Vec<String>,
}

/// 画面を持たない GPU デバイスを作る(コマンドラインからの書き出し用)
pub fn headless_gpu() -> Result<(wgpu::Device, wgpu::Queue), String> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .map_err(|e| format!("GPU アダプタが見つかりません: {e}"))?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).map_err(|e| format!("GPU デバイスを作れません: {e}"))
}

/// 書き出し中の一時ファイル(拡張子は mp4 のままにして形式を判定させる)
fn temp_path(path: &Path, format: OutputFormat) -> PathBuf {
    let stem = path.file_stem().map_or_else(|| "export".into(), |s| s.to_string_lossy().into_owned());
    path.with_file_name(format!(".{stem}.part.{}", format.extension()))
}

/// 出力先が連番 PNG か(拡張子 .png)
fn is_png(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

/// 連番 PNG の各ファイル名: `名前_00001.png`(番号はプロジェクトの 1 始まりのフレーム番号)
pub fn png_sequence_path(path: &Path, frame: Frame) -> PathBuf {
    let stem = path.file_stem().map_or_else(|| "frame".into(), |s| s.to_string_lossy().into_owned());
    path.with_file_name(format!("{stem}_{:05}.png", frame + 1))
}

fn write_png(path: &Path, (w, h): (u32, u32), rgba: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())
}

/// 書き出し先(動画ファイル / 連番 PNG)
enum Sink {
    Video(Box<Mp4Writer>),
    Png { path: PathBuf, written: Vec<PathBuf> },
}

fn audio_paths(project: &Project) -> Vec<PathBuf> {
    // シーン(音声)から鳴らす分も含め、全シーンの音声ファイル
    let mut v: Vec<PathBuf> = project
        .views()
        .flat_map(|v| v.objects.iter())
        .filter(|o| o.audio)
        .filter_map(|o| match o.source().and_then(|f| f.get("file")) {
            Some(Value::Path(p)) if !p.is_empty() => Some(PathBuf::from(p)),
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

pub fn export(
    device: wgpu::Device,
    queue: wgpu::Queue,
    project: &Project,
    path: &Path,
    opts: &ExportOptions,
    progress: &ExportProgress,
) -> Result<ExportReport, String> {
    let started = Instant::now();
    // 出力するのは常に Root(編集中のシーンではなく)
    let root = project.with_scene(0);
    let project = &root;
    if project.objects().is_empty() {
        return Err("オブジェクトがありません".into());
    }
    if opts.end < opts.start {
        return Err("書き出す範囲が不正です".into());
    }
    if is_png(path) {
        // 連番 PNG は直接書き、失敗・中断したら書いた分を消す
        let mut sink = Sink::Png { path: path.to_path_buf(), written: Vec::new() };
        let result = run(device, queue, project, &mut sink, opts, progress);
        if result.is_err()
            && let Sink::Png { written, .. } = &sink
        {
            for f in written {
                let _ = std::fs::remove_file(f);
            }
        }
        let (frames, _, warnings) = result?;
        return Ok(ExportReport { frames, video_encoder: "png".into(), elapsed: started.elapsed(), warnings });
    }
    let tmp = temp_path(path, opts.format);
    let result = (|| {
        let s = &project.settings;
        let settings = EncodeSettings {
            width: s.width,
            height: s.height,
            rate: s.rate,
            audio_rate: if opts.audio { s.audio_rate } else { 0 },
            crf: opts.crf,
            preset: opts.preset.clone(),
            encoder: opts.encoder,
            format: opts.format,
            transparent: opts.transparent,
            ..Default::default()
        };
        let writer = Mp4Writer::create(&tmp, &settings).map_err(|e| e.to_string())?;
        run(device, queue, project, &mut Sink::Video(Box::new(writer)), opts, progress)
    })();
    match result {
        Ok((frames, video_encoder, warnings)) => {
            std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(ExportReport { frames, video_encoder, elapsed: started.elapsed(), warnings })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn run(
    device: wgpu::Device,
    queue: wgpu::Queue,
    project: &Project,
    sink: &mut Sink,
    opts: &ExportOptions,
    progress: &ExportProgress,
) -> Result<(u64, String, Vec<String>), String> {
    let s = &project.settings;
    let rate = s.rate;
    let total = opts.end - opts.start + 1;
    progress.total.store(total, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    let cancelled = || progress.cancel.load(Ordering::Relaxed);
    let mut warnings = Vec::new();

    let backend = utl_media::default_backend();
    let media = FrameServer::new(backend.clone());

    // 音声は先に全てデコードしておく(書き出し中に無音区間ができないように)
    let png = matches!(sink, Sink::Png { .. });
    let audio_rate = if opts.audio && !png { s.audio_rate } else { 0 };
    let library = Arc::new(AudioLibrary::new(backend, s.audio_rate.max(8000)));
    if audio_rate > 0 {
        progress.set_phase("音声を読み込み中");
        let clips: Vec<_> = audio_paths(project).into_iter().map(|p| (library.clip(&p), p)).collect();
        for (clip, p) in &clips {
            while !clip.is_complete() {
                if cancelled() {
                    return Err("中断しました".into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if let Some(e) = clip.error() {
                warnings.push(format!("{}: {e}", p.display()));
            }
        }
    }

    let encoder_name = match &*sink {
        Sink::Video(w) => {
            if let Some(note) = w.fallback_note() {
                warnings.push(note.to_string());
            }
            w.video_encoder_name().to_string()
        }
        Sink::Png { .. } => "png".into(),
    };

    let mut comp = Compositor::new(device, queue);
    // 透過付きの出力: MOV・WebM・連番 PNG のみ
    comp.transparent_output = opts.transparent && (png || opts.format.supports_alpha());
    if opts.transparent && !comp.transparent_output {
        warnings.push("MP4 は透過に対応していないため、黒い背景で書き出しました".into());
    }
    // 動画素材は、エンコードしている間に先のフレームをデコードさせておく
    comp.prefetch_frames = 30;
    let mut audio_buf = Vec::new();
    let audio_t0 = rate.frame_to_secs(opts.start);

    progress.set_phase("書き出し中");
    for (i, frame) in (opts.start..=opts.end).enumerate() {
        if cancelled() {
            return Err("中断しました".into());
        }
        // 素材のデコードが揃うまで合成し直す
        let wait_start = Instant::now();
        loop {
            let report = comp.render(project, frame, &media);
            for e in report.errors {
                if !warnings.contains(&e) {
                    warnings.push(e);
                }
            }
            if !report.waiting && media.is_idle() {
                break;
            }
            if wait_start.elapsed() > FRAME_WAIT_LIMIT {
                warnings.push(format!("フレーム {} の素材のデコードが間に合わなかったため、直前のフレームで代用しました", frame + 1));
                break;
            }
            if cancelled() {
                return Err("中断しました".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        match sink {
            Sink::Video(w) => w.write_video(&comp.read_output()).map_err(|e| e.to_string())?,
            Sink::Png { path, written } => {
                let file = png_sequence_path(path, frame);
                write_png(&file, comp.size(), &comp.read_output())?;
                written.push(file);
            }
        }

        // このフレームに対応する音声(サンプル位置は累積で丸めてずれを溜めない)
        if audio_rate > 0 {
            let s0 = (rate.frame_to_secs(i as u64) * audio_rate as f64).round() as u64;
            let s1 = (rate.frame_to_secs(i as u64 + 1) * audio_rate as f64).round() as u64;
            audio_buf.resize(((s1 - s0) * 2) as usize, 0.0);
            utl_audio::mix(project, &library, audio_t0 + s0 as f64 / audio_rate as f64, audio_rate, &mut audio_buf, true);
            if let Sink::Video(w) = sink {
                w.write_audio(&audio_buf).map_err(|e| e.to_string())?;
            }
        }
        progress.done.store(i as u64 + 1, Ordering::Relaxed);
    }

    progress.set_phase("仕上げ中");
    if let Sink::Video(w) = std::mem::replace(sink, Sink::Png { path: PathBuf::new(), written: Vec::new() }) {
        w.finish().map_err(|e| e.to_string())?;
    }
    Ok((total, encoder_name, warnings))
}

/// 編集中のシーンの `frame` を合成して PNG(RGBA・sRGB)で保存する(プレビューと同じ絵)。
/// 動画素材は正確なフレームを待ってから合成する
pub fn export_still(device: wgpu::Device, queue: wgpu::Queue, project: &Project, frame: Frame, path: &Path) -> Result<(u32, u32), String> {
    let root = project;
    let media = FrameServer::new(utl_media::default_backend());
    let mut comp = Compositor::new(device, queue);
    let started = Instant::now();
    loop {
        let report = comp.render(root, frame, &media);
        if !report.waiting && media.is_idle() {
            if let Some(e) = report.errors.first() {
                return Err(e.clone());
            }
            break;
        }
        if started.elapsed() > FRAME_WAIT_LIMIT {
            return Err("素材のデコードが間に合いませんでした".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let size = comp.size();
    write_png(path, size, &comp.read_output())?;
    Ok(size)
}
