//! コマンドラインからの書き出し(画面を開かない)。
//!
//! `ubuntutl --export <project.utl|objects.exo|project.aup2> <out.mp4> [--crf N] [--preset P] [--encoder x264|auto|vaapi|nvenc] [--bitrate KBPS] [--transparent] [--no-audio] [--range START-END]`
//!   形式は出力先の拡張子で決まる(.mp4 / .mov = ProRes / .webm = VP9 / .png = 連番 PNG)
//! `ubuntutl --still <project.utl|objects.exo|project.aup2> <out.png> [--frame N] [--transparent]`(N は 1 始まり。既定 1)

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use utl_export::{ExportOptions, ExportProgress};
use utl_format::{exo, native, ExoOptions};

const USAGE: &str = "使い方: ubuntutl --export <project.utl|objects.exo|project.aup2> <out.mp4> [--crf N] [--preset P] [--encoder x264|auto|vaapi|nvenc] [--bitrate kbps] [--transparent] [--no-audio] [--range 開始-終了(1 始まり)]\n  出力先の拡張子で形式を選びます: .mp4 / .mov(ProRes)/ .webm(VP9)/ .gif / .png(連番)/ .wav(音声のみ)";

fn load(path: &Path) -> Result<utl_core::Project, String> {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    // 動画の再生位置(.exo・古い .utl はフレーム番号)を秒に直すのに、素材の fps を調べる
    let backend = utl_media::default_backend();
    let video_fps = utl_format::VideoFps(Arc::new(move |p: &str| {
        (!p.is_empty()).then(|| backend.probe(Path::new(p)).ok()).flatten().map(|i| i.fps()).filter(|f| *f > 0.0)
    }));
    let opts = ExoOptions { video_fps: Some(video_fps), ..Default::default() };
    let loaded = match ext.as_deref() {
        Some("exo") => exo::import(path, &opts),
        Some("aup2") => utl_format::aup2::import(path, &opts),
        _ => native::load_with(path, &opts),
    }
    .map_err(|e| format!("{}: {e}", path.display()))?;
    for w in &loaded.warnings {
        eprintln!("警告: {w}");
    }
    Ok(loaded.project)
}

const STILL_USAGE: &str = "使い方: ubuntutl --still <project.utl|objects.exo|project.aup2> <out.png> [--frame N(1 始まり)] [--transparent]";

/// `--export` / `--still` で始まる引数なら書き出しを行い、終了コードを返す。それ以外は None
pub fn run(args: &[String]) -> Option<i32> {
    let result = match args.get(1).map(String::as_str) {
        Some("--export") => export(&args[2..]),
        Some("--still") => still(&args[2..]),
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("エラー: {e}");
            1
        }
    })
}

fn still(args: &[String]) -> Result<(), String> {
    let mut positional = Vec::new();
    let mut frame = 1u64;
    let mut transparent = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--frame" => frame = it.next().and_then(|v| v.parse().ok()).ok_or(STILL_USAGE)?,
            "--transparent" => transparent = true,
            _ => positional.push(PathBuf::from(a)),
        }
    }
    let [input, output] = positional.as_slice() else { return Err(STILL_USAGE.into()) };
    let project = load(input)?;
    let (device, queue) = utl_export::headless_gpu()?;
    let (w, h) = utl_export::export_still(device, queue, &project, frame.max(1) - 1, output, transparent)?;
    eprintln!("{} に {frame} フレーム目を保存しました({w}x{h})", output.display());
    Ok(())
}

fn export(args: &[String]) -> Result<(), String> {
    let mut positional = Vec::new();
    let (mut crf, mut preset, mut audio, mut range) = (20u8, "medium".to_string(), true, None);
    let mut encoder = utl_media::VideoEncoder::X264;
    let mut transparent = false;
    let mut bitrate = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--crf" => crf = it.next().and_then(|v| v.parse().ok()).ok_or(USAGE)?,
            "--preset" => preset = it.next().cloned().ok_or(USAGE)?,
            "--encoder" => encoder = it.next().and_then(|v| utl_media::VideoEncoder::parse(v)).ok_or(USAGE)?,
            "--no-audio" => audio = false,
            "--transparent" => transparent = true,
            "--bitrate" => bitrate = Some(it.next().and_then(|v| v.parse::<u32>().ok()).filter(|b| *b > 0).ok_or(USAGE)?),
            "--range" => {
                let v = it.next().ok_or(USAGE)?;
                let (s, e) = v.split_once('-').ok_or(USAGE)?;
                let (s, e): (u64, u64) = (s.parse().map_err(|_| USAGE)?, e.parse().map_err(|_| USAGE)?);
                range = Some((s.max(1) - 1, e.max(1) - 1));
            }
            _ => positional.push(PathBuf::from(a)),
        }
    }
    let [input, output] = positional.as_slice() else { return Err(USAGE.into()) };

    let project = load(input)?;
    let mut opts = ExportOptions::whole(&project);
    if let Some((s, e)) = range {
        opts.start = s;
        opts.end = e;
    }
    opts.crf = crf;
    opts.preset = preset;
    opts.audio = audio;
    opts.encoder = encoder;
    opts.transparent = transparent;
    opts.bitrate_kbps = bitrate;
    if let Some(f) = utl_media::OutputFormat::from_path(output) {
        opts.format = f;
    } else if !output.extension().is_some_and(|e| ["png", "wav", "gif"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
        return Err(format!("対応していない拡張子です: {}(.mp4 / .mov / .webm / .gif / .png / .wav)", output.display()));
    }

    let (device, queue) = utl_export::headless_gpu()?;
    let progress = Arc::new(ExportProgress::default());
    let p = progress.clone();
    let out = output.clone();
    let worker = std::thread::spawn(move || utl_export::export(device, queue, &project, &out, &opts, &p));
    while !worker.is_finished() {
        std::thread::sleep(Duration::from_millis(500));
        eprint!(
            "\r{} {}/{} ({:.0}%)   ",
            progress.phase(),
            progress.done.load(Ordering::Relaxed),
            progress.total.load(Ordering::Relaxed),
            progress.ratio() * 100.0
        );
    }
    eprintln!();
    let report = worker.join().map_err(|_| "書き出し中に異常終了しました".to_string())??;
    for w in &report.warnings {
        eprintln!("警告: {w}");
    }
    eprintln!(
        "{} に {} フレームを出力しました({:.1} 秒, {})",
        output.display(),
        report.frames,
        report.elapsed.as_secs_f64(),
        report.video_encoder
    );
    Ok(())
}
