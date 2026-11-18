//! 自動保存とクラッシュからの復元。
//!
//! 未保存の変更があるとき、一定間隔で `~/.local/share/ubuntutl/autosave/<pid>.utl` に保存する。
//! 正常終了・保存・破棄のときは削除する。起動時に、もう動いていないプロセスの自動保存が
//! 残っていれば「異常終了した」とみなして復元を提案する。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use utl_core::Project;

pub const INTERVAL: Duration = Duration::from_secs(60);

fn dir() -> PathBuf {
    crate::settings::data_dir().join("autosave")
}

/// 復元候補
#[derive(Clone, Debug)]
pub struct Orphan {
    pub file: PathBuf,
    /// 元のプロジェクトファイル(未保存の新規プロジェクトなら None)
    pub original: Option<PathBuf>,
    pub modified: Option<SystemTime>,
}

impl Orphan {
    /// 自動保存ファイルと付随ファイルを削除する
    pub fn discard(&self) {
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_file(self.file.with_extension("path"));
    }
}

/// 異常終了したプロセスが残した自動保存
pub fn find_orphans() -> Vec<Orphan> {
    let Ok(entries) = std::fs::read_dir(dir()) else { return Vec::new() };
    let mut v: Vec<Orphan> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "utl"))
        .filter(|p| {
            // 同時に起動している別のウィンドウの自動保存は対象外
            let pid = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok());
            pid.is_none_or(|pid| pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists())
        })
        .map(|file| Orphan {
            original: std::fs::read_to_string(file.with_extension("path")).ok().map(|s| PathBuf::from(s.trim_end())).filter(|p| !p.as_os_str().is_empty()),
            modified: std::fs::metadata(&file).and_then(|m| m.modified()).ok(),
            file,
        })
        .collect();
    v.sort_by(|a, b| b.modified.cmp(&a.modified));
    v
}

pub struct Autosave {
    file: PathBuf,
    last: Instant,
    written: bool,
}

impl Default for Autosave {
    fn default() -> Self {
        Self { file: dir().join(format!("{}.utl", std::process::id())), last: Instant::now(), written: false }
    }
}

impl Autosave {
    /// 未保存の変更があり、前回から一定時間たっていれば保存する。保存したら true
    pub fn tick(&mut self, project: &Project, original: Option<&Path>, dirty: bool) -> Result<bool, String> {
        if !dirty || self.last.elapsed() < INTERVAL {
            return Ok(false);
        }
        self.last = Instant::now();
        self.write(project, original).map(|()| true)
    }

    pub fn write(&mut self, project: &Project, original: Option<&Path>) -> Result<(), String> {
        let d = dir();
        std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        utl_format::native::save(project, &self.file).map_err(|e| e.to_string())?;
        let path_text = original.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        std::fs::write(self.file.with_extension("path"), path_text).map_err(|e| e.to_string())?;
        self.written = true;
        Ok(())
    }

    /// 変更が保存・破棄されたら呼ぶ
    pub fn clear(&mut self) {
        self.last = Instant::now();
        if self.written {
            let _ = std::fs::remove_file(&self.file);
            let _ = std::fs::remove_file(self.file.with_extension("path"));
            self.written = false;
        }
    }
}
