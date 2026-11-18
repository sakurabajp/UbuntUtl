//! バックグラウンドでデコードしてフレームを供給するサーバ。
//!
//! UI スレッドは [`FrameServer::get`] を毎フレーム呼ぶだけでよい。
//! キャッシュに無いフレームはワーカーに要求し、届くまでは同じスロットの直前のフレームを返す
//! (再生中に UI が止まらない)。届いたら `Notify` で再描画を促す。

use crate::{MediaBackend, MediaError, MediaInfo, VideoFrame, VideoSource};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// フレームキャッシュの上限(バイト)。1080p RGBA は 1 枚約 8MB
const CACHE_BYTES: usize = 512 * 1024 * 1024;
/// 同時に開いておくデコーダ数の上限
const MAX_DECODERS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    millis: i64,
}

impl CacheKey {
    fn new(path: &Path, secs: f64) -> Self {
        Self { path: path.to_path_buf(), millis: (secs * 1000.0).round() as i64 }
    }
}

struct Request {
    slot: u64,
    path: PathBuf,
    /// 今すぐ表示したい時刻(キャッシュ済みなら None)
    primary: Option<f64>,
    /// 先読みする時刻(再生中の次のフレームなど)
    prefetch: Vec<f64>,
}

#[derive(Default)]
struct State {
    cache: HashMap<CacheKey, VideoFrame>,
    order: VecDeque<CacheKey>,
    bytes: usize,
    /// スロット(= オブジェクト)ごとの最新フレーム
    latest: HashMap<u64, (PathBuf, VideoFrame)>,
    /// スロットごとの未処理要求(最新のものだけ残す)
    pending: HashMap<u64, Request>,
    /// 処理中の要求数
    busy: usize,
    errors: HashMap<PathBuf, MediaError>,
    infos: HashMap<PathBuf, Result<MediaInfo, MediaError>>,
    shutdown: bool,
}

impl State {
    fn insert(&mut self, key: CacheKey, frame: VideoFrame) {
        if self.cache.contains_key(&key) {
            return;
        }
        self.bytes += frame.byte_size();
        self.order.push_back(key.clone());
        self.cache.insert(key, frame);
        while self.bytes > CACHE_BYTES {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(f) = self.cache.remove(&old) {
                self.bytes -= f.byte_size();
            }
        }
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    notify: Mutex<Option<Notify>>,
}

pub struct FrameServer {
    backend: Arc<dyn MediaBackend>,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl FrameServer {
    pub fn new(backend: Arc<dyn MediaBackend>) -> Self {
        let shared = Arc::new(Shared { state: Mutex::default(), wake: Condvar::new(), notify: Mutex::new(None) });
        let worker = {
            let shared = shared.clone();
            let backend = backend.clone();
            std::thread::Builder::new()
                .name("utl-decode".into())
                .spawn(move || worker_loop(&*backend, &shared))
                .expect("デコードスレッドの起動")
        };
        Self { backend, shared, worker: Some(worker) }
    }

    /// フレームが届いたときに呼ぶコールバック(UI の再描画要求など)
    pub fn set_notify(&self, notify: Notify) {
        *self.shared.notify.lock().unwrap() = Some(notify);
    }

    /// メディア情報(結果はキャッシュされる)
    pub fn probe(&self, path: &Path) -> Result<MediaInfo, MediaError> {
        if let Some(r) = self.shared.state.lock().unwrap().infos.get(path) {
            return r.clone();
        }
        let r = self.backend.probe(path);
        self.shared.state.lock().unwrap().infos.insert(path.to_path_buf(), r.clone());
        r
    }

    /// `slot`(オブジェクト ID など、デコーダを使い分ける単位)で `path` の `secs` 秒のフレームを取得する。
    /// 準備できていなければデコードを要求し、同じスロットの直前のフレーム(あれば)を返す。
    pub fn get(&self, slot: u64, path: &Path, secs: f64) -> Option<VideoFrame> {
        self.get_with_prefetch(slot, path, secs, &[])
    }

    /// [`Self::get`] に加えて、`upcoming` の時刻のフレームを空き時間に先読みさせる(再生中に使う)。
    pub fn get_with_prefetch(&self, slot: u64, path: &Path, secs: f64, upcoming: &[f64]) -> Option<VideoFrame> {
        let mut st = self.shared.state.lock().unwrap();
        if st.errors.contains_key(path) {
            return None;
        }
        let prefetch: Vec<f64> =
            upcoming.iter().copied().filter(|t| !st.cache.contains_key(&CacheKey::new(path, *t))).collect();
        let hit = st.cache.get(&CacheKey::new(path, secs)).cloned();
        if hit.is_none() || !prefetch.is_empty() {
            let primary = if hit.is_some() { None } else { Some(secs) };
            st.pending.insert(slot, Request { slot, path: path.to_path_buf(), primary, prefetch });
            self.shared.wake.notify_one();
        }
        match hit {
            Some(f) => {
                st.latest.insert(slot, (path.to_path_buf(), f.clone()));
                Some(f)
            }
            None => st.latest.get(&slot).filter(|(p, _)| p == path).map(|(_, f)| f.clone()),
        }
    }

    /// キャッシュにあるフレームだけを返す(デコードは要求しない)
    pub fn peek(&self, path: &Path, secs: f64) -> Option<VideoFrame> {
        self.shared.state.lock().unwrap().cache.get(&CacheKey::new(path, secs)).cloned()
    }

    /// 読み込みに失敗したファイルのエラー
    pub fn error(&self, path: &Path) -> Option<MediaError> {
        self.shared.state.lock().unwrap().errors.get(path).cloned()
    }

    /// 表示待ちの要求が無いか(先読みだけの要求は数えない)
    pub fn is_idle(&self) -> bool {
        let st = self.shared.state.lock().unwrap();
        st.busy == 0 && st.pending.values().all(|r| r.primary.is_none())
    }

    /// エラー記録を消して再試行できるようにする(ファイルを差し替えたとき用)
    pub fn clear_errors(&self) {
        let mut st = self.shared.state.lock().unwrap();
        st.errors.clear();
        st.infos.retain(|_, r| r.is_ok());
    }
}

impl Drop for FrameServer {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().shutdown = true;
        self.shared.wake.notify_all();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// (スロット, パス) ごとのデコーダ。使用順に並べ、上限を超えたら古いものから閉じる
#[derive(Default)]
struct Decoders(Vec<((u64, PathBuf), Box<dyn VideoSource>)>);

impl Decoders {
    fn get(&mut self, backend: &dyn MediaBackend, slot: u64, path: &Path) -> Result<&mut Box<dyn VideoSource>, MediaError> {
        let id = (slot, path.to_path_buf());
        match self.0.iter().position(|(k, _)| *k == id) {
            Some(i) => {
                let d = self.0.remove(i);
                self.0.push(d);
            }
            None => {
                let d = backend.open_video(path)?;
                self.0.push((id, d));
                if self.0.len() > MAX_DECODERS {
                    self.0.remove(0);
                }
            }
        }
        Ok(&mut self.0.last_mut().unwrap().1)
    }
}

fn notify(shared: &Shared) {
    if let Some(n) = shared.notify.lock().unwrap().as_ref() {
        n();
    }
}

fn worker_loop(backend: &dyn MediaBackend, shared: &Shared) {
    let mut decoders = Decoders::default();
    loop {
        let requests: Vec<Request> = {
            let mut st = shared.state.lock().unwrap();
            while st.pending.is_empty() && !st.shutdown {
                st = shared.wake.wait(st).unwrap();
            }
            if st.shutdown {
                return;
            }
            let reqs: Vec<_> = st.pending.drain().map(|(_, r)| r).collect();
            st.busy = reqs.iter().filter(|r| r.primary.is_some()).count();
            reqs
        };

        // 1. 表示待ちのフレームを優先して処理する
        for req in &requests {
            let Some(secs) = req.primary else { continue };
            let result = decoders.get(backend, req.slot, &req.path).and_then(|d| d.frame_at(secs));
            {
                let mut st = shared.state.lock().unwrap();
                st.busy = st.busy.saturating_sub(1);
                match result {
                    Ok(frame) => {
                        st.latest.insert(req.slot, (req.path.clone(), frame.clone()));
                        st.insert(CacheKey::new(&req.path, secs), frame);
                    }
                    Err(e) => {
                        eprintln!("{}: {e}", req.path.display());
                        st.errors.insert(req.path.clone(), e);
                    }
                }
            }
            notify(shared);
        }

        // 2. 空き時間に先読みする。新しい要求が来たら中断して 1 に戻る
        'prefetch: for req in &requests {
            for &secs in &req.prefetch {
                {
                    let st = shared.state.lock().unwrap();
                    if !st.pending.is_empty() || st.shutdown {
                        break 'prefetch;
                    }
                    if st.cache.contains_key(&CacheKey::new(&req.path, secs)) || st.errors.contains_key(&req.path) {
                        continue;
                    }
                }
                match decoders.get(backend, req.slot, &req.path).and_then(|d| d.frame_at(secs)) {
                    Ok(frame) => shared.state.lock().unwrap().insert(CacheKey::new(&req.path, secs), frame),
                    Err(_) => break,
                }
            }
        }
    }
}
