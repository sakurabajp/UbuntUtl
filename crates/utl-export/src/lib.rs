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
use utl_media::{EncodeSettings, FrameServer, Mp4Writer, VideoEncoder};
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
    /// 映像エンコーダ(ハードウェアが使えなければ x264 に戻る)
    pub encoder: VideoEncoder,
}

impl ExportOptions {
    /// プロジェクト全体
    pub fn whole(project: &Project) -> Self {
        Self { start: 0, end: project.length().saturating_sub(1), crf: 20, preset: "medium".into(), audio: true, encoder: VideoEncoder::X264 }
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
fn temp_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().map_or_else(|| "export".into(), |s| s.to_string_lossy().into_owned());
    path.with_file_name(format!(".{stem}.part.mp4"))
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
    let tmp = temp_path(path);
    let result = run(device, queue, project, &tmp, opts, progress);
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
    path: &Path,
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
    let audio_rate = if opts.audio { s.audio_rate } else { 0 };
    let library = Arc::new(AudioLibrary::new(backend, s.audio_rate.max(8000)));
    if opts.audio {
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

    let settings = EncodeSettings {
        width: s.width,
        height: s.height,
        rate,
        audio_rate,
        crf: opts.crf,
        preset: opts.preset.clone(),
        encoder: opts.encoder,
        ..Default::default()
    };
    let mut writer = Mp4Writer::create(path, &settings).map_err(|e| e.to_string())?;
    let encoder_name = writer.video_encoder_name().to_string();
    if let Some(note) = writer.fallback_note() {
        warnings.push(note.to_string());
    }

    let mut comp = Compositor::new(device, queue);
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
        writer.write_video(&comp.read_output()).map_err(|e| e.to_string())?;

        // このフレームに対応する音声(サンプル位置は累積で丸めてずれを溜めない)
        if audio_rate > 0 {
            let s0 = (rate.frame_to_secs(i as u64) * audio_rate as f64).round() as u64;
            let s1 = (rate.frame_to_secs(i as u64 + 1) * audio_rate as f64).round() as u64;
            audio_buf.resize(((s1 - s0) * 2) as usize, 0.0);
            utl_audio::mix(project, &library, audio_t0 + s0 as f64 / audio_rate as f64, audio_rate, &mut audio_buf, true);
            writer.write_audio(&audio_buf).map_err(|e| e.to_string())?;
        }
        progress.done.store(i as u64 + 1, Ordering::Relaxed);
    }

    progress.set_phase("仕上げ中");
    writer.finish().map_err(|e| e.to_string())?;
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
    let (w, h) = comp.size();
    let rgba = comp.read_output();
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgba).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok((w, h))
}
