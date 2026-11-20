//! HDR(PQ / HLG)・広色域(BT.2020)の素材を、SDR(BT.709 / sRGB)に変換する。
//!
//! 16bit の RGB(素材の伝達特性のまま)を受け取り、
//! 1. 伝達特性を戻してリニアにする(PQ は絶対輝度、HLG は OOTF を当てた表示輝度、SDR の BT.2020 はガンマ 2.4)
//! 2. BT.2020 → BT.709 の色域変換
//! 3. HDR はトーンマッピング(基準の白 203nit を 1.0 とし、0.75 を超える所をなめらかに 1.0 へ収める)
//! 4. sRGB にして 8bit へ

/// 素材の伝達特性
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Pq,
    Hlg,
    /// SDR(ガンマ 2.4 とみなす)
    Sdr,
}

/// HDR の基準の白(nit)。これを SDR の 1.0 にする(ITU-R BT.2408)
const REFERENCE_WHITE: f32 = 203.0;
/// HLG の表示の最大輝度(nit)
const HLG_PEAK: f32 = 1000.0;

fn pq_eotf(v: f32) -> f32 {
    // SMPTE ST 2084: 符号値 → 絶対輝度(nit)
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = v.max(0.0).powf(1.0 / m2);
    10000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

fn hlg_inverse_oetf(v: f32) -> f32 {
    // ARIB STD-B67: 符号値 → シーンのリニア光(0〜1)
    let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_7);
    if v <= 0.5 { v * v / 3.0 } else { (((v - c) / a).exp() + b) / 12.0 }
}

fn srgb_encode(l: f32) -> f32 {
    if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}

/// 0.75 までは そのまま、それより上は 1.0 へ漸近させる(0.75 で傾きが連続)
fn tone_curve(x: f32) -> f32 {
    const K: f32 = 0.75;
    if x <= K { x } else { K + (1.0 - K) * (1.0 - (-(x - K) / (1.0 - K)).exp()) }
}

/// 16bit RGB → 8bit sRGBA の変換器(表を作っておく)
pub struct HdrConverter {
    transfer: Transfer,
    wide: bool,
    /// 符号値(16bit)→ リニア(PQ・SDR は基準の白 = 1.0、HLG はシーンのリニア光)
    decode: Vec<f32>,
    /// リニア(0〜1 を 4096 段)→ sRGB 8bit
    encode: Vec<u8>,
}

impl HdrConverter {
    pub fn new(transfer: Transfer, wide: bool) -> Self {
        let decode = (0..65536u32)
            .map(|i| {
                let v = i as f32 / 65535.0;
                match transfer {
                    Transfer::Pq => pq_eotf(v) / REFERENCE_WHITE,
                    Transfer::Hlg => hlg_inverse_oetf(v),
                    Transfer::Sdr => v.powf(2.4),
                }
            })
            .collect();
        let encode = (0..4096u32).map(|i| (srgb_encode(i as f32 / 4095.0) * 255.0).round() as u8).collect();
        Self { transfer, wide, decode, encode }
    }

    pub fn transfer(&self) -> Transfer {
        self.transfer
    }

    pub fn wide(&self) -> bool {
        self.wide
    }

    /// 1 画素(16bit の RGB)を変換する
    pub fn pixel(&self, r: u16, g: u16, b: u16) -> [u8; 3] {
        let (mut r, mut g, mut b) = (self.decode[r as usize], self.decode[g as usize], self.decode[b as usize]);
        if self.transfer == Transfer::Hlg {
            // OOTF: 表示輝度 = 最大輝度 × Ys^(γ-1) × E(γ = 1.2)
            let ys = (0.2627 * r + 0.6780 * g + 0.0593 * b).max(1e-6);
            let k = HLG_PEAK * ys.powf(0.2) / REFERENCE_WHITE;
            (r, g, b) = (r * k, g * k, b * k);
        }
        if self.wide {
            // BT.2020 → BT.709(リニア)
            (r, g, b) = (
                1.6605 * r - 0.5876 * g - 0.0728 * b,
                -0.1246 * r + 1.1329 * g - 0.0083 * b,
                -0.0182 * r - 0.1006 * g + 1.1187 * b,
            );
        }
        let (r, g, b) = (r.max(0.0), g.max(0.0), b.max(0.0));
        let (r, g, b) = if self.transfer == Transfer::Sdr {
            (r, g, b)
        } else {
            // 色相が変わらないよう、最も明るい成分に合わせて全体を縮める
            let m = r.max(g).max(b);
            let s = if m > 0.0 { tone_curve(m) / m } else { 0.0 };
            (r * s, g * s, b * s)
        };
        let enc = |v: f32| self.encode[(v.clamp(0.0, 1.0) * 4095.0).round() as usize];
        [enc(r), enc(g), enc(b)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_functions() {
        // PQ: 0.58 付近が約 203nit、1.0 が 10000nit
        assert!((pq_eotf(0.5807) - 203.0).abs() < 3.0, "{}", pq_eotf(0.5807));
        assert!((pq_eotf(1.0) - 10000.0).abs() < 1.0);
        // HLG: 0.5 が境目(1/12)
        assert!((hlg_inverse_oetf(0.5) - 1.0 / 12.0).abs() < 1e-4);
        // トーンカーブ: 低い所はそのまま、高い所は 1 未満に収まる、単調増加
        assert_eq!(tone_curve(0.5), 0.5);
        assert!(tone_curve(10.0) <= 1.0 && tone_curve(10.0) > 0.99 && tone_curve(1.5) < 1.0);
        assert!(tone_curve(1.0) > tone_curve(0.9));
    }

    #[test]
    fn converts_reference_levels() {
        let code = |v: f32| (v * 65535.0).round() as u16;
        // PQ の基準の白(203nit)の灰色は明るい灰色〜白(何もしなければ 150 程度の暗い灰色になる)
        let pq = HdrConverter::new(Transfer::Pq, true);
        let [r, g, b] = pq.pixel(code(0.5807), code(0.5807), code(0.5807));
        assert!(r > 230 && r == g && g == b, "{r} {g} {b}");
        // 10000nit でも白で頭打ち、黒は黒
        assert_eq!(pq.pixel(65535, 65535, 65535), [255, 255, 255]);
        assert_eq!(pq.pixel(0, 0, 0), [0, 0, 0]);
        // HLG の 75%(基準の白)も明るい灰色
        let hlg = HdrConverter::new(Transfer::Hlg, true);
        let [r, ..] = hlg.pixel(code(0.75), code(0.75), code(0.75));
        assert!(r > 220, "{r}");
        // BT.2020 の純粋な緑は、BT.709 では範囲外なので切り詰められる(赤・青は 0)
        let sdr = HdrConverter::new(Transfer::Sdr, true);
        let [r, g, b] = sdr.pixel(0, 65535, 0);
        assert!(r == 0 && b == 0 && g == 255, "{r} {g} {b}");
        // 灰色は灰色のまま
        let [r, g, b] = sdr.pixel(code(0.5), code(0.5), code(0.5));
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1);
    }
}
