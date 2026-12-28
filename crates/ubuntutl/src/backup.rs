//! 世代バックアップ。
//!
//! 編集中のプロジェクトを、設定した間隔で `~/.local/share/ubuntutl/backup/<プロジェクト>/<日時>.utl` に残す。
//! 上書き保存で前の版が失われるときは、その直前にも `<日時>-saved.utl` として残す。
//! 自動保存([`crate::autosave`])と違い、保存や終了では消さず、設定した世代数を超えた古いものだけを消す。

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use utl_core::Project;

/// 元のプロジェクトのパスを書いておくファイル
const ORIGIN: &str = "origin.path";
/// 上書き保存の直前に残した版の印
const SAVED: &str = "-saved";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupSettings {
    pub enabled: bool,
    /// プロジェクトごとに残す世代数
    pub generations: usize,
    /// 残す間隔(秒)
    pub interval_secs: u64,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self { enabled: true, generations: 20, interval_secs: 300 }
    }
}

impl BackupSettings {
    pub const GENERATIONS: std::ops::RangeInclusive<usize> = 1..=999;
    pub const INTERVAL_SECS: std::ops::RangeInclusive<u64> = 10..=86_400;

    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_secs)
    }
}

/// バックアップの 1 世代
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub file: PathBuf,
    /// 残した日時(表示用)
    pub when: String,
    /// 上書き保存の直前の版か
    pub before_save: bool,
}

/// 1 つのプロジェクトのバックアップ
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectBackups {
    pub dir: PathBuf,
    /// 元のプロジェクト(一度も保存していなければ None)
    pub origin: Option<PathBuf>,
    /// 新しい順
    pub entries: Vec<Entry>,
}

pub struct Backup {
    root: PathBuf,
    last: Instant,
    /// 開いてから保存した先。まだなら、次の上書きで失われるのは前回の作業の版
    saved: Option<PathBuf>,
}

impl Default for Backup {
    fn default() -> Self {
        Self::new(root_dir())
    }
}

pub fn root_dir() -> PathBuf {
    crate::settings::data_dir().join("backup")
}

impl Backup {
    fn new(root: PathBuf) -> Self {
        Self { root, last: Instant::now(), saved: None }
    }

    /// 別のプロジェクトを開いたときに呼ぶ
    pub fn reset(&mut self) {
        self.last = Instant::now();
        self.saved = None;
    }

    /// 前回から間隔が過ぎていれば残す(未保存の変更があるときに呼ぶ)。残したら true
    pub fn tick(&mut self, project: &Project, origin: Option<&Path>, s: &BackupSettings) -> io::Result<bool> {
        if !s.enabled || self.last.elapsed() < s.interval() {
            return Ok(false);
        }
        self.last = Instant::now();
        store(&self.root, origin, utl_format::native::to_string(project).as_bytes(), false, s.generations)
    }

    /// `path` へ保存する直前に呼び、上書きで失われる版を残す。
    ///
    /// こまめに保存しても世代を使い切らないよう、開いてから 2 回目以降の保存では、間隔が過ぎているときだけ残す。
    pub fn before_save(&mut self, path: &Path, s: &BackupSettings) -> io::Result<bool> {
        let first = self.saved.as_deref() != Some(path);
        if !s.enabled || !(first || self.last.elapsed() >= s.interval()) {
            return Ok(false);
        }
        let old = match std::fs::read(path) {
            Ok(old) => old,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        self.last = Instant::now();
        store(&self.root, Some(path), &old, true, s.generations)
    }

    /// 保存できたときに呼ぶ
    pub fn saved(&mut self, path: &Path) {
        self.saved = Some(path.to_path_buf());
    }
}

/// プロジェクトごとのフォルダ名。同じ名前の別のファイルと混ざらないよう、パスのハッシュを付ける
fn project_dir(root: &Path, origin: Option<&Path>) -> PathBuf {
    let Some(origin) = origin else { return root.join("untitled") };
    // FNV-1a(標準のハッシュは Rust の版で変わりうるので使わない)
    let hash = origin.as_os_str().as_encoded_bytes().iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    // ファイル名の長さの上限(255 バイト)を超えないように切り詰める
    let stem: String = origin.file_stem().unwrap_or_default().to_string_lossy().chars().take(40).collect();
    root.join(format!("{stem}-{hash:016x}"))
}

fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_path_buf())
}

/// 1 世代残し、古いものを消す。いちばん新しい世代と同じ内容なら何もしない
fn store(root: &Path, origin: Option<&Path>, content: &[u8], before_save: bool, keep: usize) -> io::Result<bool> {
    let origin = origin.map(absolute);
    let dir = project_dir(root, origin.as_deref());
    if let Some(newest) = entries(&dir).first()
        && std::fs::read(&newest.file).is_ok_and(|c| c == content)
    {
        return Ok(false);
    }
    std::fs::create_dir_all(&dir)?;
    if let Some(o) = &origin {
        std::fs::write(dir.join(ORIGIN), o.to_string_lossy().as_bytes())?;
    }
    let stamp = local_stamp();
    let suffix = if before_save { SAVED } else { "" };
    // 同じ秒に 2 つ以上残すときは番号を付ける(消した世代の番号を使い回すと順番が狂うので、最大の次にする)
    let n = entries(&dir).iter().filter_map(|e| parse_name(e.file.file_name()?.to_str()?)).filter(|(k, _)| k.0 == stamp).map(|(k, _)| k.1).max().unwrap_or(0) + 1;
    let number = if n == 1 { String::new() } else { format!("_{n}") };
    let file = dir.join(format!("{stamp}{number}{suffix}.utl"));
    // 書き込み途中で落ちても壊れた世代を残さない
    let tmp = dir.join(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &file)?;
    // 時計が戻っていても、いま残した世代は消さない
    for old in entries(&dir).iter().filter(|e| e.file != file).skip(keep.max(1) - 1) {
        std::fs::remove_file(&old.file)?;
    }
    Ok(true)
}

/// フォルダの中の世代(新しい順)。自分が付けた形の名前だけを対象にする
fn entries(dir: &Path) -> Vec<Entry> {
    let Ok(files) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<((String, u32, bool), Entry)> = files
        .flatten()
        .filter_map(|f| {
            let file = f.path();
            let (key, when) = parse_name(file.file_name()?.to_str()?)?;
            let before_save = key.2;
            Some((key, Entry { file, when, before_save }))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|(_, e)| e).collect()
}

/// `20261228-234210[_2][-saved].utl` を、並べ替えのキーと表示用の日時にする
fn parse_name(name: &str) -> Option<((String, u32, bool), String)> {
    let stem = name.strip_suffix(".utl")?;
    let (stem, before_save) = stem.strip_suffix(SAVED).map_or((stem, false), |s| (s, true));
    let (stamp, n) = match stem.split_once('_') {
        Some((s, n)) => (s, n.parse().ok()?),
        None => (stem, 1),
    };
    let (d, t) = stamp.split_once('-')?;
    let digits = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(d, 8) || !digits(t, 6) {
        return None;
    }
    let when = format!("{}/{}/{} {}:{}:{}", &d[..4], &d[4..6], &d[6..], &t[..2], &t[2..4], &t[4..]);
    Some(((stamp.to_string(), n, before_save), when))
}

/// 現在の日時(現地時間)を `20261228-234210` の形にする
fn local_stamp() -> String {
    // SAFETY: time と localtime_r には、有効な変数へのポインタだけを渡している。tm は全て 0 で有効な値
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// 残っている全てのバックアップ(最後に残したのが新しいプロジェクトから)
pub fn list(root: &Path) -> Vec<ProjectBackups> {
    let Ok(dirs) = std::fs::read_dir(root) else { return Vec::new() };
    let mut v: Vec<ProjectBackups> = dirs
        .flatten()
        .map(|d| d.path())
        .map(|dir| ProjectBackups { origin: origin_of(&dir), entries: entries(&dir), dir })
        .filter(|p| !p.entries.is_empty())
        .collect();
    v.sort_by(|a, b| b.entries[0].when.cmp(&a.entries[0].when).then_with(|| a.dir.cmp(&b.dir)));
    v
}

fn origin_of(dir: &Path) -> Option<PathBuf> {
    std::fs::read_to_string(dir.join(ORIGIN)).ok().filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// バックアップのファイルから、元のプロジェクトのパスを調べる
pub fn origin_of_file(file: &Path) -> Option<PathBuf> {
    origin_of(file.parent()?)
}

/// `path` のプロジェクトのバックアップか
pub fn is_same_project(backups: &ProjectBackups, path: Option<&Path>) -> bool {
    backups.origin == path.map(absolute)
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::ProjectSettings;

    /// テストごとの空のフォルダ(終わったら消す)
    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("ubuntutl-backup-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn contents(p: &ProjectBackups) -> Vec<String> {
        p.entries.iter().map(|e| std::fs::read_to_string(&e.file).unwrap()).collect()
    }

    #[test]
    fn keeps_newest_generations() {
        let d = Dir::new("prune");
        let root = d.0.join("backup");
        let (a, b) = (d.0.join("x/作品.utl"), d.0.join("y/作品.utl"));
        for i in 0..12 {
            assert!(store(&root, Some(&a), format!("a{i}").as_bytes(), false, 11).unwrap());
        }
        store(&root, Some(&b), b"b", false, 1).unwrap();
        store(&root, None, b"new", false, 1).unwrap();
        // 自分が作ったのではないファイルは、数にも入れず消しもしない
        let dir = project_dir(&root, Some(&a));
        std::fs::write(dir.join("memo.utl"), "memo").unwrap();
        store(&root, Some(&a), b"a12", false, 3).unwrap();

        let all = list(&root);
        assert_eq!(all.len(), 3);
        // 同じ名前でも、場所が違えば別のプロジェクト
        let pa = all.iter().find(|p| is_same_project(p, Some(&a))).unwrap();
        assert_eq!(contents(pa), ["a12", "a11", "a10"]);
        assert_eq!(origin_of_file(&pa.entries[0].file), Some(a));
        assert!(dir.join("memo.utl").exists());
        assert_eq!(contents(all.iter().find(|p| is_same_project(p, Some(&b))).unwrap()), ["b"]);
        assert_eq!(contents(all.iter().find(|p| is_same_project(p, None)).unwrap()), ["new"]);
    }

    #[test]
    fn interval_and_unchanged() {
        let d = Dir::new("tick");
        let mut b = Backup::new(d.0.join("backup"));
        let mut p = Project::new(ProjectSettings::default());
        let wait = BackupSettings { interval_secs: 3600, ..Default::default() };
        let now = BackupSettings { interval_secs: 0, ..Default::default() };
        assert!(!b.tick(&p, None, &wait).unwrap());
        assert!(!b.tick(&p, None, &BackupSettings { enabled: false, ..now }).unwrap());
        assert!(b.tick(&p, None, &now).unwrap());
        // 変わっていなければ残さない
        assert!(!b.tick(&p, None, &now).unwrap());
        p.settings.width += 2;
        assert!(b.tick(&p, None, &now).unwrap());
        let all = list(&b.root);
        assert_eq!(all[0].entries.len(), 2);
        assert_eq!(utl_format::native::load(&all[0].entries[0].file).unwrap().project.settings.width, p.settings.width);
    }

    #[test]
    fn keeps_version_lost_by_overwriting() {
        let d = Dir::new("save");
        let mut b = Backup::new(d.0.join("backup"));
        let s = BackupSettings { interval_secs: 3600, ..Default::default() };
        let path = d.0.join("a.utl");
        // 新しいファイルなら、失われる版は無い
        assert!(!b.before_save(&path, &s).unwrap());
        std::fs::write(&path, "昨日の版").unwrap();
        b.reset();
        assert!(b.before_save(&path, &s).unwrap());
        std::fs::write(&path, "1").unwrap();
        b.saved(&path);
        // 続けて保存しても、間隔が過ぎるまでは世代を使わない
        assert!(!b.before_save(&path, &s).unwrap());
        assert!(b.before_save(&path, &BackupSettings { interval_secs: 0, ..s }).unwrap());
        let all = list(&b.root);
        assert_eq!(contents(&all[0]), ["1", "昨日の版"]);
        assert!(all[0].entries.iter().all(|e| e.before_save));
    }

    #[test]
    fn names() {
        assert_eq!(parse_name("20261228-234210.utl").unwrap().1, "2026/12/28 23:42:10");
        assert!(parse_name("20261228-234210_2-saved.utl").unwrap().0.2);
        for bad in ["a.utl", "20261228-23421.utl", "20261228-234210_x.utl", "20261228-234210.tmp", "あ-い.utl"] {
            assert!(parse_name(bad).is_none(), "{bad}");
        }
        assert!(parse_name(&format!("{}.utl", local_stamp())).is_some());
    }
}
