//! cpal による音声出力。再生中の基準クロックを兼ねる。

use crate::library::AudioLibrary;
use crate::library::AudioClip;
use crate::mixer::mix_with;
use std::collections::HashMap;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use utl_core::Project;

/// コールバックと共有する状態
struct Shared {
    library: Arc<AudioLibrary>,
    project: Mutex<Option<Arc<Project>>>,
    playing: AtomicBool,
    /// play() のたびに増える。コールバックが再生開始を検知するのに使う
    generation: AtomicU64,
    /// 再生開始位置(秒, f64 のビット列)
    start_secs: AtomicU64,
    /// 開始から出力したフレーム数
    played: AtomicU64,
    /// 直近のコールバック開始時点での出力済みフレーム数・時刻(epoch からのナノ秒)
    last_cb_frames: AtomicU64,
    last_cb_nanos: AtomicU64,
    /// デバイスまでの出力遅延(ナノ秒)
    latency_nanos: AtomicU64,
    epoch: Instant,
}

pub struct AudioEngine {
    shared: Arc<Shared>,
    rate: u32,
    _stream: cpal::Stream,
}

fn store_f64(a: &AtomicU64, v: f64) {
    a.store(v.to_bits(), Ordering::Release);
}

fn load_f64(a: &AtomicU64) -> f64 {
    f64::from_bits(a.load(Ordering::Acquire))
}

impl AudioEngine {
    /// 既定の出力デバイスを開く(デバイスが無い環境ではエラー)
    pub fn new(library: Arc<AudioLibrary>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("音声出力デバイスがありません")?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let config: cpal::StreamConfig = supported.config();
        let shared = Arc::new(Shared {
            library,
            project: Mutex::new(None),
            playing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            start_secs: AtomicU64::new(0),
            played: AtomicU64::new(0),
            last_cb_frames: AtomicU64::new(0),
            last_cb_nanos: AtomicU64::new(0),
            latency_nanos: AtomicU64::new(0),
            epoch: Instant::now(),
        });
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&device, &config, shared.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, &config, shared.clone()),
            cpal::SampleFormat::U16 => build::<u16>(&device, &config, shared.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, &config, shared.clone()),
            other => return Err(format!("未対応のサンプル形式です: {other:?}")),
        }?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { shared, rate: config.sample_rate, _stream: stream })
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// `from_secs` から再生を始める(再生中に呼べばその位置へ移動する)
    pub fn play(&self, project: Arc<Project>, from_secs: f64) {
        *self.shared.project.lock().unwrap() = Some(project);
        store_f64(&self.shared.start_secs, from_secs);
        self.shared.played.store(0, Ordering::Release);
        self.shared.last_cb_frames.store(0, Ordering::Release);
        self.shared.last_cb_nanos.store(self.shared.epoch.elapsed().as_nanos() as u64, Ordering::Release);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        self.shared.playing.store(true, Ordering::Release);
    }

    pub fn stop(&self) {
        self.shared.playing.store(false, Ordering::Release);
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// 再生中にプロジェクトが編集されたときに差し替える
    pub fn set_project(&self, project: Arc<Project>) {
        *self.shared.project.lock().unwrap() = Some(project);
    }

    /// いまスピーカーから出ている音の、タイムライン上の時刻(秒)
    pub fn position_secs(&self) -> f64 {
        let s = &self.shared;
        let start = load_f64(&s.start_secs);
        let rate = self.rate as f64;
        let cb_frames = s.last_cb_frames.load(Ordering::Acquire) as f64;
        let played = s.played.load(Ordering::Acquire) as f64;
        let now = s.epoch.elapsed().as_nanos() as f64;
        let since_cb = (now - s.last_cb_nanos.load(Ordering::Acquire) as f64).max(0.0) / 1e9;
        let latency = s.latency_nanos.load(Ordering::Acquire) as f64 / 1e9;
        // 直近のコールバック以降の経過時間で補間し、出力済みの範囲を超えないようにする
        let heard = (cb_frames / rate + since_cb - latency).clamp(0.0, played / rate);
        start + heard
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    let mut stereo: Vec<f32> = Vec::new();
    let mut project: Option<Arc<Project>> = None;
    let mut seen_generation = u64::MAX;
    // 一度見つけたクリップを覚えておき、ライブラリのロックが取れないときも鳴らし続ける
    let mut clips: HashMap<String, Arc<AudioClip>> = HashMap::new();

    let data_cb = move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
        let frames = data.len() / channels.max(1);
        let ts = info.timestamp();
        shared.latency_nanos.store(ts.playback.duration_since(ts.callback).as_nanos() as u64, Ordering::Release);

        if !shared.playing.load(Ordering::Acquire) {
            data.fill(T::EQUILIBRIUM);
            return;
        }
        let generation = shared.generation.load(Ordering::Acquire);
        if generation != seen_generation {
            seen_generation = generation;
            project = None;
            clips.clear();
        }
        // ロックが取れたときだけ最新のプロジェクトに差し替える(取れなければ前のものを使う)
        if let Ok(p) = shared.project.try_lock()
            && let Some(p) = p.as_ref()
        {
            project = Some(p.clone());
        }

        let played = shared.played.load(Ordering::Acquire);
        shared.last_cb_frames.store(played, Ordering::Release);
        shared.last_cb_nanos.store(shared.epoch.elapsed().as_nanos() as u64, Ordering::Release);
        let t0 = load_f64(&shared.start_secs) + played as f64 / rate as f64;

        stereo.resize(frames * 2, 0.0);
        match &project {
            Some(p) => {
                let library = &shared.library;
                let mut resolve = |path: &str| -> Option<Arc<AudioClip>> {
                    if let Some(c) = clips.get(path) {
                        return Some(c.clone());
                    }
                    let c = library.try_clip(std::path::Path::new(path))?;
                    clips.insert(path.to_string(), c.clone());
                    Some(c)
                };
                mix_with(p, &mut resolve, t0, rate, &mut stereo, false);
            }
            None => stereo.fill(0.0),
        }
        for (i, frame) in data.chunks_mut(channels).enumerate() {
            let (l, r) = (stereo[i * 2], stereo[i * 2 + 1]);
            for (c, s) in frame.iter_mut().enumerate() {
                let v = match (channels, c) {
                    (1, _) => (l + r) * 0.5,
                    (_, 0) => l,
                    (_, 1) => r,
                    _ => 0.0,
                };
                *s = T::from_sample(v);
            }
        }
        shared.played.fetch_add(frames as u64, Ordering::AcqRel);
    };
    let err_cb = |e: cpal::Error| eprintln!("音声出力エラー: {e}");
    device.build_output_stream::<T, _, _>(*config, data_cb, err_cb, None).map_err(|e| e.to_string())
}
