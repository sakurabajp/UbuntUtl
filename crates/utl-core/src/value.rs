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

/// トラックバー値。
///
/// 中間点がある場合、値は区間の境界ごとに持つ: `[start, mids[0], mids[1], …, end]`
/// (区間 i は点 i → 点 i+1)。`mids` の数はオブジェクトの中間点の数と一致させる
/// (`TimelineObject::normalize_tracks` が保証する)。
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub start: f64,
    pub end: f64,
    pub motion: Motion,
    /// 中間点での値
    pub mids: Vec<f64>,
}

/// Catmull-Rom スプライン(曲線移動)
fn catmull_rom(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let (t2, t3) = (t * t, t * t * t);
    0.5 * (2.0 * p1 + (p2 - p0) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2 + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t3)
}

impl Track {
    pub fn new(start: f64, end: f64, motion: Motion) -> Self {
        Self { start, end, motion, mids: Vec::new() }
    }

    pub fn fixed(v: f64) -> Self {
        Self::new(v, v, Motion::Fixed)
    }

    /// 点の数(区間数 + 1)
    pub fn point_count(&self) -> usize {
        self.mids.len() + 2
    }

    /// 区間の境界 `i` の値(0 = 開始, point_count()-1 = 終了)
    pub fn point(&self, i: usize) -> f64 {
        if i == 0 {
            self.start
        } else if i <= self.mids.len() {
            self.mids[i - 1]
        } else {
            self.end
        }
    }

    pub fn point_mut(&mut self, i: usize) -> &mut f64 {
        if i == 0 {
            &mut self.start
        } else if i <= self.mids.len() {
            &mut self.mids[i - 1]
        } else {
            &mut self.end
        }
    }

    /// 区間 `seg` の中の進行度 `t`(0.0〜1.0)における値。
    ///
    /// - 移動無し: オブジェクト全体で開始値
    /// - 瞬間移動: 各区間の開始値(中間点で値が切り替わる)
    /// - 直線移動: 区間内で線形補間
    /// - 曲線移動: 前後の点も使った Catmull-Rom 補間
    pub fn value_in_segment(&self, seg: usize, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        let seg = seg.min(self.mids.len());
        let (a, b) = (self.point(seg), self.point(seg + 1));
        match self.motion {
            Motion::Fixed => self.start,
            Motion::Instant => a,
            Motion::Linear | Motion::Other(_) => a + (b - a) * t,
            Motion::Curve => {
                let p0 = if seg == 0 { a } else { self.point(seg - 1) };
                let p3 = if seg + 2 < self.point_count() { self.point(seg + 2) } else { b };
                catmull_rom(p0, a, b, p3, t)
            }
        }
    }

    /// 中間点が無い場合の、進行度 `t` における値
    pub fn value_at(&self, t: f64) -> f64 {
        self.value_in_segment(0, t)
    }

    /// `.exo` 形式の文字列をパースする(1 区間分)。
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.splitn(3, ',');
        let start: f64 = it.next()?.trim().parse().ok()?;
        match it.next() {
            None => Some(Self::fixed(start)),
            Some(end) => {
                let end: f64 = end.trim().parse().ok()?;
                let motion = it.next().map(Motion::parse).unwrap_or(Motion::Fixed);
                Some(Self::new(start, end, motion))
            }
        }
    }

    /// `.exo` 形式で書き出す(中間点が無い場合)。`decimals` は小数点以下の桁数。
    pub fn format(&self, decimals: u8) -> String {
        self.format_segment(0, decimals)
    }

    /// 区間 `seg` を `.exo` 形式で書き出す(中間点ごとに分かれたオブジェクト用)
    pub fn format_segment(&self, seg: usize, decimals: u8) -> String {
        match self.motion.code() {
            None => format_num(self.start, decimals),
            Some(code) => format!(
                "{},{},{code}",
                format_num(self.point(seg), decimals),
                format_num(self.point(seg + 1), decimals)
            ),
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
    fn segments_and_curve() {
        let mut t = Track::new(0.0, 100.0, Motion::Linear);
        t.mids = vec![50.0, 0.0];
        assert_eq!(t.value_in_segment(0, 0.5), 25.0);
        assert_eq!(t.value_in_segment(1, 0.5), 25.0);
        assert_eq!(t.value_in_segment(2, 1.0), 100.0);
        assert_eq!(t.format_segment(1, 1), "50.0,0.0,1");

        t.motion = Motion::Instant;
        assert_eq!(t.value_in_segment(1, 0.9), 50.0);

        // 曲線は各点を通る
        t.motion = Motion::Curve;
        assert!((t.value_in_segment(1, 0.0) - 50.0).abs() < 1e-9);
        assert!((t.value_in_segment(1, 1.0) - 0.0).abs() < 1e-9);

        t.motion = Motion::Fixed;
        assert_eq!(t.value_in_segment(2, 0.5), 0.0);
        assert_eq!(t.format_segment(2, 1), "0.0");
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
