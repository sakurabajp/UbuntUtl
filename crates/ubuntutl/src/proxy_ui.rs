//! プロキシの作成キューと、プレビューへの適用。
//!
//! プロキシは `~/.cache/ubuntutl/proxy` に置く。プレビュー(FrameServer)だけが使い、
//! 書き出しは常に元の素材から行う。

use eframe::egui;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use utl_core::{ObjectKind, Project, Value};
use utl_media::proxy;
use utl_media::FrameServer;

/// プロキシの有無を確かめ直す間隔(ファイルの更新・削除に追従する)
const REFRESH: Duration = Duration::from_secs(2);

struct Job {
    src: PathBuf,
    /// 進捗(0〜1000)
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    handle: JoinHandle<Result<PathBuf, String>>,
}

pub struct ProxyManager {
    pub dir: PathBuf,
    queue: VecDeque<PathBuf>,
    job: Option<Job>,
    /// このキューで作成した数・作成する総数(進捗表示用)
    done: usize,
    total: usize,
    last_refresh: Option<Instant>,
    /// プロキシを使っている素材の数(表示用)
    pub in_use: usize,
}

impl Default for ProxyManager {
    fn default() -> Self {
        Self::new(crate::settings::cache_dir().join("proxy"))
    }
}

/// プロジェクトで使われている動画ファイル
pub fn video_paths<'a>(objects: impl IntoIterator<Item = &'a utl_core::TimelineObject>) -> BTreeSet<PathBuf> {
    objects
        .into_iter()
        .filter(|o| o.kind() == ObjectKind::Video)
        .filter_map(|o| match o.source().and_then(|f| f.get("file")) {
            Some(Value::Path(p)) if !p.is_empty() => Some(PathBuf::from(p)),
            _ => None,
        })
        .collect()
}

/// 全シーン(シーンオブジェクトで使われるものを含む)の動画ファイル
pub fn all_video_paths(project: &Project) -> BTreeSet<PathBuf> {
    video_paths(project.views().flat_map(|v| v.objects.iter()))
}

impl ProxyManager {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, queue: VecDeque::new(), job: None, done: 0, total: 0, last_refresh: None, in_use: 0 }
    }

    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    pub fn has_proxy(&self, src: &Path) -> bool {
        proxy::find_proxy(&self.dir, src).is_some()
    }

    /// 作成キューに加える(作成済み・キューにあるものは除く)。加えた数を返す
    pub fn enqueue(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut n = 0;
        for p in paths {
            let running = self.job.as_ref().is_some_and(|j| j.src == p);
            if running || self.queue.contains(&p) || self.has_proxy(&p) || !p.is_file() {
                continue;
            }
            self.queue.push_back(p);
            n += 1;
        }
        if self.job.is_none() && self.queue.is_empty() {
            self.done = 0;
            self.total = 0;
        }
        self.total += n;
        n
    }

    pub fn cancel_all(&mut self) {
        self.queue.clear();
        if let Some(j) = &self.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// 進捗の表示文字列と割合(作成中のみ)
    pub fn progress(&self) -> Option<(String, f32)> {
        let j = self.job.as_ref()?;
        let name = j.src.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let ratio = j.progress.load(Ordering::Relaxed) as f32 / 1000.0;
        Some((format!("プロキシ作成中 {}/{}: {name}", self.done + 1, self.total.max(1)), ratio))
    }

    /// キャッシュ内のプロキシの合計サイズ(バイト)
    pub fn cache_bytes(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
            .unwrap_or(0)
    }

    /// 作成済みのプロキシをすべて削除する(作成中のものは中止する)
    pub fn clear_cache(&mut self, media: &FrameServer, project: &Project) -> std::io::Result<()> {
        self.cancel_all();
        for p in all_video_paths(project) {
            media.set_proxy(&p, None);
        }
        self.in_use = 0;
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    // 作成中の一時ファイル(.part)は、作成スレッドが中止時に消す
                    if e.path().extension().is_some_and(|x| x == "mp4") {
                        std::fs::remove_file(e.path())?;
                    }
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 毎フレーム呼ぶ。作成の完了・次の開始と、プレビューへの適用を行う。状態表示用のメッセージを返す
    pub fn tick(&mut self, ctx: &egui::Context, project: &Project, media: &FrameServer, enabled: bool, height: u32) -> Option<String> {
        let mut message = None;
        if self.job.as_ref().is_some_and(|j| j.handle.is_finished()) {
            let j = self.job.take().unwrap();
            self.done += 1;
            match j.handle.join() {
                Ok(Ok(_)) => {
                    // すぐに反映させる
                    self.last_refresh = None;
                    if self.queue.is_empty() {
                        message = Some(format!("プロキシを作成しました({} 個)", self.done));
                    }
                }
                Ok(Err(e)) if j.cancel.load(Ordering::Relaxed) => {
                    let _ = e;
                    message = Some("プロキシの作成を中止しました".into());
                }
                Ok(Err(e)) => message = Some(format!("プロキシを作成できませんでした: {}: {e}", j.src.display())),
                Err(_) => message = Some("プロキシの作成中にエラーが発生しました".into()),
            }
        }
        if self.job.is_none()
            && let Some(src) = self.queue.pop_front()
        {
            self.job = Some(self.start(src, height));
        }
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if self.queue.is_empty() {
            self.done = 0;
            self.total = 0;
        }

        if self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH) {
            self.last_refresh = Some(Instant::now());
            self.in_use = 0;
            for src in all_video_paths(project) {
                let p = if enabled { proxy::find_proxy(&self.dir, &src) } else { None };
                self.in_use += usize::from(p.is_some());
                media.set_proxy(&src, p);
            }
        }
        message
    }

    fn start(&self, src: PathBuf, height: u32) -> Job {
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let dst = proxy::proxy_file_name(&src).map(|n| self.dir.join(n));
        let handle = {
            let (src, progress, cancel) = (src.clone(), progress.clone(), cancel.clone());
            std::thread::Builder::new()
                .name("utl-proxy".into())
                .spawn(move || {
                    let dst = dst.ok_or_else(|| "ファイルが見つかりません".to_string())?;
                    proxy::create_proxy(&src, &dst, height, &mut |r| {
                        progress.store((r * 1000.0) as u32, Ordering::Relaxed);
                        !cancel.load(Ordering::Relaxed)
                    })
                    .map_err(|e| e.to_string())?;
                    Ok(dst)
                })
                .expect("プロキシ作成スレッドの起動")
        };
        Job { src, progress, cancel, handle }
    }
}

impl Drop for ProxyManager {
    fn drop(&mut self) {
        // 終了時は作成中のものを中止し、一時ファイルを片付けさせる
        self.cancel_all();
        if let Some(j) = self.job.take() {
            let _ = j.handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{ProjectSettings, TimelineObject};

    #[test]
    fn queue_creates_and_applies() {
        let dir = std::env::temp_dir().join(format!("utl-proxy-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=1", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        let mut project = Project::new(ProjectSettings::default());
        let mut o = TimelineObject::new(ObjectKind::Video, 0, 0, 29);
        o.source_mut().unwrap().set("file", Value::Path(src.to_string_lossy().into_owned()));
        project.add(o);

        let media = FrameServer::new(utl_media::default_backend());
        let ctx = egui::Context::default();
        let mut m = ProxyManager::new(dir.join("proxy"));
        assert_eq!(m.enqueue(video_paths(project.objects())), 1);
        // 二重には積まない
        assert_eq!(m.enqueue(video_paths(project.objects())), 0);

        let t0 = Instant::now();
        let mut last = None;
        while m.is_running() || last.is_none() {
            if let Some(msg) = m.tick(&ctx, &project, &media, true, 120) {
                last = Some(msg);
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "終わらない");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(last.unwrap().contains("作成しました"));
        assert!(m.has_proxy(&src) && media.proxied(&src) && m.in_use == 1);
        assert_eq!(utl_media::default_backend().probe(&proxy::find_proxy(&m.dir, &src).unwrap()).unwrap().height, 120);

        // 使わない設定にすると外れる
        m.last_refresh = None;
        m.tick(&ctx, &project, &media, false, 120);
        assert!(!media.proxied(&src) && m.in_use == 0);

        // 削除
        assert!(m.cache_bytes() > 0);
        m.clear_cache(&media, &project).unwrap();
        assert!(!m.has_proxy(&src) && m.cache_bytes() == 0);
        assert_eq!(m.enqueue(video_paths(project.objects())), 1);
        m.cancel_all();
        drop(m);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
