//! フィルタパラメータの値。`.exo` の値表現(`X=0.0,100.0,1` 等)と対応する。

/// トラックバーの移動方法。`.exo` の 3 番目のフィールド(番号 + 加速・減速のフラグ)に対応。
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
    /// 中間点無視(`4`): 中間点に関係なく、開始値から終了値へ直線で動く
    IgnoreMid,
    /// 移動量指定(`5`)。現状は直線移動として扱う
    Amount,
    /// ランダム移動(`6`): 開始値〜終了値の間の値に、設定のフレーム数ごとに変わる
    Random,
    /// 加減速移動(`7`): ゆっくり動き出し、ゆっくり止まる
    EaseInOut,
    /// 反復移動(`8`): 開始値と終了値の間を、設定のフレーム数を周期に往復する
    Repeat,
    /// スクリプトによる移動(`15@名前` など)。値は直線で近似し、文字列はそのまま保持する
    Script(String),
    /// 解釈できない移動方法。`.exo` の 3 番目以降の文字列をそのまま保持してラウンドトリップさせる
    Other(String),
}

/// 移動方法の番号に足される加速・減速のフラグ
/// (注: AviUtl での実際のビットの割り当ては未確認。docs/DESIGN.md 参照)
pub const ACCEL_FLAG: u32 = 64;
pub const DECEL_FLAG: u32 = 32;

impl Motion {
    /// 画面で選べる移動方法
    pub const SELECTABLE: [Motion; 9] = [
        Motion::Fixed,
        Motion::Linear,
        Motion::Curve,
        Motion::Instant,
        Motion::IgnoreMid,
        Motion::Amount,
        Motion::Random,
        Motion::EaseInOut,
        Motion::Repeat,
    ];

    fn from_number(n: u32) -> Option<Motion> {
        Some(match n {
            1 => Motion::Linear,
            2 => Motion::Curve,
            3 => Motion::Instant,
            4 => Motion::IgnoreMid,
            5 => Motion::Amount,
            6 => Motion::Random,
            7 => Motion::EaseInOut,
            8 => Motion::Repeat,
            _ => return None,
        })
    }

    fn number(&self) -> Option<u32> {
        Some(match self {
            Motion::Linear => 1,
            Motion::Curve => 2,
            Motion::Instant => 3,
            Motion::IgnoreMid => 4,
            Motion::Amount => 5,
            Motion::Random => 6,
            Motion::EaseInOut => 7,
            Motion::Repeat => 8,
            Motion::Fixed | Motion::Script(_) | Motion::Other(_) => return None,
        })
    }

    pub fn label(&self) -> &str {
        match self {
            Motion::Fixed => "移動無し",
            Motion::Linear => "直線移動",
            Motion::Curve => "曲線移動",
            Motion::Instant => "瞬間移動",
            Motion::IgnoreMid => "中間点無視",
            Motion::Amount => "移動量指定",
            Motion::Random => "ランダム移動",
            Motion::EaseInOut => "加減速移動",
            Motion::Repeat => "反復移動",
            Motion::Script(_) => "スクリプト(直線で近似)",
            Motion::Other(_) => "その他(保持のみ)",
        }
    }

    /// 「設定」(フレーム数)を使う移動方法
    pub fn uses_setting(&self) -> bool {
        matches!(self, Motion::Random | Motion::Repeat)
    }

    /// 加速・減速を指定できる移動方法
    pub fn supports_ease(&self) -> bool {
        matches!(self, Motion::Linear | Motion::Curve | Motion::IgnoreMid)
    }
}

/// トラックを評価する位置
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackPos {
    /// 区間(中間点で区切られた番号)と、区間内の進行度(0〜1)
    pub seg: usize,
    pub t: f64,
    /// オブジェクト全体の進行度(0〜1)
    pub whole: f64,
    /// オブジェクト先頭からのフレーム数
    pub frame: f64,
    /// 区間の先頭のフレーム(オブジェクト先頭から)
    pub seg_frame: f64,
    /// ランダム移動の種(パラメータごとに変えて、X と Y が同じ動きにならないようにする)
    pub salt: u64,
}

impl TrackPos {
    /// 区間と進行度だけで評価する(ランダム・反復移動は区間の先頭として扱う)
    pub fn segment(seg: usize, t: f64) -> Self {
        Self { seg, t, whole: t, frame: 0.0, seg_frame: 0.0, salt: 0 }
    }
}

/// 0〜1 の決定的な擬似乱数
fn hash01(a: u64, b: u64, c: u64) -> f64 {
    let mut x = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ c.wrapping_mul(0x1656_67B1_9E37_79F9);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    (x >> 11) as f64 / (1u64 << 53) as f64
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
    /// 加速(ゆっくり動き出す)・減速(ゆっくり止まる)
    pub accel: bool,
    pub decel: bool,
    /// 移動方法の「設定」(ランダム移動の間隔・反復移動の周期など、フレーム数)
    pub setting: Option<i64>,
}

/// Catmull-Rom スプライン(曲線移動)
fn catmull_rom(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let (t2, t3) = (t * t, t * t * t);
    0.5 * (2.0 * p1 + (p2 - p0) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2 + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t3)
}

impl Track {
    pub fn new(start: f64, end: f64, motion: Motion) -> Self {
        Self { start, end, motion, mids: Vec::new(), accel: false, decel: false, setting: None }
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

    /// 加速・減速を進行度に掛ける
    fn ease(&self, t: f64) -> f64 {
        match (self.accel, self.decel) {
            (true, true) => t * t * (3.0 - 2.0 * t),
            (true, false) => t * t,
            (false, true) => 1.0 - (1.0 - t) * (1.0 - t),
            (false, false) => t,
        }
    }

    /// 区間 `seg` の中の進行度 `t`(0.0〜1.0)における値([`Self::value`] の簡易版)
    pub fn value_in_segment(&self, seg: usize, t: f64) -> f64 {
        self.value(&TrackPos::segment(seg, t))
    }

    /// 位置 `p` における値。
    ///
    /// - 移動無し: オブジェクト全体で開始値
    /// - 瞬間移動: 各区間の開始値(中間点で値が切り替わる)
    /// - 直線移動・移動量指定・スクリプト: 区間内で線形補間
    /// - 曲線移動: 前後の点も使った Catmull-Rom 補間
    /// - 中間点無視: オブジェクト全体で開始値 → 終了値
    /// - ランダム移動: 区間の両端の値の間の乱数。設定のフレーム数ごとに変わる
    /// - 加減速移動: 区間内でゆっくり動き出しゆっくり止まる
    /// - 反復移動: 区間の両端の値の間を、設定のフレーム数を周期に往復する
    pub fn value(&self, p: &TrackPos) -> f64 {
        let t = p.t.clamp(0.0, 1.0);
        let seg = p.seg.min(self.mids.len());
        let (a, b) = (self.point(seg), self.point(seg + 1));
        match &self.motion {
            Motion::Fixed => self.start,
            Motion::Instant => a,
            Motion::Linear | Motion::Amount | Motion::Script(_) | Motion::Other(_) => a + (b - a) * self.ease(t),
            Motion::Curve => {
                let t = self.ease(t);
                let p0 = if seg == 0 { a } else { self.point(seg - 1) };
                let p3 = if seg + 2 < self.point_count() { self.point(seg + 2) } else { b };
                catmull_rom(p0, a, b, p3, t)
            }
            Motion::IgnoreMid => self.start + (self.end - self.start) * self.ease(p.whole.clamp(0.0, 1.0)),
            Motion::EaseInOut => a + (b - a) * t * t * (3.0 - 2.0 * t),
            Motion::Random => {
                let interval = self.setting.unwrap_or(1).max(1) as f64;
                let step = ((p.frame - p.seg_frame).max(0.0) / interval).floor() as u64;
                a + (b - a) * hash01(p.salt, seg as u64, step)
            }
            Motion::Repeat => {
                let period = self.setting.unwrap_or(30).max(1) as f64;
                let phase = ((p.frame - p.seg_frame).max(0.0) / period).fract();
                a + (b - a) * (1.0 - (2.0 * phase - 1.0).abs())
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
                let mut t = Self::new(start, end, Motion::Fixed);
                if let Some(tail) = it.next() {
                    t.set_motion_code(tail);
                }
                Some(t)
            }
        }
    }

    /// 移動方法の文字列(`1` / `65` / `6,10` / `15@名前` など)を読む
    fn set_motion_code(&mut self, tail: &str) {
        let tail = tail.trim();
        let (code, rest) = match tail.split_once(',') {
            Some((c, r)) => (c.trim(), Some(r.trim())),
            None => (tail, None),
        };
        if code.contains('@') {
            self.motion = Motion::Script(tail.to_string());
            return;
        }
        let setting = match rest.map(str::parse::<i64>) {
            None => None,
            Some(Ok(v)) => Some(v),
            Some(Err(_)) => {
                self.motion = Motion::Other(tail.to_string());
                return;
            }
        };
        let parsed = code.parse::<u32>().ok().and_then(|n| {
            let m = Motion::from_number(n & !(ACCEL_FLAG | DECEL_FLAG))?;
            Some((m, n & ACCEL_FLAG != 0, n & DECEL_FLAG != 0))
        });
        match parsed {
            Some((m, accel, decel)) => {
                self.motion = m;
                self.accel = accel;
                self.decel = decel;
                self.setting = setting;
            }
            None => self.motion = Motion::Other(tail.to_string()),
        }
    }

    /// 移動方法の文字列(移動無しなら None)
    fn motion_code(&self) -> Option<String> {
        match &self.motion {
            Motion::Fixed => None,
            Motion::Script(s) | Motion::Other(s) => Some(s.clone()),
            m => {
                let mut n = m.number()?;
                if self.accel {
                    n |= ACCEL_FLAG;
                }
                if self.decel {
                    n |= DECEL_FLAG;
                }
                Some(match self.setting {
                    Some(v) => format!("{n},{v}"),
                    None => n.to_string(),
                })
            }
        }
    }

    /// `.exo` 形式で書き出す(中間点が無い場合)。`decimals` は小数点以下の桁数。
    pub fn format(&self, decimals: u8) -> String {
        self.format_segment(0, decimals)
    }

    /// 区間 `seg` を `.exo` 形式で書き出す(中間点ごとに分かれたオブジェクト用)
    pub fn format_segment(&self, seg: usize, decimals: u8) -> String {
        match self.motion_code() {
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
        assert_eq!(t.motion, Motion::Script("15@test".into()));
        assert_eq!(t.format(1), "1.0,2.0,15@test");

        // 加速・減速のフラグと設定値。読んだ形のまま書き戻る
        for code in ["65", "33", "97", "2", "66", "6,5", "8,30", "7", "4", "15@イージング,3", "99,abc", "1,2,3"] {
            let s = format!("0.0,10.0,{code}");
            assert_eq!(Track::parse(&s).unwrap().format(1), s, "{code}");
        }
        let t = Track::parse("0.0,10.0,97").unwrap();
        assert_eq!((t.motion.clone(), t.accel, t.decel), (Motion::Linear, true, true));
        let t = Track::parse("0.0,10.0,6,5").unwrap();
        assert_eq!((t.motion.clone(), t.setting), (Motion::Random, Some(5)));
        assert!(matches!(Track::parse("0.0,10.0,12").unwrap().motion, Motion::Other(_)));
    }

    #[test]
    fn motion_methods() {
        let pos = |seg: usize, t: f64, whole: f64, frame: f64| TrackPos { seg, t, whole, frame, seg_frame: 0.0, salt: 7 };
        // 加速: 前半はゆっくり、減速: 前半は速い
        let mut t = Track::new(0.0, 100.0, Motion::Linear);
        t.accel = true;
        assert_eq!(t.value_at(0.5), 25.0);
        t.accel = false;
        t.decel = true;
        assert_eq!(t.value_at(0.5), 75.0);
        t.accel = true;
        assert_eq!(t.value_at(0.5), 50.0);
        assert!(t.value_at(0.25) < 25.0);

        // 中間点無視: 区間に関係なく全体の進行度で動く
        let mut t = Track::new(0.0, 100.0, Motion::IgnoreMid);
        t.mids = vec![500.0];
        assert_eq!(t.value(&pos(1, 0.0, 0.6, 0.0)), 60.0);

        // 加減速移動
        let t = Track::new(0.0, 100.0, Motion::EaseInOut);
        assert_eq!(t.value_at(0.5), 50.0);
        assert!(t.value_at(0.1) < 10.0 && t.value_at(0.9) > 90.0);

        // ランダム移動: 範囲内、設定のフレーム数の間は同じ値、種が違えば別の値
        let mut t = Track::new(10.0, 20.0, Motion::Random);
        t.setting = Some(5);
        let a = t.value(&pos(0, 0.0, 0.0, 0.0));
        assert!((10.0..=20.0).contains(&a));
        assert_eq!(t.value(&pos(0, 0.1, 0.1, 4.0)), a);
        assert_ne!(t.value(&pos(0, 0.2, 0.2, 5.0)), a);
        assert_ne!(t.value(&TrackPos { salt: 8, ..pos(0, 0.0, 0.0, 0.0) }), a);

        // 反復移動: 周期 10 で 0 → 100 → 0
        let mut t = Track::new(0.0, 100.0, Motion::Repeat);
        t.setting = Some(10);
        assert_eq!(t.value(&pos(0, 0.0, 0.0, 0.0)), 0.0);
        assert_eq!(t.value(&pos(0, 0.0, 0.0, 5.0)), 100.0);
        assert_eq!(t.value(&pos(0, 0.0, 0.0, 12.5)), 50.0);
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
