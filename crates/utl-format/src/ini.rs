//! `.exo` / `.utl` 共通の INI 風テキスト(`[section]` + `key=value`)。
//! セクション・キーの順序と重複をそのまま保持する。

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub name: String,
    pub entries: Vec<(String, String)>,
}

impl Section {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), entries: Vec::new() }
    }

    pub fn push(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.entries.push((key.into(), value.into()));
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    pub sections: Vec<Section>,
}

impl Document {
    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    pub fn parse(text: &str) -> Self {
        let mut doc = Document::default();
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() || line.starts_with(';') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                doc.sections.push(Section::new(name));
            } else if let Some((k, v)) = line.split_once('=') {
                if doc.sections.is_empty() {
                    doc.sections.push(Section::new(""));
                }
                doc.sections.last_mut().unwrap().push(k, v);
            }
        }
        doc
    }

    pub fn write(&self, newline: &str) -> String {
        let mut s = String::new();
        for sec in &self.sections {
            s.push('[');
            s.push_str(&sec.name);
            s.push(']');
            s.push_str(newline);
            for (k, v) in &sec.entries {
                s.push_str(k);
                s.push('=');
                s.push_str(v);
                s.push_str(newline);
            }
        }
        s
    }
}
