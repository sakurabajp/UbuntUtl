//! フィルタパラメータの値。`.exo` の値表現(`X=0.0,100.0,1` 等)と対応する。

/// トラックバーの移動方法。`.exo` の 3 番目のフィールドに対応。
#[derive(Clone, Debug, PartialEq)]
pub enum Motion {
    /// 移動なし(`X=0.0`)
    Fixed,
    /// 直線移動(`1`)
    Linear,
    /// 曲線移動(`2`)
    Curve,
    /// 瞬間移動(`3`)
    Instant,
    /// 未対応の移動方法。`.exo` の 3 番目以降の文字列をそのまま保持してラウンドトリップさせる
    /// (例: `"7,10"`, `"15@スクリプト名"`)。
    Other(String),
}

impl Motion {
    pub fn parse(tail: &str) -> Self {
        match tail.trim() {
            "1" => Motion::Linear,
            "2" => Motion::Curve,
            "3" => Motion::Instant,
            other => Motion::Other(other.to_string()),
        }
    }

    /// `.exo` に書き出す文字列(Fixed は None)。
    pub fn code(&self) -> Option<String> {
        match self {
            Motion::Fixed => None,
            Motion::Linear => Some("1".into()),
            Motion::Curve => Some("2".into()),
            Motion::Instant => Some("3".into()),
            Motion::Other(s) => Some(s.clone()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Motion::Fixed => "移動無し",
            Motion::Linear => "直線移動",
            Motion::Curve => "曲線移動",
            Motion::Instant => "瞬間移動",
            Motion::Other(_) => "その他(保持のみ)",
        }
    }
}

/// トラックバー値(開始値・終了値・移動方法)。
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub start: f64,
    pub end: f64,
    pub motion: Motion,
}

impl Track {
    pub fn fixed(v: f64) -> Self {
        Self { start: v, end: v, motion: Motion::Fixed }
    }

    /// オブジェクト内の進行度 `t`(0.0〜1.0)における値。
    pub fn value_at(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self.motion {
            Motion::Fixed | Motion::Instant => self.start,
            // 中間点が無い場合、曲線移動は直線と同じ軌跡になる
            Motion::Linear | Motion::Curve | Motion::Other(_) => {
                self.start + (self.end - self.start) * t
            }
        }
    }

    /// `.exo` 形式の文字列をパースする。
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.splitn(3, ',');
        let start: f64 = it.next()?.trim().parse().ok()?;
        match it.next() {
            None => Some(Self::fixed(start)),
            Some(end) => {
                let end: f64 = end.trim().parse().ok()?;
                let motion = it.next().map(Motion::parse).unwrap_or(Motion::Fixed);
                Some(Self { start, end, motion })
            }
        }
    }

    /// `.exo` 形式で書き出す。`decimals` は小数点以下の桁数。
    pub fn format(&self, decimals: u8) -> String {
        let s = format_num(self.start, decimals);
        match self.motion.code() {
            None => s,
            Some(code) => format!("{s},{},{code}", format_num(self.end, decimals)),
        }
    }
}

/// 小数点以下 `decimals` 桁で数値を整形する(`-0.0` は `0.0` にする)。
pub fn format_num(v: f64, decimals: u8) -> String {
    let s = format!("{:.*}", decimals as usize, v);
    if s.starts_with('-') && s[1..].chars().all(|c| c == '0' || c == '.') {
        s[1..].to_string()
    } else {
        s
    }
}

/// RGB 色。`.exo` では `ffffff` のような 16 進 6 桁。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255 };

    pub fn parse_hex(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.len() != 6 || !s.is_ascii() {
            return None;
        }
        let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
        Some(Self { r: p(0)?, g: p(2)?, b: p(4)? })
    }

    pub fn to_hex(self) -> String {
        format!("{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// パラメータ値。
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Track(Track),
    Int(i64),
    Bool(bool),
    Color(Color),
    /// テキスト本文(改行は `\n`)。保存形式ごとにエンコードが異なる。
    Text(String),
    /// ファイルパス(内部では Linux のパス)。
    Path(String),
    /// 任意文字列(フォント名など)。
    Str(String),
    /// 未知のフィルタ・パラメータ。読み込んだ文字列をそのまま保持する。
    Raw(String),
}

impl Value {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Track(t) => Some(t.start),
            Value::Int(i) => Some(*i as f64),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) | Value::Path(s) | Value::Str(s) | Value::Raw(s) => Some(s),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_roundtrip() {
        let t = Track::parse("0.0,100.0,1").unwrap();
        assert_eq!(t.motion, Motion::Linear);
        assert_eq!(t.value_at(0.5), 50.0);
        assert_eq!(t.format(1), "0.0,100.0,1");

        let t = Track::parse("-12.5").unwrap();
        assert_eq!(t.motion, Motion::Fixed);
        assert_eq!(t.format(2), "-12.50");

        let t = Track::parse("1.0,2.0,15@test").unwrap();
        assert_eq!(t.motion, Motion::Other("15@test".into()));
        assert_eq!(t.format(1), "1.0,2.0,15@test");
    }

    #[test]
    fn negative_zero() {
        assert_eq!(format_num(-0.0001, 1), "0.0");
    }

    #[test]
    fn color_hex() {
        assert_eq!(Color::parse_hex("ff8000").unwrap().to_hex(), "ff8000");
        assert!(Color::parse_hex("xyz").is_none());
    }
}
