//! 素材ファイルの管理: 見つからない素材の再指定と、素材の収集。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use utl_core::Project;

/// フォルダを探すときの深さ・ファイル数の上限(ホームフォルダ全体などを指定されても止まらないように)
const MAX_DEPTH: usize = 8;
const MAX_ENTRIES: usize = 200_000;

/// 全シーンの素材のうち、ファイルが見つからないもの
pub fn missing(project: &Project) -> Vec<String> {
    project.media_paths().into_iter().filter(|p| !Path::new(p).exists()).collect()
}

/// `dir` 以下から、ファイル名が `names` のいずれかに一致するファイルを探す(最初に見つかったもの)
fn search(dir: &Path, names: &[String]) -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES || found.len() == names.len() {
                return found;
            }
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                // 隠しフォルダ(.cache など)は探さない
                if depth < MAX_DEPTH && !e.file_name().to_string_lossy().starts_with('.') {
                    stack.push((path, depth + 1));
                }
            } else if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned())
                && names.contains(&name)
            {
                found.entry(name).or_insert(path);
            }
        }
    }
    found
}

fn file_name(p: &str) -> String {
    p.rsplit(['/', '\\']).next().unwrap_or(p).to_string()
}

/// 見つからない素材を `dir` 以下から同じファイル名で探して置き換える。(置き換えた素材数, まだ見つからない素材)
pub fn relink(project: &mut Project, dir: &Path) -> (usize, Vec<String>) {
    let lost = missing(project);
    let mut names: Vec<String> = lost.iter().map(|p| file_name(p)).collect();
    names.sort();
    names.dedup();
    let found = search(dir, &names);
    let mut fixed = 0;
    let mut still = Vec::new();
    for p in lost {
        match found.get(&file_name(&p)) {
            Some(new) => {
                project.replace_media_path(&p, &new.to_string_lossy());
                fixed += 1;
            }
            None => still.push(p),
        }
    }
    (fixed, still)
}

/// 全シーンの素材を `dest` にコピーし、プロジェクト内のパスをコピー先に書き換える。
/// 同じ名前の別ファイルは「名前 (2).拡張子」のようにずらす。(コピーした数, 見つからなかった素材)
pub fn collect(project: &mut Project, dest: &Path) -> Result<(usize, Vec<String>), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut copied = 0;
    let mut lost = Vec::new();
    let mut used: HashMap<String, PathBuf> = HashMap::new();
    for src in project.media_paths() {
        let from = Path::new(&src);
        if !from.is_file() {
            lost.push(src);
            continue;
        }
        let name = file_name(&src);
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) => (s.to_string(), format!(".{e}")),
            None => (name.clone(), String::new()),
        };
        let mut candidate = name.clone();
        let mut k = 2;
        while used.get(&candidate).is_some_and(|p| p != from) {
            candidate = format!("{stem} ({k}){ext}");
            k += 1;
        }
        let to = dest.join(&candidate);
        if from != to {
            std::fs::copy(from, &to).map_err(|e| format!("{} → {}: {e}", from.display(), to.display()))?;
            copied += 1;
        }
        used.insert(candidate, from.to_path_buf());
        project.replace_media_path(&src, &to.to_string_lossy());
    }
    Ok((copied, lost))
}

#[cfg(test)]
mod tests {
    use super::*;
    use utl_core::{ObjectKind, ProjectSettings, TimelineObject, Value};

    fn obj(p: &mut Project, kind: ObjectKind, layer: u32, path: &str) {
        let mut o = TimelineObject::new(kind, layer, 0, 9);
        o.source_mut().unwrap().set("file", Value::Path(path.into()));
        p.add(o);
    }

    #[test]
    fn relink_and_collect() {
        let root = std::env::temp_dir().join(format!("utl-media-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let moved = root.join("moved/sub");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(moved.join("a.png"), b"A").unwrap();
        std::fs::write(root.join("other/a.png"), b"A2").unwrap();
        std::fs::write(moved.join("b.wav"), b"B").unwrap();

        let mut p = Project::new(ProjectSettings::default());
        obj(&mut p, ObjectKind::Image, 0, "/nowhere/a.png");
        obj(&mut p, ObjectKind::Audio, 1, "/nowhere/b.wav");
        obj(&mut p, ObjectKind::Video, 2, "/nowhere/c.mp4");
        assert_eq!(missing(&p).len(), 3);

        let (fixed, still) = relink(&mut p, &root.join("moved"));
        assert_eq!((fixed, still), (2, vec!["/nowhere/c.mp4".to_string()]));
        assert!(p.media_paths().contains(&moved.join("a.png").to_string_lossy().into_owned()));

        // 同じ名前の別ファイルは名前をずらしてコピーする
        obj(&mut p, ObjectKind::Image, 3, &root.join("other/a.png").to_string_lossy());
        let dest = root.join("collected");
        let (copied, lost) = collect(&mut p, &dest).unwrap();
        assert_eq!((copied, lost.len()), (3, 1));
        let paths = p.media_paths();
        assert!(paths.contains(&dest.join("a.png").to_string_lossy().into_owned()));
        assert!(paths.contains(&dest.join("a (2).png").to_string_lossy().into_owned()));
        assert_eq!(std::fs::read(dest.join("b.wav")).unwrap(), b"B");
        let _ = std::fs::remove_dir_all(&root);
    }
}
