//! バックグラウンドでデコードしてフレームを供給するサーバ。
//!
//! UI スレッドは [`FrameServer::get`] を毎フレーム呼ぶだけでよい。
//! キャッシュに無いフレームはワーカーに要求し、届くまでは同じスロットの直前のフレームを返す
//! (再生中に UI が止まらない)。届いたら `Notify` で再描画を促す。
//!
//! ワーカーは複数あり、別々のスロット(= オブジェクト)の要求を並列に処理する。
//! 同じスロットの要求は、デコーダの状態を共有するため同時には処理しない。
//!
//! [`FrameServer::set_proxy`] でプロキシ(縮小版の素材)を登録すると、そのファイルの代わりに
//! プロキシからデコードする。返すフレームの `display` は元素材の大きさになる。

use crate::{MediaBackend, MediaError, MediaInfo, VideoFrame, VideoSource};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// フレームキャッシュの上限(バイト)。1080p RGBA は 1 枚約 8MB
const CACHE_BYTES: usize = 512 * 1024 * 1024;
/// 同時に開いておくデコーダ数の上限
const MAX_DECODERS: usize = 16;

/// ワーカースレッド数。各デコーダも内部でスレッドを使うので控えめにする
fn worker_count() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 4))
}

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
    /// いずれかのワーカーが処理中のスロット
    active: HashSet<u64>,
    /// 処理中の表示待ち要求の数
    busy: usize,
    /// 要求を待っているワーカーの数
    idle_workers: usize,
    errors: HashMap<PathBuf, MediaError>,
    infos: HashMap<PathBuf, Result<MediaInfo, MediaError>>,
    /// 元ファイル → プロキシ
    proxies: HashMap<PathBuf, PathBuf>,
    /// 表示に影響する変化(フレームの到着・エラー・プロキシの切り替え)のたびに増える
    generation: u64,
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

    /// 処理できる要求(処理中でないスロット)。表示待ちを優先する
    fn take_runnable(&mut self) -> Option<Request> {
        let slot = self
            .pending
            .values()
            .filter(|r| !self.active.contains(&r.slot))
            .max_by_key(|r| r.primary.is_some())
            .map(|r| r.slot)?;
        self.pending.remove(&slot)
    }

    /// 他のワーカーが手一杯で、表示待ちの要求が待たされているか
    fn primary_starved(&self) -> bool {
        self.idle_workers == 0 && self.pending.values().any(|r| r.primary.is_some() && !self.active.contains(&r.slot))
    }

    fn forget_path(&mut self, path: &Path) {
        let keys: Vec<CacheKey> = self.cache.keys().filter(|k| k.path == path).cloned().collect();
        for k in keys {
            if let Some(f) = self.cache.remove(&k) {
                self.bytes -= f.byte_size();
            }
        }
        self.order.retain(|k| k.path != path);
    }
}

/// 開いているデコーダ。キーは (スロット, 実際に開いたファイル)。使用順に並べ、上限を超えたら古いものから閉じる
#[derive(Default)]
struct Decoders(Vec<((u64, PathBuf), Box<dyn VideoSource>)>);

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    decoders: Mutex<Decoders>,
    notify: Mutex<Option<Notify>>,
}

pub struct FrameServer {
    backend: Arc<dyn MediaBackend>,
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl FrameServer {
    pub fn new(backend: Arc<dyn MediaBackend>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
            decoders: Mutex::default(),
            notify: Mutex::new(None),
        });
        let workers = (0..worker_count())
            .map(|i| {
                let shared = shared.clone();
                let backend = backend.clone();
                std::thread::Builder::new()
                    .name(format!("utl-decode-{i}"))
                    .spawn(move || worker_loop(&*backend, &shared))
                    .expect("デコードスレッドの起動")
            })
            .collect();
        Self { backend, shared, workers }
    }

    /// フレームが届いたときに呼ぶコールバック(UI の再描画要求など)
    pub fn set_notify(&self, notify: Notify) {
        *self.shared.notify.lock().unwrap() = Some(notify);
    }

    /// メディア情報(結果はキャッシュされる)。プロキシを登録していても元ファイルの情報を返す
    pub fn probe(&self, path: &Path) -> Result<MediaInfo, MediaError> {
        probe_cached(&*self.backend, &self.shared, path)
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
            self.shared.wake.notify_all();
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

    /// 表示に影響する変化があるたびに増える値(再描画が必要かの判定用)
    pub fn generation(&self) -> u64 {
        self.shared.state.lock().unwrap().generation
    }

    /// エラー記録を消して再試行できるようにする(ファイルを差し替えたとき用)
    pub fn clear_errors(&self) {
        let mut st = self.shared.state.lock().unwrap();
        st.errors.clear();
        st.infos.retain(|_, r| r.is_ok());
        st.generation += 1;
    }

    /// `path` の代わりにデコードするプロキシを登録する(None で解除)。
    /// 切り替えたファイルのキャッシュは捨てる
    pub fn set_proxy(&self, path: &Path, proxy: Option<PathBuf>) {
        let mut st = self.shared.state.lock().unwrap();
        let changed = match proxy {
            Some(p) => st.proxies.insert(path.to_path_buf(), p.clone()).as_ref() != Some(&p),
            None => st.proxies.remove(path).is_some(),
        };
        if changed {
            st.forget_path(path);
            st.errors.remove(path);
            st.generation += 1;
        }
    }

    /// プロキシを使っているファイル
    pub fn proxied(&self, path: &Path) -> bool {
        self.shared.state.lock().unwrap().proxies.contains_key(path)
    }
}

impl Drop for FrameServer {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().shutdown = true;
        self.shared.wake.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn probe_cached(backend: &dyn MediaBackend, shared: &Shared, path: &Path) -> Result<MediaInfo, MediaError> {
    if let Some(r) = shared.state.lock().unwrap().infos.get(path) {
        return r.clone();
    }
    let r = backend.probe(path);
    shared.state.lock().unwrap().infos.insert(path.to_path_buf(), r.clone());
    r
}

fn notify(shared: &Shared) {
    if let Some(n) = shared.notify.lock().unwrap().as_ref() {
        n();
    }
}

/// 1 つの要求を処理する間だけ、デコーダを共有の置き場から借りる
struct Lease<'a> {
    backend: &'a dyn MediaBackend,
    shared: &'a Shared,
    slot: u64,
    /// 元ファイル
    path: PathBuf,
    /// 実際に開くファイル(プロキシ)と、元の大きさ
    proxy: Option<(PathBuf, (u32, u32))>,
    decoder: Option<Box<dyn VideoSource>>,
}

impl<'a> Lease<'a> {
    fn new(backend: &'a dyn MediaBackend, shared: &'a Shared, slot: u64, path: &Path) -> Self {
        let proxy = shared.state.lock().unwrap().proxies.get(path).cloned();
        // プロキシから読んだフレームは、元素材の大きさで描かせる
        let proxy = proxy.and_then(|p| {
            let info = probe_cached(backend, shared, path).ok()?;
            Some((p, (info.width, info.height)))
        });
        Self { backend, shared, slot, path: path.to_path_buf(), proxy, decoder: None }
    }

    fn source_path(&self) -> PathBuf {
        self.proxy.as_ref().map_or_else(|| self.path.clone(), |(p, _)| p.clone())
    }

    fn frame_at(&mut self, secs: f64) -> Result<VideoFrame, MediaError> {
        if self.decoder.is_none() {
            let key = (self.slot, self.source_path());
            let found = {
                let mut d = self.shared.decoders.lock().unwrap();
                d.0.iter().position(|(k, _)| *k == key).map(|i| d.0.remove(i).1)
            };
            self.decoder = Some(match found {
                Some(d) => d,
                None => self.backend.open_video(&key.1)?,
            });
        }
        let mut frame = self.decoder.as_mut().unwrap().frame_at(secs)?;
        if let Some((_, size)) = self.proxy
            && size.0 > 0
            && size.1 > 0
        {
            frame.display = size;
        }
        Ok(frame)
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Some(d) = self.decoder.take() {
            let mut decoders = self.shared.decoders.lock().unwrap();
            decoders.0.push(((self.slot, self.source_path()), d));
            if decoders.0.len() > MAX_DECODERS {
                decoders.0.remove(0);
            }
        }
    }
}

fn worker_loop(backend: &dyn MediaBackend, shared: &Shared) {
    loop {
        let req = {
            let mut st = shared.state.lock().unwrap();
            loop {
                if st.shutdown {
                    return;
                }
                if let Some(r) = st.take_runnable() {
                    // 取り出しと同じロックの中で処理中にする(is_idle が一瞬 true にならないように)
                    st.active.insert(r.slot);
                    if r.primary.is_some() {
                        st.busy += 1;
                    }
                    break r;
                }
                st.idle_workers += 1;
                st = shared.wake.wait(st).unwrap();
                st.idle_workers -= 1;
            }
        };
        process(backend, shared, &req);
        let mut st = shared.state.lock().unwrap();
        st.active.remove(&req.slot);
        // 処理中に同じスロットの要求が来ていれば、他のワーカーも拾えるように起こす
        if st.pending.contains_key(&req.slot) {
            shared.wake.notify_all();
        }
    }
}

fn process(backend: &dyn MediaBackend, shared: &Shared, req: &Request) {
    let mut lease = Lease::new(backend, shared, req.slot, &req.path);

    // 1. 表示待ちのフレーム(待っている間に他の要求でデコード済みになっていれば何もしない)
    let primary = req.primary.filter(|&secs| {
        let mut st = shared.state.lock().unwrap();
        let done = st.cache.contains_key(&CacheKey::new(&req.path, secs));
        if done {
            st.busy = st.busy.saturating_sub(1);
        }
        !done
    });
    if let Some(secs) = primary {
        let result = lease.frame_at(secs);
        {
            let mut st = shared.state.lock().unwrap();
            st.busy = st.busy.saturating_sub(1);
            st.generation += 1;
            match result {
                Ok(frame) => {
                    st.latest.insert(req.slot, (req.path.clone(), frame.clone()));
                    st.insert(CacheKey::new(&req.path, secs), frame);
                }
                Err(e) => {
                    eprintln!("{}: {e}", lease.source_path().display());
                    st.errors.insert(req.path.clone(), e);
                }
            }
        }
        notify(shared);
    }

    // 2. 先読み。同じスロットに新しい要求が来たか、表示待ちが待たされていたら中断する
    for &secs in &req.prefetch {
        {
            let st = shared.state.lock().unwrap();
            if st.shutdown || st.pending.contains_key(&req.slot) || st.primary_starved() {
                return;
            }
            if st.cache.contains_key(&CacheKey::new(&req.path, secs)) || st.errors.contains_key(&req.path) {
                continue;
            }
        }
        match lease.frame_at(secs) {
            Ok(frame) => shared.state.lock().unwrap().insert(CacheKey::new(&req.path, secs), frame),
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// ファイル名に含まれる数字を幅とし、デコードに 100ms かかる偽のバックエンド
    struct Slow;

    fn width_of(path: &Path) -> u32 {
        path.to_string_lossy().chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(1)
    }

    struct SlowSource(u32);
    impl VideoSource for SlowSource {
        fn frame_at(&mut self, secs: f64) -> Result<VideoFrame, MediaError> {
            std::thread::sleep(Duration::from_millis(100));
            Ok(VideoFrame::new(self.0, 2, secs, vec![0; (self.0 * 2 * 4) as usize]))
        }
    }

    impl MediaBackend for Slow {
        fn probe(&self, path: &Path) -> Result<MediaInfo, MediaError> {
            let w = width_of(path);
            Ok(MediaInfo { width: w, height: 2, frame_rate: None, duration_secs: Some(10.0), has_video: true, has_audio: false })
        }
        fn open_video(&self, path: &Path) -> Result<Box<dyn VideoSource>, MediaError> {
            Ok(Box::new(SlowSource(width_of(path))))
        }
        fn decode_audio(&self, _: &Path, _: u32, _: &mut dyn FnMut(&[f32]) -> bool) -> Result<(), MediaError> {
            Err(MediaError::Unsupported)
        }
    }

    fn wait_for(server: &FrameServer, slot: u64, path: &Path, secs: f64) -> VideoFrame {
        wait_until(server, slot, path, secs, |_| true)
    }

    fn wait_until(server: &FrameServer, slot: u64, path: &Path, secs: f64, ok: impl Fn(&VideoFrame) -> bool) -> VideoFrame {
        let t0 = Instant::now();
        loop {
            if let Some(f) = server.get(slot, path, secs)
                && f.time == secs
                && ok(&f)
            {
                return f;
            }
            assert!(t0.elapsed() < Duration::from_secs(5), "タイムアウト");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn slots_decode_in_parallel() {
        let server = FrameServer::new(Arc::new(Slow));
        if worker_count() < 2 {
            return;
        }
        let t0 = Instant::now();
        for slot in 0..2 {
            server.get(slot, Path::new("a8"), 1.0);
        }
        for slot in 0..2 {
            wait_for(&server, slot, Path::new("a8"), 1.0);
        }
        // 別スロットでも同じファイル・同じ時刻はキャッシュを共有するので、パスを変えてもう一度
        let t1 = Instant::now();
        server.get(10, Path::new("b8"), 2.0);
        server.get(11, Path::new("c8"), 2.0);
        wait_for(&server, 10, Path::new("b8"), 2.0);
        wait_for(&server, 11, Path::new("c8"), 2.0);
        assert!(t1.elapsed() < Duration::from_millis(190), "並列に処理されていない: {:?}", t1.elapsed());
        assert!(t0.elapsed() < Duration::from_secs(2));
        // 待っている間に重ねて出た要求は、デコード済みなので素通りする
        std::thread::sleep(Duration::from_millis(50));
        assert!(server.is_idle());
    }

    #[test]
    fn proxy_frames_keep_original_size() {
        let server = FrameServer::new(Arc::new(Slow));
        let src = Path::new("src40");
        let f = wait_for(&server, 1, src, 0.5);
        assert_eq!((f.width, f.display), (40, (40, 2)));
        let g0 = server.generation();

        // プロキシ(幅 10)に切り替えると、キャッシュを捨ててプロキシから読み、元の大きさで描かせる
        server.set_proxy(src, Some(PathBuf::from("proxy10")));
        assert!(server.generation() > g0);
        assert!(server.proxied(src));
        assert!(server.peek(src, 0.5).is_none());
        // 届くまでは直前のフレーム(元素材)で代用され、やがてプロキシのフレームになる
        let f = wait_until(&server, 1, src, 0.5, |f| f.width == 10);
        assert_eq!(f.display, (40, 2));

        server.set_proxy(src, None);
        wait_until(&server, 1, src, 0.5, |f| f.width == 40);
    }
}
