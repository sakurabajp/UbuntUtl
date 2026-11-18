//! デコード済み音声クリップの管理。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use utl_media::MediaBackend;

/// メモリ上の音声(ステレオ f32、LRLR…)。
/// 将来、長尺素材に備えてストリーミング読み込みに置き換える(現状 1 分あたり約 23MB)。
pub struct AudioClip {
    pub rate: u32,
    samples: RwLock<Vec<f32>>,
    complete: AtomicBool,
    error: Mutex<Option<String>>,
    /// 波形表示用のピーク(PEAK_BLOCK サンプルごとの左右の絶対値の最大)
    peaks: Mutex<Option<Arc<Vec<f32>>>>,
}

/// 波形のピーク 1 つあたりのサンプル数
pub const PEAK_BLOCK: usize = 256;

impl AudioClip {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            samples: RwLock::new(Vec::new()),
            complete: AtomicBool::new(false),
            error: Mutex::new(None),
            peaks: Mutex::new(None),
        }
    }

    /// テストや生成音用: サンプルから直接作る
    pub fn from_samples(rate: u32, samples: Vec<f32>) -> Self {
        let c = Self::new(rate);
        *c.samples.write().unwrap() = samples;
        c.complete.store(true, Ordering::Release);
        c
    }

    /// デコードが最後まで終わったか
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// 波形表示用のピーク。デコードが終わってから最初の呼び出しで計算する
    pub fn peaks(&self) -> Option<Arc<Vec<f32>>> {
        if !self.is_complete() {
            return None;
        }
        let mut cache = self.peaks.lock().ok()?;
        if cache.is_none() {
            let samples = self.samples.read().ok()?;
            let p: Vec<f32> = samples
                .chunks(PEAK_BLOCK * 2)
                .map(|block| block.iter().fold(0.0f32, |m, v| m.max(v.abs())))
                .collect();
            *cache = Some(Arc::new(p));
        }
        cache.clone()
    }

    /// デコード済みの長さ(秒)
    pub fn duration_secs(&self) -> f64 {
        self.samples.read().map_or(0.0, |s| s.len() as f64 / 2.0 / self.rate as f64)
    }

    /// サンプル列を読む。`blocking` が false のとき(オーディオコールバック内)はロックを待たず、
    /// 取れなければ None を返す
    pub(crate) fn read<R>(&self, blocking: bool, f: impl FnOnce(&[f32]) -> R) -> Option<R> {
        let guard = if blocking { self.samples.read().ok()? } else { self.samples.try_read().ok()? };
        Some(f(&guard))
    }
}

/// 音声ファイル → クリップ。要求されたファイルを初回だけバックグラウンドでデコードする。
pub struct AudioLibrary {
    backend: Arc<dyn MediaBackend>,
    rate: u32,
    clips: Mutex<HashMap<PathBuf, Arc<AudioClip>>>,
}

impl AudioLibrary {
    /// `rate`: クリップを保持するサンプルレート(再生時は出力デバイスのレートへ補間する)
    pub fn new(backend: Arc<dyn MediaBackend>, rate: u32) -> Self {
        Self { backend, rate, clips: Mutex::new(HashMap::new()) }
    }

    /// クリップを取得する。まだ無ければデコードを開始する(すぐ返る)。
    pub fn clip(self: &Arc<Self>, path: &Path) -> Arc<AudioClip> {
        let mut clips = self.clips.lock().unwrap();
        if let Some(c) = clips.get(path) {
            return c.clone();
        }
        let clip = Arc::new(AudioClip::new(self.rate));
        clips.insert(path.to_path_buf(), clip.clone());
        drop(clips);

        let (lib, c, p) = (self.clone(), clip.clone(), path.to_path_buf());
        let spawned = std::thread::Builder::new().name("utl-audio-decode".into()).spawn(move || {
            // 長さが分かれば先に確保して、デコード中の再確保(=再生側のロック待ち)を減らす
            if let Ok(Some(d)) = lib.backend.probe(&p).map(|i| i.duration_secs) {
                let cap = (d * lib.rate as f64 * 2.0) as usize + 4096;
                c.samples.write().unwrap().reserve(cap);
            }
            let result = lib.backend.decode_audio(&p, lib.rate, &mut |chunk| {
                c.samples.write().unwrap().extend_from_slice(chunk);
                // ライブラリから外されたら中断
                Arc::strong_count(&c) > 1
            });
            if let Err(e) = result {
                eprintln!("{}: {e}", p.display());
                *c.error.lock().unwrap() = Some(e.to_string());
            }
            c.complete.store(true, Ordering::Release);
        });
        if let Err(e) = spawned {
            *clip.error.lock().unwrap() = Some(e.to_string());
            clip.complete.store(true, Ordering::Release);
        }
        clip
    }

    /// 既にあるクリップだけを返す(ロックを待たない。オーディオコールバック用)
    pub fn try_clip(&self, path: &Path) -> Option<Arc<AudioClip>> {
        self.clips.try_lock().ok()?.get(path).cloned()
    }

    /// テスト用: クリップを直接登録する
    pub fn insert(&self, path: &Path, clip: AudioClip) {
        self.clips.lock().unwrap().insert(path.to_path_buf(), Arc::new(clip));
    }

    /// 使われていないクリップを解放する
    pub fn retain(&self, mut keep: impl FnMut(&Path) -> bool) {
        self.clips.lock().unwrap().retain(|p, _| keep(p));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks() {
        // 1 ブロック目は小さく、2 ブロック目の右チャンネルに大きな値
        let mut samples = vec![0.1f32; PEAK_BLOCK * 2 * 2];
        samples[PEAK_BLOCK * 2 + 5] = -0.9;
        let clip = AudioClip::from_samples(48000, samples);
        let p = clip.peaks().unwrap();
        assert_eq!(p.len(), 2);
        assert!((p[0] - 0.1).abs() < 1e-6 && (p[1] - 0.9).abs() < 1e-6);
    }
}
