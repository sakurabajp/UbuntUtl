//! ミキサー。プロジェクトの音声オブジェクトをステレオに合成する。

use crate::library::{AudioClip, AudioLibrary};
use std::path::Path;
use std::sync::Arc;
use utl_core::object::segment_of;
use utl_core::{registry, Filter, Frame, ObjectKind, Project, TimelineObject, Track, Value};

/// オブジェクトの音声パラメータ(サンプルごとに文字列キーを引かないよう先に取り出す)
struct Voice {
    clip: Arc<AudioClip>,
    /// オブジェクトの開始・終了(秒、終了は含まない)
    start: f64,
    end: f64,
    /// 中間点の区間境界(フレーム)と、オブジェクトの開始フレーム・プロジェクトの fps
    bounds: Vec<Frame>,
    start_frame: Frame,
    fps: f64,
    /// 素材内の開始位置(秒)
    offset: f64,
    speed: f64,
    looped: bool,
    volume: Track,
    pan: Track,
}

fn track(f: Option<&Filter>, key: &str, default: f64) -> Track {
    match f.and_then(|f| f.get(key)) {
        Some(Value::Track(t)) => t.clone(),
        Some(v) => Track::fixed(v.as_f64().unwrap_or(default)),
        None => Track::fixed(default),
    }
}

fn voice(project: &Project, o: &TimelineObject, clip: Arc<AudioClip>) -> Voice {
    let rate = project.settings.rate;
    let src = o.source();
    let out = o.filters.iter().rev().find(|f| f.name == registry::STANDARD_PLAY);
    Voice {
        clip,
        start: rate.frame_to_secs(o.start),
        end: rate.frame_to_secs(o.end + 1),
        bounds: o.boundaries(),
        start_frame: o.start,
        fps: rate.fps(),
        offset: track(src, "再生位置", 0.0).start,
        speed: track(src, "再生速度", 100.0).start / 100.0,
        looped: matches!(src.and_then(|f| f.get("ループ再生")), Some(Value::Bool(true))),
        volume: track(out, "音量", 100.0),
        pan: track(out, "左右", 0.0),
    }
}

/// 線形補間でサンプルを読む(範囲外は無音)
fn sample_at(samples: &[f32], pos: f64) -> (f32, f32) {
    if pos < 0.0 {
        return (0.0, 0.0);
    }
    let i = pos.floor() as usize;
    let frac = (pos - i as f64) as f32;
    let frames = samples.len() / 2;
    if i >= frames {
        return (0.0, 0.0);
    }
    let (l0, r0) = (samples[i * 2], samples[i * 2 + 1]);
    let (l1, r1) = if i + 1 < frames { (samples[i * 2 + 2], samples[i * 2 + 3]) } else { (l0, r0) };
    (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
}

/// `start_secs` から `out.len() / 2` サンプル分を `out_rate` Hz のステレオ(LRLR…)で書き込む。
///
/// `blocking` が false のとき(オーディオコールバック内)はロックを待たず、
/// 取れなかったクリップはそのバッファの間だけ無音にする。
pub fn mix(project: &Project, library: &Arc<AudioLibrary>, start_secs: f64, out_rate: u32, out: &mut [f32], blocking: bool) {
    let mut resolve = |path: &str| {
        if blocking { Some(library.clip(Path::new(path))) } else { library.try_clip(Path::new(path)) }
    };
    mix_with(project, &mut resolve, start_secs, out_rate, out, blocking);
}

/// [`mix`] の本体。クリップの取得方法を差し替えられる(エンジンはコールバック内でキャッシュする)
pub(crate) fn mix_with(
    project: &Project,
    resolve: &mut dyn FnMut(&str) -> Option<Arc<AudioClip>>,
    start_secs: f64,
    out_rate: u32,
    out: &mut [f32],
    blocking: bool,
) {
    out.fill(0.0);
    let frames = out.len() / 2;
    let dt = 1.0 / out_rate as f64;
    let end_secs = start_secs + frames as f64 * dt;

    for o in project.objects() {
        if !o.audio || o.kind() != ObjectKind::Audio || project.is_hidden(o.layer) {
            continue;
        }
        let rate = project.settings.rate;
        if rate.frame_to_secs(o.end + 1) <= start_secs || rate.frame_to_secs(o.start) >= end_secs {
            continue;
        }
        let Some(path) = o.source().and_then(|f| f.get("file")).and_then(Value::as_str).filter(|p| !p.is_empty()) else {
            continue;
        };
        let Some(clip) = resolve(path) else { continue };
        let v = voice(project, o, clip);

        v.clip.read(blocking, |samples| {
            let clip_frames = samples.len() / 2;
            let clip_dur = clip_frames as f64 / v.clip.rate as f64;
            for i in 0..frames {
                let t = start_secs + i as f64 * dt;
                if t < v.start || t >= v.end {
                    continue;
                }
                let local = t - v.start;
                let (seg, u) = segment_of(&v.bounds, v.start_frame as f64 + local * v.fps);
                let mut src_t = v.offset + local * v.speed;
                if v.looped && v.clip.is_complete() && clip_dur > 0.0 {
                    src_t = src_t.rem_euclid(clip_dur);
                }
                let (l, r) = sample_at(samples, src_t * v.clip.rate as f64);
                let gain = (v.volume.value_in_segment(seg, u) / 100.0) as f32;
                // 左右: -100(左のみ)〜 0 〜 100(右のみ)
                let pan = (v.pan.value_in_segment(seg, u) / 100.0).clamp(-1.0, 1.0) as f32;
                let (gl, gr) = ((1.0 - pan).min(1.0), (1.0 + pan).min(1.0));
                out[i * 2] += l * gain * gl;
                out[i * 2 + 1] += r * gain * gr;
            }
        });
    }
    for s in out.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{Motion, ProjectSettings};

    const RATE: u32 = 1000;

    /// 値 = サンプル番号 / 1000 の右肩上がりのクリップ(左右同じ)
    fn setup(configure: impl FnOnce(&mut TimelineObject)) -> (Project, Arc<AudioLibrary>) {
        let lib = Arc::new(AudioLibrary::new(Arc::new(utl_media::NullBackend), RATE));
        let samples: Vec<f32> = (0..RATE * 2).flat_map(|i| [i as f32 / 2000.0; 2]).collect();
        lib.insert(Path::new("ramp.wav"), AudioClip::from_samples(RATE, samples));
        let mut p = Project::new(ProjectSettings { rate: utl_core::FrameRate::new(10, 1), ..Default::default() });
        // 1 秒目から 2 秒間
        let mut o = TimelineObject::new(ObjectKind::Audio, 0, 10, 29);
        o.source_mut().unwrap().set("file", Value::Path("ramp.wav".into()));
        configure(&mut o);
        p.add(o);
        (p, lib)
    }

    fn at(p: &Project, lib: &Arc<AudioLibrary>, secs: f64) -> (f32, f32) {
        let mut out = [0.0f32; 2];
        mix(p, lib, secs, RATE, &mut out, true);
        (out[0], out[1])
    }

    #[test]
    fn placement_and_offset() {
        let (p, lib) = setup(|_| {});
        assert_eq!(at(&p, &lib, 0.5), (0.0, 0.0)); // 開始前
        assert!((at(&p, &lib, 1.5).0 - 0.25).abs() < 1e-3); // 素材の 0.5 秒目
        assert_eq!(at(&p, &lib, 3.5), (0.0, 0.0)); // 終了後

        let (p, lib) = setup(|o| o.source_mut().unwrap().set("再生位置", Value::Track(Track::fixed(0.5))));
        assert!((at(&p, &lib, 1.0).0 - 0.25).abs() < 1e-3);
    }

    #[test]
    fn volume_pan_speed_loop() {
        let (p, lib) = setup(|o| {
            let out = o.filters.last_mut().unwrap();
            out.set("音量", Value::Track(Track::fixed(50.0)));
            out.set("左右", Value::Track(Track::fixed(100.0)));
        });
        let (l, r) = at(&p, &lib, 1.5);
        assert!(l.abs() < 1e-6 && (r - 0.125).abs() < 1e-3, "{l} {r}");

        // 倍速: 0.5 秒経過時点で素材の 1.0 秒目
        let (p, lib) = setup(|o| o.source_mut().unwrap().set("再生速度", Value::Track(Track::fixed(200.0))));
        assert!((at(&p, &lib, 1.5).0 - 0.5).abs() < 1e-3);

        // ループ: 素材は 2 秒。3 倍速で 1 秒経過 → 3 秒目 → ループして 1 秒目
        let (p, lib) = setup(|o| {
            let src = o.source_mut().unwrap();
            src.set("再生速度", Value::Track(Track::fixed(300.0)));
            src.set("ループ再生", Value::Bool(true));
        });
        assert!((at(&p, &lib, 2.0).0 - 0.5).abs() < 1e-3);
    }

    #[test]
    fn volume_fade() {
        let (p, lib) = setup(|o| {
            o.filters.last_mut().unwrap().set("音量", Value::Track(Track::new(0.0, 100.0, Motion::Linear)));
        });
        // 開始時は無音。2.85 秒: 素材 1.85 秒目の値 0.925 × 音量 (1.85 / 1.9)
        assert!(at(&p, &lib, 1.0).0.abs() < 1e-3);
        let near_end = at(&p, &lib, 2.85).0;
        let expect = 0.925 * (1.85 / 1.9);
        assert!((near_end - expect).abs() < 1e-3, "{near_end} vs {expect}");
    }
}
