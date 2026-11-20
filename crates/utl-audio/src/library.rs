//! デコード済み音声クリップの管理。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use utl_media::MediaBackend;

/// デコード済みの音声(ステレオ、LRLR…)への参照
#[derive(Clone, Copy)]
pub enum Samples<'a> {
    /// メモリ上の f32(短い素材)
    F32(&'a [f32]),
    /// キャッシュファイルを読み込み専用で割り当てた i16(長い素材)
    I16(&'a [i16]),
}

impl Samples<'_> {
    /// サンプル数(左右で 1)
    pub fn frames(&self) -> usize {
        match self {
            Samples::F32(s) => s.len() / 2,
            Samples::I16(s) => s.len() / 2,
        }
    }

    /// `i` 番目の (左, 右)
    pub fn get(&self, i: usize) -> (f32, f32) {
        match self {
            Samples::F32(s) => (s[i * 2], s[i * 2 + 1]),
            Samples::I16(s) => (f32::from(s[i * 2]) / 32768.0, f32::from(s[i * 2 + 1]) / 32768.0),
        }
    }
}

/// 長い素材のキャッシュファイル(ステレオ i16)。デコードしながら書き、読む側は書けた所まで使う
struct Mapped {
    map: memmap2::Mmap,
    file: std::fs::File,
    /// 書き終えたサンプル数(左右で 1)
    frames: std::sync::atomic::AtomicUsize,
    /// ファイルの大きさ(サンプル数)
    capacity: usize,
}

enum Store {
    Memory(RwLock<Vec<f32>>),
    Mapped(Mapped),
}

/// 音声クリップ。短い素材はメモリに f32 で、長い素材はディスクのキャッシュファイルに i16 で持つ
/// (1 分あたり、メモリなら約 23MB、キャッシュファイルなら約 11.5MB で、メモリには必要な部分だけが載る)
pub struct AudioClip {
    pub rate: u32,
    store: Store,
    complete: AtomicBool,
    error: Mutex<Option<String>>,
    /// 波形表示用のピーク(PEAK_BLOCK サンプルごとの左右の絶対値の最大)
    peaks: Mutex<Option<Arc<Vec<f32>>>>,
}

/// 波形のピーク 1 つあたりのサンプル数
pub const PEAK_BLOCK: usize = 256;

impl AudioClip {
    fn new(rate: u32) -> Self {
        Self::with_store(rate, Store::Memory(RwLock::new(Vec::new())))
    }

    fn with_store(rate: u32, store: Store) -> Self {
        Self { rate, store, complete: AtomicBool::new(false), error: Mutex::new(None), peaks: Mutex::new(None) }
    }

    /// テストや生成音用: サンプルから直接作る
    pub fn from_samples(rate: u32, samples: Vec<f32>) -> Self {
        let c = Self::with_store(rate, Store::Memory(RwLock::new(samples)));
        c.complete.store(true, Ordering::Release);
        c
    }

    /// デコードが最後まで終わったか
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    /// ディスクのキャッシュファイルを使っているか
    pub fn is_cached_on_disk(&self) -> bool {
        matches!(self.store, Store::Mapped(_))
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
            let p = self.read(true, |s| {
                (0..s.frames().div_ceil(PEAK_BLOCK))
                    .map(|b| {
                        (b * PEAK_BLOCK..((b + 1) * PEAK_BLOCK).min(s.frames())).fold(0.0f32, |m, i| {
                            let (l, r) = s.get(i);
                            m.max(l.abs()).max(r.abs())
                        })
                    })
                    .collect::<Vec<f32>>()
            })?;
            *cache = Some(Arc::new(p));
        }
        cache.clone()
    }

    /// デコード済みの長さ(秒)
    pub fn duration_secs(&self) -> f64 {
        self.read(true, |s| s.frames() as f64 / self.rate as f64).unwrap_or(0.0)
    }

    /// サンプル列を読む。`blocking` が false のとき(オーディオコールバック内)はロックを待たず、
    /// 取れなければ None を返す
    pub(crate) fn read<R>(&self, blocking: bool, f: impl FnOnce(Samples) -> R) -> Option<R> {
        match &self.store {
            Store::Memory(lock) => {
                let guard = if blocking { lock.read().ok()? } else { lock.try_read().ok()? };
                Some(f(Samples::F32(&guard)))
            }
            Store::Mapped(m) => {
                let n = m.frames.load(Ordering::Acquire).min(m.capacity);
                // SAFETY: 割り当ては 2 バイト境界(ページ境界)で、書き終えた範囲だけを読む
                let data = unsafe { std::slice::from_raw_parts(m.map.as_ptr() as *const i16, n * 2) };
                Some(f(Samples::I16(data)))
            }
        }
    }

    /// デコードした音声を足す
    fn append(&self, chunk: &[f32]) {
        match &self.store {
            Store::Memory(lock) => lock.write().unwrap().extend_from_slice(chunk),
            Store::Mapped(m) => {
                use std::os::unix::fs::FileExt;
                let at = m.frames.load(Ordering::Acquire);
                let n = (chunk.len() / 2).min(m.capacity.saturating_sub(at));
                if n == 0 {
                    return;
                }
                let bytes: Vec<u8> = chunk[..n * 2].iter().flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect();
                if m.file.write_all_at(&bytes, (at * 4) as u64).is_ok() {
                    m.frames.store(at + n, Ordering::Release);
                }
            }
        }
    }
}

/// 音声ファイル → クリップ。要求されたファイルを初回だけバックグラウンドでデコードする。
pub struct AudioLibrary {
    backend: Arc<dyn MediaBackend>,
    rate: u32,
    clips: Mutex<HashMap<PathBuf, Arc<AudioClip>>>,
    /// これより長い素材はディスクのキャッシュに置く(秒)
    long_secs: f64,
    cache_dir: Option<PathBuf>,
}

/// 既定のキャッシュの場所(`$XDG_CACHE_HOME` または `~/.cache` の ubuntutl/audio)
fn default_cache_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|d| d.join("ubuntutl").join("audio"))
}

/// 素材のキャッシュファイル名(パス・大きさ・更新日時・サンプリングレートから決める)
fn cache_name(path: &Path, rate: u32) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let key = format!("{}\0{}\0{}\0{}", abs.to_string_lossy(), meta.len(), mtime, rate);
    let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    Some(format!("{h:016x}"))
}

impl AudioLibrary {
    /// `rate`: クリップを保持するサンプルレート(再生時は出力デバイスのレートへ補間する)
    pub fn new(backend: Arc<dyn MediaBackend>, rate: u32) -> Self {
        Self { backend, rate, clips: Mutex::new(HashMap::new()), long_secs: 600.0, cache_dir: default_cache_dir() }
    }

    /// 長い素材の扱いを変える(テスト用など): `long_secs` 秒より長いものを `dir` にキャッシュする
    pub fn with_disk_cache(mut self, long_secs: f64, dir: Option<PathBuf>) -> Self {
        self.long_secs = long_secs;
        self.cache_dir = dir;
        self
    }

    /// 長い素材用に、キャッシュファイルを用意する。作り終えたものがあれば完成済みのクリップを返す
    fn mapped_clip(&self, path: &Path, duration: f64) -> Option<(Arc<AudioClip>, bool)> {
        let dir = self.cache_dir.as_ref()?;
        std::fs::create_dir_all(dir).ok()?;
        let name = cache_name(path, self.rate)?;
        let (data, done) = (dir.join(format!("{name}.pcm")), dir.join(format!("{name}.done")));
        let finished = std::fs::read_to_string(&done).ok().and_then(|t| t.trim().parse::<usize>().ok());
        let capacity = match finished {
            Some(n) => n,
            None => (duration * self.rate as f64 * 1.02) as usize + self.rate as usize,
        };
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(finished.is_none()).open(&data).ok()?;
        file.set_len((capacity.max(1) * 4) as u64).ok()?;
        // SAFETY: このファイルはこのライブラリだけが書く(書き終えた範囲だけを読む)
        let map = unsafe { memmap2::MmapOptions::new().map(&file) }.ok()?;
        let mapped = Mapped { map, file, frames: std::sync::atomic::AtomicUsize::new(finished.unwrap_or(0)), capacity };
        let clip = Arc::new(AudioClip::with_store(self.rate, Store::Mapped(mapped)));
        if finished.is_some() {
            clip.complete.store(true, Ordering::Release);
        }
        Some((clip, finished.is_some()))
    }

    /// クリップを取得する。まだ無ければデコードを開始する(すぐ返る)。
    pub fn clip(self: &Arc<Self>, path: &Path) -> Arc<AudioClip> {
        let mut clips = self.clips.lock().unwrap();
        if let Some(c) = clips.get(path) {
            return c.clone();
        }
        // 長い素材はディスクのキャッシュへ(作り終えたものがあれば、デコードせずにそのまま使う)
        let duration = self.backend.probe(path).ok().and_then(|i| i.duration_secs);
        let mapped = duration.filter(|d| *d > self.long_secs).and_then(|d| self.mapped_clip(path, d));
        if let Some((clip, true)) = &mapped {
            clips.insert(path.to_path_buf(), clip.clone());
            return clip.clone();
        }
        let clip = mapped.map_or_else(|| Arc::new(AudioClip::new(self.rate)), |(c, _)| c);
        clips.insert(path.to_path_buf(), clip.clone());
        drop(clips);

        let (lib, c, p) = (self.clone(), clip.clone(), path.to_path_buf());
        let spawned = std::thread::Builder::new().name("utl-audio-decode".into()).spawn(move || {
            // 長さが分かれば先に確保して、デコード中の再確保(=再生側のロック待ち)を減らす
            if let (Store::Memory(lock), Some(d)) = (&c.store, duration) {
                let cap = (d * lib.rate as f64 * 2.0) as usize + 4096;
                lock.write().unwrap().reserve(cap);
            }
            let result = lib.backend.decode_audio(&p, lib.rate, &mut |chunk| {
                c.append(chunk);
                // ライブラリから外されたら中断
                Arc::strong_count(&c) > 1
            });
            match result {
                Err(e) => {
                    eprintln!("{}: {e}", p.display());
                    *c.error.lock().unwrap() = Some(e.to_string());
                }
                Ok(()) => {
                    // 作り終えた印(次回からはデコードしない)
                    if let (Store::Mapped(m), Some(dir), Some(name)) = (&c.store, &lib.cache_dir, cache_name(&p, lib.rate))
                        && Arc::strong_count(&c) > 1
                    {
                        let _ = std::fs::write(dir.join(format!("{name}.done")), m.frames.load(Ordering::Acquire).to_string());
                    }
                }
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
