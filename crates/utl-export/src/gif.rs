//! アニメーション GIF の書き出し(外部ライブラリなし)。
//!
//! フレームごとにメディアンカットで最大 255 色(透過するなら + 透明色 1 つ)の色表を作り、
//! 近い色に置き換えて LZW で圧縮する。表示時間は 1/100 秒単位で、ずれが溜まらないよう累積で丸める。

use std::io::Write;

pub struct GifWriter<W: Write> {
    out: W,
    width: u16,
    height: u16,
    fps: f64,
    transparent: bool,
    frames: u64,
}

impl<W: Write> GifWriter<W> {
    pub fn new(mut out: W, width: u32, height: u32, fps: f64, transparent: bool) -> std::io::Result<Self> {
        let (w, h) = (width.min(65535) as u16, height.min(65535) as u16);
        out.write_all(b"GIF89a")?;
        out.write_all(&w.to_le_bytes())?;
        out.write_all(&h.to_le_bytes())?;
        // 全体の色表なし(フレームごとに持つ)
        out.write_all(&[0x00, 0, 0])?;
        // 無限ループ(NETSCAPE2.0)
        out.write_all(&[0x21, 0xFF, 0x0B])?;
        out.write_all(b"NETSCAPE2.0")?;
        out.write_all(&[0x03, 0x01, 0x00, 0x00, 0x00])?;
        Ok(Self { out, width: w, height: h, fps: fps.max(1.0), transparent, frames: 0 })
    }

    /// RGBA(ストレートアルファ)を 1 フレーム書く
    pub fn write_frame(&mut self, rgba: &[u8]) -> std::io::Result<()> {
        let (palette, indices) = quantize(rgba, self.transparent);
        // 表示時間(1/100 秒)。累積で丸めて合計がずれないようにする
        let t = |n: u64| (n as f64 * 100.0 / self.fps).round() as u64;
        let delay = (t(self.frames + 1) - t(self.frames)).clamp(1, 65535) as u16;
        self.frames += 1;
        let flags = if self.transparent { (2 << 2) | 1 } else { 1 << 2 };
        self.out.write_all(&[0x21, 0xF9, 0x04, flags])?;
        self.out.write_all(&delay.to_le_bytes())?;
        // 透明色の添字(0)と、ブロックの終わり
        self.out.write_all(&[0, 0x00])?;
        // 画像(フレームごとの色表 256 色)
        self.out.write_all(&[0x2C, 0, 0, 0, 0])?;
        self.out.write_all(&self.width.to_le_bytes())?;
        self.out.write_all(&self.height.to_le_bytes())?;
        self.out.write_all(&[0x80 | 7])?;
        let mut table = vec![0u8; 256 * 3];
        for (i, c) in palette.iter().enumerate().take(256) {
            table[i * 3..i * 3 + 3].copy_from_slice(c);
        }
        self.out.write_all(&table)?;
        self.out.write_all(&[8])?;
        let data = lzw_encode(&indices, 8);
        for chunk in data.chunks(255) {
            self.out.write_all(&[chunk.len() as u8])?;
            self.out.write_all(chunk)?;
        }
        self.out.write_all(&[0])
    }

    pub fn finish(mut self) -> std::io::Result<W> {
        self.out.write_all(&[0x3B])?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// 色を減らす。透過するなら添字 0 を透明に使う。(色表, 各画素の添字)
fn quantize(rgba: &[u8], transparent: bool) -> (Vec<[u8; 3]>, Vec<u8>) {
    let n = rgba.len() / 4;
    let opaque = |i: usize| !transparent || rgba[i * 4 + 3] >= 128;
    // 色の標本(大きな画像は間引く)
    let step = (n / 65536).max(1);
    let samples: Vec<[u8; 3]> = (0..n).step_by(step).filter(|&i| opaque(i)).map(|i| [rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2]]).collect();
    let max_colors = if transparent { 255 } else { 256 };
    let mut palette = median_cut(samples, max_colors);
    if palette.is_empty() {
        palette.push([0, 0, 0]);
    }
    let offset = usize::from(transparent);
    // 色 → 添字の対応を 5bit ずつの表で覚えて速くする
    let mut cache = vec![u16::MAX; 32 * 32 * 32];
    let mut indices = Vec::with_capacity(n);
    for i in 0..n {
        if !opaque(i) {
            indices.push(0);
            continue;
        }
        let (r, g, b) = (rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2]);
        let key = ((r as usize >> 3) << 10) | ((g as usize >> 3) << 5) | (b as usize >> 3);
        let idx = if cache[key] != u16::MAX {
            cache[key] as usize
        } else {
            let best = palette
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| {
                    let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
                    d(c[0], r) * 3 + d(c[1], g) * 4 + d(c[2], b) * 2
                })
                .map_or(0, |(k, _)| k);
            cache[key] = best as u16;
            best
        };
        indices.push((idx + offset) as u8);
    }
    let mut table = Vec::with_capacity(palette.len() + offset);
    if transparent {
        table.push([0, 0, 0]);
    }
    table.extend(palette);
    (table, indices)
}

/// メディアンカット: 「色の範囲 × 色の数」が最も大きい箱を、中央値で分け続ける
fn median_cut(colors: Vec<[u8; 3]>, max: usize) -> Vec<[u8; 3]> {
    if colors.is_empty() {
        return Vec::new();
    }
    // 箱ごとの (最も広い色の範囲, その色成分) は作ったときに一度だけ求める
    let measure = |b: &[[u8; 3]]| {
        (0..3)
            .map(|c| {
                let (lo, hi) = b.iter().fold((255u8, 0u8), |(lo, hi), p| (lo.min(p[c]), hi.max(p[c])));
                (hi - lo, c)
            })
            .max()
            .unwrap_or((0, 0))
    };
    let first = measure(&colors);
    let mut boxes = vec![(colors, first)];
    while boxes.len() < max {
        let Some(i) = boxes
            .iter()
            .enumerate()
            .filter(|(_, (b, (r, _)))| *r > 0 && b.len() > 1)
            .max_by_key(|(_, (b, (r, _)))| *r as usize * b.len())
            .map(|(i, _)| i)
        else {
            break;
        };
        let (mut b, (_, ch)) = boxes.swap_remove(i);
        b.sort_unstable_by_key(|p| p[ch]);
        let upper = b.split_off(b.len() / 2);
        let (mb, mu) = (measure(&b), measure(&upper));
        boxes.push((b, mb));
        boxes.push((upper, mu));
    }
    boxes
        .iter()
        .map(|(b, _)| {
            let n = b.len() as u64;
            let sum = b.iter().fold([0u64; 3], |s, p| [s[0] + u64::from(p[0]), s[1] + u64::from(p[1]), s[2] + u64::from(p[2])]);
            [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8]
        })
        .collect()
}

/// GIF の LZW 圧縮(可変長コード、辞書が満杯になったらクリア)
fn lzw_encode(data: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let end = clear + 1;
    let mut out = Vec::new();
    let (mut bits, mut nbits) = (0u32, 0u32);
    let mut emit = |code: u16, size: u32, out: &mut Vec<u8>| {
        bits |= u32::from(code) << nbits;
        nbits += size;
        while nbits >= 8 {
            out.push(bits as u8);
            bits >>= 8;
            nbits -= 8;
        }
    };
    let mut dict: std::collections::HashMap<(u16, u8), u16> = std::collections::HashMap::new();
    let mut next = end + 1;
    let mut size = u32::from(min_code_size) + 1;
    emit(clear, size, &mut out);
    let mut iter = data.iter();
    let Some(&first) = iter.next() else {
        emit(end, size, &mut out);
        if nbits > 0 {
            out.push(bits as u8);
        }
        return out;
    };
    let mut prefix = u16::from(first);
    for &c in iter {
        if let Some(&code) = dict.get(&(prefix, c)) {
            prefix = code;
            continue;
        }
        emit(prefix, size, &mut out);
        if next < 4096 {
            dict.insert((prefix, c), next);
            next += 1;
            if next > (1 << size) && size < 12 {
                size += 1;
            }
        } else {
            emit(clear, size, &mut out);
            dict.clear();
            next = end + 1;
            size = u32::from(min_code_size) + 1;
        }
        prefix = u16::from(c);
    }
    emit(prefix, size, &mut out);
    emit(end, size, &mut out);
    if nbits > 0 {
        out.push(bits as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_and_lzw() {
        // 2 色の画像は 2 色の色表になる
        let rgba: Vec<u8> = (0..64).flat_map(|i| if i < 32 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        let (pal, idx) = quantize(&rgba, false);
        assert_eq!(pal.len(), 2);
        assert_eq!(pal[idx[0] as usize], [255, 0, 0]);
        assert_eq!(pal[idx[63] as usize], [0, 0, 255]);
        // 透過: 添字 0 が透明
        let mut t = rgba.clone();
        t[3] = 0;
        let (pal, idx) = quantize(&t, true);
        assert_eq!((idx[0], pal.len()), (0, 3));
        assert!(idx[1] > 0);
        // 多色(グラデーション)は 256 色以内
        let grad: Vec<u8> = (0..256 * 256).flat_map(|i| [(i % 256) as u8, (i / 256) as u8, 128, 255]).collect();
        let (pal, _) = quantize(&grad, false);
        assert!(pal.len() <= 256 && pal.len() > 200);
        // LZW: 空でも壊れない・長い入力で辞書があふれても終わる
        assert!(!lzw_encode(&[], 8).is_empty());
        assert!(!lzw_encode(&(0..100_000u32).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>(), 8).is_empty());
    }
}
