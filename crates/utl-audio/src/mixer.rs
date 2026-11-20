//! ミキサー。プロジェクトの音声オブジェクトをステレオに合成する。

use crate::library::{AudioClip, AudioLibrary};
use std::path::Path;
use std::sync::Arc;
use utl_core::object::segment_of;
use utl_core::{registry, Filter, Frame, ObjectKind, Project, SceneView, TimelineObject, Track, Value};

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

/// 音声のフィルタ効果(値は各トラックの開始値を使う)
#[derive(Default)]
struct AudioFx {
    /// 音量フェード (イン, アウト)(秒)
    fades: Vec<(f64, f64)>,
    /// 音声ディレイ (遅延(秒), 強さ)
    delays: Vec<(f64, f32)>,
}

impl AudioFx {
    fn of(o: &TimelineObject) -> Self {
        let mut fx = AudioFx::default();
        for f in &o.filters {
            match f.name.as_str() {
                "音量フェード" => fx.fades.push((track(Some(f), "イン", 0.5).start.max(0.0), track(Some(f), "アウト", 0.5).start.max(0.0))),
                "音声ディレイ" => {
                    let delay = track(Some(f), "遅延時間", 300.0).start.max(0.0) / 1000.0;
                    let gain = (track(Some(f), "強さ", 50.0).start.clamp(0.0, 100.0) / 100.0) as f32;
                    if delay > 0.0 && gain > 0.0 {
                        fx.delays.push((delay, gain));
                    }
                }
                _ => {}
            }
        }
        fx
    }

    /// 先頭から `local` 秒、長さ `dur` 秒のときのフェードの倍率
    fn fade(&self, local: f64, dur: f64) -> f32 {
        let mut k = 1.0;
        for &(fin, fout) in &self.fades {
            if fin > 0.0 {
                k *= (local / fin).min(1.0);
            }
            if fout > 0.0 {
                k *= ((dur - local) / fout).clamp(0.0, 1.0);
            }
        }
        k as f32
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
    let scene = project.current_view();
    mix_scene(project, &scene, resolve, start_secs, out_rate, out, blocking, &mut vec![scene.index], None);
    for s in out.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
}

/// 音量・左右の係数(中間点の区間を考慮)。`local` はオブジェクト先頭からの秒数
fn gains(volume: &Track, pan: &Track, bounds: &[Frame], start_frame: Frame, fps: f64, local: f64) -> (f32, f32) {
    let (seg, u) = segment_of(bounds, start_frame as f64 + local * fps);
    let gain = (volume.value_in_segment(seg, u) / 100.0) as f32;
    // 左右: -100(左のみ)〜 0 〜 100(右のみ)
    let pan = (pan.value_in_segment(seg, u) / 100.0).clamp(-1.0, 1.0) as f32;
    (gain * (1.0 - pan).min(1.0), gain * (1.0 + pan).min(1.0))
}

/// シーンの入れ子の深さの上限
const MAX_NEST: usize = 8;

/// シーン `scene` の音声を `out` に加える(`out` は消さない)
#[allow(clippy::too_many_arguments)]
fn mix_scene(
    project: &Project,
    scene: &SceneView,
    resolve: &mut dyn FnMut(&str) -> Option<Arc<AudioClip>>,
    start_secs: f64,
    out_rate: u32,
    out: &mut [f32],
    blocking: bool,
    stack: &mut Vec<u32>,
    layer_limit: Option<u32>,
) {
    let frames = out.len() / 2;
    let dt = 1.0 / out_rate as f64;
    let end_secs = start_secs + frames as f64 * dt;
    let rate = project.settings.rate;

    // 音声のフィルタオブジェクトは「それより上のレイヤーの音」にかかるので、レイヤー順に混ぜる
    let mut objects: Vec<&TimelineObject> = scene.objects.iter().filter(|o| layer_limit.is_none_or(|l| o.layer < l)).collect();
    objects.sort_by_key(|o| o.layer);
    for o in objects {
        if !o.audio || scene.is_hidden(o.layer) {
            continue;
        }
        if rate.frame_to_secs(o.end + 1) <= start_secs || rate.frame_to_secs(o.start) >= end_secs {
            continue;
        }
        match o.kind() {
            ObjectKind::Audio => {
                let Some(path) = o.source().and_then(|f| f.get("file")).and_then(Value::as_str).filter(|p| !p.is_empty()) else {
                    continue;
                };
                let Some(clip) = resolve(path) else { continue };
                let v = voice(project, o, clip);
                let fx = AudioFx::of(o);
                v.clip.read(blocking, |samples| {
                    let clip_frames = samples.len() / 2;
                    let clip_dur = clip_frames as f64 / v.clip.rate as f64;
                    for i in 0..frames {
                        let t = start_secs + i as f64 * dt;
                        if t < v.start || t >= v.end {
                            continue;
                        }
                        let local = t - v.start;
                        let mut src_t = v.offset + local * v.speed;
                        if v.looped && v.clip.is_complete() && clip_dur > 0.0 {
                            src_t = src_t.rem_euclid(clip_dur);
                        }
                        let (mut l, mut r) = sample_at(samples, src_t * v.clip.rate as f64);
                        // 音声ディレイ: 遅れた音を重ねる(オブジェクトの先頭より前は鳴らさない)
                        for &(delay, g) in &fx.delays {
                            if local >= delay {
                                let (dl, dr) = sample_at(samples, (src_t - delay * v.speed) * v.clip.rate as f64);
                                l += dl * g;
                                r += dr * g;
                            }
                        }
                        let (gl, gr) = gains(&v.volume, &v.pan, &v.bounds, v.start_frame, v.fps, local);
                        let fade = fx.fade(local, v.end - v.start);
                        out[i * 2] += l * gl * fade;
                        out[i * 2 + 1] += r * gr * fade;
                    }
                });
            }
            ObjectKind::SceneAudio => {
                let src = o.source();
                let index = src.and_then(|f| f.get("scene")).and_then(Value::as_f64).unwrap_or(1.0).max(0.0) as u32;
                if stack.contains(&index) || stack.len() >= MAX_NEST {
                    continue;
                }
                let Some(sub) = project.view(index) else { continue };
                let out_filter = o.filters.iter().rev().find(|f| f.name == registry::STANDARD_PLAY);
                let (volume, pan) = (track(out_filter, "音量", 100.0), track(out_filter, "左右", 0.0));
                let offset = track(src, "再生位置", 0.0).start;
                let looped = matches!(src.and_then(|f| f.get("ループ再生")), Some(Value::Bool(true)));
                let sub_len = rate.frame_to_secs(sub.length());
                let (o_start, o_end) = (rate.frame_to_secs(o.start), rate.frame_to_secs(o.end + 1));
                let bounds = o.boundaries();
                let fx = AudioFx::of(o);
                // このバッファのうちオブジェクトが鳴っている範囲
                let i0 = (((o_start - start_secs) / dt).ceil().max(0.0) as usize).min(frames);
                let i1 = (((o_end - start_secs) / dt).ceil().max(0.0) as usize).min(frames);
                let mut tmp = Vec::new();
                let mut i = i0;
                while i < i1 {
                    let local = start_secs + i as f64 * dt - o_start;
                    // 再生速度は未対応(等速で鳴らす)
                    let mut sub_t = offset + local;
                    // ループ時は、シーンの終わりで折り返すところまでを 1 回で混ぜる
                    let mut n = i1 - i;
                    if looped && sub_len > 0.0 {
                        sub_t = sub_t.rem_euclid(sub_len);
                        n = n.min((((sub_len - sub_t) / dt).ceil() as usize).max(1));
                    }
                    tmp.clear();
                    tmp.resize(n * 2, 0.0);
                    stack.push(index);
                    mix_scene(project, &sub, resolve, sub_t, out_rate, &mut tmp, blocking, stack, None);
                    stack.pop();
                    for k in 0..n {
                        let lk = local + k as f64 * dt;
                        let (gl, gr) = gains(&volume, &pan, &bounds, o.start, rate.fps(), lk);
                        let fade = fx.fade(lk, o_end - o_start);
                        out[(i + k) * 2] += tmp[k * 2] * gl * fade;
                        out[(i + k) * 2 + 1] += tmp[k * 2 + 1] * gr * fade;
                    }
                    i += n;
                }
            }
            ObjectKind::FilterObject => {
                // 音声のフィルタオブジェクト: ここまでに混ぜた(上のレイヤーの)音に、この区間だけ効果をかける
                let fx = AudioFx::of(o);
                let (o_start, o_end) = (rate.frame_to_secs(o.start), rate.frame_to_secs(o.end + 1));
                let i0 = (((o_start - start_secs) / dt).ceil().max(0.0) as usize).min(frames);
                let i1 = (((o_end - start_secs) / dt).ceil().max(0.0) as usize).min(frames);
                if i0 >= i1 {
                    continue;
                }
                // ディレイ: 上のレイヤーの音を、遅らせた時刻でもう一度混ぜて重ねる
                for &(delay, gain) in &fx.delays {
                    let mut tmp = vec![0.0f32; out.len()];
                    mix_scene(project, scene, resolve, start_secs - delay, out_rate, &mut tmp, blocking, stack, Some(o.layer));
                    for i in i0..i1 {
                        let local = start_secs + i as f64 * dt - o_start;
                        if local >= delay {
                            out[i * 2] += tmp[i * 2] * gain;
                            out[i * 2 + 1] += tmp[i * 2 + 1] * gain;
                        }
                    }
                }
                if !fx.fades.is_empty() {
                    for i in i0..i1 {
                        let k = fx.fade(start_secs + i as f64 * dt - o_start, o_end - o_start);
                        out[i * 2] *= k;
                        out[i * 2 + 1] *= k;
                    }
                }
            }
            _ => {}
        }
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
    fn scene_audio() {
        // シーン 1 に ramp を 0 秒目から置き、Root のシーン(音声)で 1 秒目から鳴らす
        let lib = Arc::new(AudioLibrary::new(Arc::new(utl_media::NullBackend), RATE));
        let samples: Vec<f32> = (0..RATE * 2).flat_map(|i| [i as f32 / 2000.0; 2]).collect();
        lib.insert(Path::new("ramp.wav"), AudioClip::from_samples(RATE, samples));
        let mut p = Project::new(ProjectSettings { rate: utl_core::FrameRate::new(10, 1), ..Default::default() });
        let s1 = p.add_scene().unwrap();
        p.switch_scene(s1);
        let mut a = TimelineObject::new(ObjectKind::Audio, 0, 0, 19);
        a.source_mut().unwrap().set("file", Value::Path("ramp.wav".into()));
        p.add(a);
        p.switch_scene(0);
        let mut so = TimelineObject::new(ObjectKind::SceneAudio, 0, 10, 39);
        so.filters.last_mut().unwrap().set("音量", Value::Track(Track::fixed(50.0)));
        p.add(so);

        assert_eq!(at(&p, &lib, 0.5), (0.0, 0.0));
        // Root 1.5 秒 = シーン 0.5 秒 = 素材 0.5 秒目(0.25)× 音量 50%
        assert!((at(&p, &lib, 1.5).0 - 0.125).abs() < 1e-3, "{:?}", at(&p, &lib, 1.5));
        // シーンの長さ(2 秒)を過ぎると無音
        assert_eq!(at(&p, &lib, 3.5), (0.0, 0.0));

        // ループ再生: Root 3.5 秒 = シーン 2.5 秒 → 0.5 秒目
        let id = p.objects()[0].id;
        p.get_mut(id).unwrap().source_mut().unwrap().set("ループ再生", Value::Bool(true));
        assert!((at(&p, &lib, 3.5).0 - 0.125).abs() < 1e-3);
        // 1 つのバッファがシーンの終わりをまたいでも正しく折り返す
        let mut out = vec![0.0f32; 2 * 200];
        mix(&p, &lib, 2.9, RATE, &mut out, true);
        assert!((out[0] - 0.95 * 0.5).abs() < 1e-3 && (out[150 * 2] - 0.025 * 0.5).abs() < 2e-3, "{} {}", out[0], out[300]);

        // 自分自身を鳴らすシーン(音声)は無視する
        p.switch_scene(s1);
        p.add(TimelineObject::new(ObjectKind::SceneAudio, 1, 0, 19));
        p.switch_scene(0);
        assert!((at(&p, &lib, 1.5).0 - 0.125).abs() < 1e-3);
    }

    #[test]
    fn audio_effects() {
        // 音量フェード 0.5 秒: オブジェクトは 1〜3 秒
        let (p, lib) = setup(|o| {
            let mut f = Filter::new("音量フェード").unwrap();
            f.set("イン", Value::Track(Track::fixed(0.5)));
            f.set("アウト", Value::Track(Track::fixed(0.5)));
            o.add_effect(f);
        });
        // 1.25 秒: 素材 0.25 秒目(0.125)× フェード 0.5
        assert!((at(&p, &lib, 1.25).0 - 0.0625).abs() < 1e-3, "{:?}", at(&p, &lib, 1.25));
        assert!((at(&p, &lib, 2.0).0 - 0.5).abs() < 1e-3);
        // 2.75 秒: 素材 1.75 秒目(0.875)× 残り 0.25 秒 / 0.5
        assert!((at(&p, &lib, 2.75).0 - 0.4375).abs() < 1e-3);

        // 音声ディレイ 500ms・強さ 50%: 1.75 秒 = 素材 0.75 秒目 + 0.25 秒目 × 0.5
        let (p, lib) = setup(|o| {
            let mut f = Filter::new("音声ディレイ").unwrap();
            f.set("遅延時間", Value::Track(Track::fixed(500.0)));
            f.set("強さ", Value::Track(Track::fixed(50.0)));
            o.add_effect(f);
        });
        assert!((at(&p, &lib, 1.25).0 - 0.125).abs() < 1e-3, "遅延より前は元の音だけ");
        assert!((at(&p, &lib, 1.75).0 - (0.375 + 0.0625)).abs() < 1e-3, "{:?}", at(&p, &lib, 1.75));
    }

    #[test]
    fn audio_filter_object() {
        // レイヤー 0 の ramp(1〜3 秒)に、レイヤー 1 の音量フェードのフィルタオブジェクト(1〜2 秒、イン 0.5 秒)
        let (mut p, lib) = setup(|_| {});
        let mut f = Filter::new("音量フェード").unwrap();
        f.set("イン", Value::Track(Track::fixed(0.5)));
        f.set("アウト", Value::Track(Track::fixed(0.0)));
        let fo = TimelineObject::new_filter_object(f, 1, 10, 19);
        assert!(fo.audio && fo.kind() == ObjectKind::FilterObject);
        p.add(fo);
        // 1.25 秒: 素材 0.25 秒目(0.125)× フェード 0.5
        assert!((at(&p, &lib, 1.25).0 - 0.0625).abs() < 1e-3, "{:?}", at(&p, &lib, 1.25));
        // フィルタオブジェクトの外(2.5 秒)は元のまま
        assert!((at(&p, &lib, 2.5).0 - 0.75).abs() < 1e-3);
        // 上のレイヤーにだけかかる: フィルタより下(レイヤー 2)の音は弱まらない
        let (mut q, lib) = setup(|o| o.layer = 2);
        let mut f = Filter::new("音量フェード").unwrap();
        f.set("イン", Value::Track(Track::fixed(0.5)));
        q.add(TimelineObject::new_filter_object(f, 1, 10, 19));
        assert!((at(&q, &lib, 1.25).0 - 0.125).abs() < 1e-3);

        // ディレイのフィルタオブジェクト(500ms・50%)
        let (mut p, lib) = setup(|_| {});
        let mut d = Filter::new("音声ディレイ").unwrap();
        d.set("遅延時間", Value::Track(Track::fixed(500.0)));
        d.set("強さ", Value::Track(Track::fixed(50.0)));
        p.add(TimelineObject::new_filter_object(d, 1, 10, 29));
        // 1.75 秒: 元(0.375)+ 1.25 秒の音(0.125)× 0.5
        assert!((at(&p, &lib, 1.75).0 - (0.375 + 0.0625)).abs() < 1e-3, "{:?}", at(&p, &lib, 1.75));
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
