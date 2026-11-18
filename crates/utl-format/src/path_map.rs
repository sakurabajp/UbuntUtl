//! Linux パス ⇔ Windows パスの変換(.exo を AviUtl 側へ引き継ぐため)。

#[derive(Clone, Debug, PartialEq)]
pub struct PathRule {
    /// 例: `/home/user/videos`
    pub linux: String,
    /// 例: `D:\videos`
    pub windows: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathMap {
    pub rules: Vec<PathRule>,
    /// どのルールにも一致しない場合、Wine 形式(`Z:\home\...`)にする
    pub wine_fallback: bool,
}

impl Default for PathMap {
    fn default() -> Self {
        Self { rules: Vec::new(), wine_fallback: true }
    }
}

fn is_windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || p.starts_with("\\\\")
}

fn join(prefix: &str, rest: &str, sep: char) -> String {
    let other = if sep == '\\' { '/' } else { '\\' };
    let rest = rest.trim_start_matches(['/', '\\']).replace(other, &sep.to_string());
    let prefix = prefix.trim_end_matches(['/', '\\']);
    if rest.is_empty() { prefix.to_string() } else { format!("{prefix}{sep}{rest}") }
}

/// `path` が `prefix` で始まり、境界がパス区切りなら残りを返す。
fn strip_dir_prefix<'a>(path: &'a str, prefix: &str, ignore_case: bool) -> Option<&'a str> {
    let prefix = prefix.trim_end_matches(['/', '\\']);
    if prefix.is_empty() || path.len() < prefix.len() || !path.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, rest) = path.split_at(prefix.len());
    let eq = if ignore_case { head.eq_ignore_ascii_case(prefix) } else { head == prefix };
    (eq && (rest.is_empty() || rest.starts_with(['/', '\\']))).then_some(rest)
}

impl PathMap {
    pub fn to_windows(&self, path: &str) -> String {
        if path.is_empty() || is_windows_path(path) {
            return path.to_string();
        }
        let best = self
            .rules
            .iter()
            .filter_map(|r| strip_dir_prefix(path, &r.linux, false).map(|rest| (r, rest)))
            .max_by_key(|(r, _)| r.linux.len());
        if let Some((rule, rest)) = best {
            return join(&rule.windows, rest, '\\');
        }
        if self.wine_fallback && path.starts_with('/') {
            return join("Z:", path, '\\');
        }
        path.replace('/', "\\")
    }

    pub fn to_linux(&self, path: &str) -> String {
        if path.is_empty() {
            return String::new();
        }
        let best = self
            .rules
            .iter()
            .filter_map(|r| strip_dir_prefix(path, &r.windows, true).map(|rest| (r, rest)))
            .max_by_key(|(r, _)| r.windows.len());
        if let Some((rule, rest)) = best {
            return join(&rule.linux, rest, '/');
        }
        if let Some(rest) = strip_dir_prefix(path, "Z:", true) {
            // Wine の Z: ドライブ = Linux のルート
            return join("", rest, '/');
        }
        path.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping() {
        let mut m = PathMap::default();
        assert_eq!(m.to_windows("/home/a/b.mp4"), "Z:\\home\\a\\b.mp4");
        assert_eq!(m.to_linux("Z:\\home\\a\\b.mp4"), "/home/a/b.mp4");

        m.rules.push(PathRule { linux: "/home/a/videos".into(), windows: "D:\\videos".into() });
        assert_eq!(m.to_windows("/home/a/videos/x/y.mp4"), "D:\\videos\\x\\y.mp4");
        assert_eq!(m.to_linux("d:\\videos\\x\\y.mp4"), "/home/a/videos/x/y.mp4");
        // 境界がパス区切りでなければ一致しない
        assert_eq!(m.to_windows("/home/a/videos2/z.mp4"), "Z:\\home\\a\\videos2\\z.mp4");
        // 対応する Linux パスが無い Windows パスはそのまま
        assert_eq!(m.to_linux("C:\\foo.png"), "C:\\foo.png");
    }
}
