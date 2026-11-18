//! テキスト・図形を CPU でラスタライズして RGBA 画像にする。
//!
//! 出力はストレートアルファの RGBA8(sRGB)。透明部分の RGB もオブジェクトの色で埋めて、
//! GPU 側でバイリニア補間したときに縁が黒ずまないようにしている。

use cosmic_text::{Align, Attrs, Buffer, Color as CtColor, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight};
use utl_core::Color;

/// テクスチャの最大辺(wgpu の既定上限)
pub const MAX_SIZE: u32 = 8192;

pub struct RasterImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// オブジェクトの基準点(X/Y が指す位置・回転の中心)の画像内座標
    pub pivot: [f32; 2],
}

impl RasterImage {
    /// 1x1 の単色(背景など、拡大して使う)
    pub fn solid(c: Color) -> Self {
        Self { width: 1, height: 1, rgba: vec![c.r, c.g, c.b, 255], pivot: [0.5, 0.5] }
    }

    fn from_masks(width: u32, height: u32, front: &[u8], front_color: Color, back: Option<(&[u8], Color)>) -> Self {
        let mut rgba = Vec::with_capacity(front.len() * 4);
        for (i, &a1) in front.iter().enumerate() {
            let a1 = a1 as f32 / 255.0;
            let (c, a) = match back {
                Some((mask, bc)) => {
                    let a2 = mask[i] as f32 / 255.0 * (1.0 - a1);
                    let a = a1 + a2;
                    if a <= 0.0 {
                        (front_color, 0.0)
                    } else {
                        let mix = |f: u8, b: u8| ((f as f32 * a1 + b as f32 * a2) / a).round() as u8;
                        (Color { r: mix(front_color.r, bc.r), g: mix(front_color.g, bc.g), b: mix(front_color.b, bc.b) }, a)
                    }
                }
                None => (front_color, a1),
            };
            rgba.extend_from_slice(&[c.r, c.g, c.b, (a * 255.0).round() as u8]);
        }
        Self { width, height, rgba, pivot: [width as f32 / 2.0, height as f32 / 2.0] }
    }
}

// ------------------------------------------------------------------ テキスト

#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub text: String,
    pub size: f32,
    pub font: String,
    pub color: Color,
    pub color2: Color,
    /// 0: 標準 / 1: 影付き / 2: 影付き(薄) / 3: 縁取り / 4: 縁取り(細)
    pub decoration: i64,
    pub bold: bool,
    pub italic: bool,
    /// 0〜8: 左寄せ[上] 〜 右寄せ[下](横方向 = align % 3、縦方向 = align / 3)
    /// 9〜17: 縦書き(9 + 横の基準(右・中・左)× 3 + 列内の揃え(上寄・中央・下寄))
    pub align: i64,
    pub spacing_x: f32,
    pub spacing_y: f32,
}

pub struct TextRasterizer {
    fonts: FontSystem,
    cache: SwashCache,
}

impl Default for TextRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRasterizer {
    /// システムフォントを読み込む(数百 ms かかることがある)
    pub fn new() -> Self {
        Self { fonts: FontSystem::new(), cache: SwashCache::new() }
    }

    fn has_family(&self, name: &str) -> bool {
        self.fonts.db().faces().any(|f| f.families.iter().any(|(n, _)| n == name))
    }

    pub fn render(&mut self, s: &TextStyle) -> Option<RasterImage> {
        if s.text.trim().is_empty() || s.size < 1.0 {
            return None;
        }
        let size = s.size.min(1000.0);
        let pad = match s.decoration {
            1 | 2 => (size / 16.0).ceil().max(1.0),
            3 => (size / 12.0).ceil().max(1.0),
            4 => (size / 24.0).ceil().max(1.0),
            _ => 0.0,
        } as i32
            + 1;
        let vertical = s.align >= 9;
        let (mask, w, h) = if vertical { self.vertical_mask(s, size, pad)? } else { self.horizontal_mask(s, size, pad)? };

        let back = match s.decoration {
            1 | 2 => {
                let off = pad - 1;
                let mut shadow = shift(&mask, w, h, off, off);
                if s.decoration == 2 {
                    shadow.iter_mut().for_each(|a| *a /= 2);
                }
                Some(shadow)
            }
            3 | 4 => Some(dilate(&mask, w, h, pad - 1)),
            _ => None,
        };
        let mut img = RasterImage::from_masks(w, h, &mask, s.color, back.as_deref().map(|m| (m, s.color2)));
        img.pivot = if vertical {
            // 縦書き: 9 + 横の基準(右・中・左)× 3 + 列内の揃え(上・中央・下)
            let k = (s.align - 9).clamp(0, 8);
            let (vj, hp) = ((k % 3) as f32, (k / 3) as f32);
            [w as f32 * (1.0 - hp / 2.0), h as f32 * vj / 2.0]
        } else {
            let (ah, av) = (s.align.rem_euclid(3) as f32, (s.align.rem_euclid(9) / 3) as f32);
            [w as f32 * ah / 2.0, h as f32 * av / 2.0]
        };
        Some(img)
    }

    fn attrs<'a>(&self, s: &'a TextStyle, size: f32, letter_spacing: f32) -> Attrs<'a> {
        // Windows のフォント名(MS UI Gothic 等)が無い場合はシステムの既定サンセリフ
        let family = if self.has_family(&s.font) { Family::Name(&s.font) } else { Family::SansSerif };
        let mut attrs = Attrs::new().family(family).letter_spacing(letter_spacing / size);
        if s.bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        if s.italic {
            attrs = attrs.style(Style::Italic);
        }
        attrs
    }

    /// バッファの文字を、マスク(幅 w)の (ox, oy) の位置に描く
    fn draw_buffer(&mut self, buffer: &mut Buffer, mask: &mut [u8], w: u32, h: u32, ox: i32, oy: i32) {
        buffer.draw(&mut self.fonts, &mut self.cache, CtColor::rgb(255, 255, 255), |x, y, gw, gh, c| {
            let a = c.a();
            if a == 0 {
                return;
            }
            for yy in 0..gh as i32 {
                for xx in 0..gw as i32 {
                    let (px, py) = (x + xx + ox, y + yy + oy);
                    if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                        let m = &mut mask[(py as u32 * w + px as u32) as usize];
                        *m = (*m).max(a);
                    }
                }
            }
        });
    }

    /// 横書きの文字のマスク(余白 `pad` 付き)
    fn horizontal_mask(&mut self, s: &TextStyle, size: f32, pad: i32) -> Option<(Vec<u8>, u32, u32)> {
        let line_height = (size * 1.2 + s.spacing_y).max(1.0);
        let attrs = self.attrs(s, size, s.spacing_x);
        let align = match s.align.rem_euclid(3) {
            0 => Align::Left,
            1 => Align::Center,
            _ => Align::Right,
        };
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, line_height));
        buffer.set_size(None, None);
        buffer.set_text(&s.text, &attrs, Shaping::Advanced, Some(align));
        buffer.shape_until_scroll(&mut self.fonts, false);
        // 行揃えのため、最も長い行の幅をバッファ幅にして再レイアウトする
        let text_w = buffer.layout_runs().map(|r| r.line_w).fold(0.0f32, f32::max).ceil();
        let text_h = buffer.layout_runs().map(|r| r.line_top + r.line_height).fold(0.0f32, f32::max).ceil();
        if text_w <= 0.0 || text_h <= 0.0 {
            return None;
        }
        buffer.set_size(Some(text_w), None);
        buffer.shape_until_scroll(&mut self.fonts, false);

        let w = (text_w as i32 + pad * 2).clamp(1, MAX_SIZE as i32) as u32;
        let h = (text_h as i32 + pad * 2).clamp(1, MAX_SIZE as i32) as u32;
        let mut mask = vec![0u8; (w * h) as usize];
        self.draw_buffer(&mut buffer, &mut mask, w, h, pad, pad);
        Some((mask, w, h))
    }

    /// 縦書きの文字のマスク。各行を 1 列とし、右の列から左へ並べる。
    /// 字間は spacing_x、列の間は spacing_y を使う
    fn vertical_mask(&mut self, s: &TextStyle, size: f32, pad: i32) -> Option<(Vec<u8>, u32, u32)> {
        let k = (s.align - 9).clamp(0, 8);
        let vjust = (k % 3) as f32;
        let char_h = (size * 1.1 + s.spacing_x).max(1.0);
        let col_w = (size * 1.2 + s.spacing_y).max(1.0).ceil();
        let attrs = self.attrs(s, size, 0.0);
        // 1 文字ずつ改行して中央揃えにすると、縦に並んだ 1 列になる
        let mut columns = Vec::new();
        for line in s.text.lines() {
            let text: String = line.chars().map(vertical_form).map(String::from).collect::<Vec<_>>().join("\n");
            let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, char_h));
            buffer.set_size(Some(col_w), None);
            buffer.set_text(&text, &attrs, Shaping::Advanced, Some(Align::Center));
            buffer.shape_until_scroll(&mut self.fonts, false);
            let col_h = if line.is_empty() { 0.0 } else { (line.chars().count() as f32 * char_h).ceil() };
            columns.push((buffer, col_h));
        }
        let text_h = columns.iter().map(|(_, h)| *h).fold(0.0f32, f32::max);
        if columns.is_empty() || text_h <= 0.0 {
            return None;
        }
        let text_w = col_w * columns.len() as f32;
        let w = (text_w as i32 + pad * 2).clamp(1, MAX_SIZE as i32) as u32;
        let h = (text_h as i32 + pad * 2).clamp(1, MAX_SIZE as i32) as u32;
        let mut mask = vec![0u8; (w * h) as usize];
        for (i, (buffer, col_h)) in columns.iter_mut().enumerate() {
            let x = pad + (text_w - col_w * (i as f32 + 1.0)) as i32;
            // 列の中の揃え(上寄・中央・下寄)
            let y = pad + ((text_h - *col_h) * vjust / 2.0) as i32;
            self.draw_buffer(buffer, &mut mask, w, h, x, y);
        }
        Some((mask, w, h))
    }
}

/// 縦書きで向きの変わる記号を、縦書き用の文字(Unicode の縦書き形)に置き換える
fn vertical_form(c: char) -> char {
    match c {
        '、' => '︑',
        '。' => '︒',
        '，' | ',' => '︐',
        '「' => '﹁',
        '」' => '﹂',
        '『' => '﹃',
        '』' => '﹄',
        '（' | '(' => '︵',
        '）' | ')' => '︶',
        '【' => '︻',
        '】' => '︼',
        '〔' => '︹',
        '〕' => '︺',
        '［' | '[' => '﹇',
        '］' | ']' => '﹈',
        '｛' | '{' => '︷',
        '｝' | '}' => '︸',
        '〈' => '︿',
        '〉' => '﹀',
        '《' => '︽',
        '》' => '︾',
        'ー' | '―' | '—' | '－' => '︱',
        '…' => '︙',
        '‥' => '︰',
        '～' | '〜' => '≀',
        '：' | ':' => '︓',
        '；' | ';' => '︔',
        '！' => '︕',
        '？' => '︖',
        c => c,
    }
}

fn shift(mask: &[u8], w: u32, h: u32, dx: i32, dy: i32) -> Vec<u8> {
    let mut out = vec![0u8; mask.len()];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let (sx, sy) = (x - dx, y - dy);
            if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                out[(y as u32 * w + x as u32) as usize] = mask[(sy as u32 * w + sx as u32) as usize];
            }
        }
    }
    out
}

/// 円形の範囲で最大値を取る(縁取り用)
fn dilate(mask: &[u8], w: u32, h: u32, r: i32) -> Vec<u8> {
    let offsets: Vec<(i32, i32)> = (-r..=r)
        .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
        .filter(|(dx, dy)| dx * dx + dy * dy <= r * r + r)
        .collect();
    let mut out = vec![0u8; mask.len()];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut m = 0u8;
            for &(dx, dy) in &offsets {
                let (sx, sy) = (x + dx, y + dy);
                if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                    m = m.max(mask[(sy as u32 * w + sx as u32) as usize]);
                    if m == 255 {
                        break;
                    }
                }
            }
            out[(y as u32 * w + x as u32) as usize] = m;
        }
    }
    out
}

// ------------------------------------------------------------------ 図形

#[derive(Clone, Debug, PartialEq)]
pub struct ShapeStyle {
    /// 1: 円 / 2: 四角形 / 3: 三角形 / 4: 五角形 / 5: 六角形 / 6: 星型(0: 背景は呼び出し側で処理)
    pub kind: i64,
    pub size: f32,
    /// -100〜100。正で横幅、負で高さを縮める
    pub aspect: f32,
    /// サイズの半分以上なら塗りつぶし
    pub line_width: f32,
    pub color: Color,
}

fn shape_path(kind: i64, cx: f32, cy: f32, rx: f32, ry: f32) -> Option<tiny_skia::Path> {
    use std::f32::consts::TAU;
    match kind {
        1 => tiny_skia::PathBuilder::from_oval(tiny_skia::Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0)?),
        2 => Some(tiny_skia::PathBuilder::from_rect(tiny_skia::Rect::from_xywh(cx - rx, cy - ry, rx * 2.0, ry * 2.0)?)),
        _ => {
            let (n, star) = match kind {
                3 => (3, false),
                4 => (5, false),
                5 => (6, false),
                _ => (5, true),
            };
            let count = if star { n * 2 } else { n };
            let mut pb = tiny_skia::PathBuilder::new();
            for i in 0..count {
                let a = -TAU / 4.0 + TAU * i as f32 / count as f32;
                let r = if star && i % 2 == 1 { 0.4 } else { 1.0 };
                let (x, y) = (cx + a.cos() * rx * r, cy + a.sin() * ry * r);
                if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) }
            }
            pb.close();
            pb.finish()
        }
    }
}

pub fn render_shape(s: &ShapeStyle) -> Option<RasterImage> {
    let aspect = (s.aspect / 100.0).clamp(-1.0, 1.0);
    let (sx, sy) = if aspect >= 0.0 { (1.0 - aspect, 1.0) } else { (1.0, 1.0 + aspect) };
    let w = (s.size * sx).round().clamp(1.0, MAX_SIZE as f32) as u32;
    let h = (s.size * sy).round().clamp(1.0, MAX_SIZE as f32) as u32;
    if s.size < 1.0 {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    let (cx, cy, rx, ry) = (w as f32 / 2.0, h as f32 / 2.0, w as f32 / 2.0, h as f32 / 2.0);
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(255, 255, 255, 255);
    paint.anti_alias = true;
    let path = shape_path(s.kind, cx, cy, rx, ry)?;
    pixmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);

    // 枠線: 内側を同じ形で切り抜く
    let k = 1.0 - 2.0 * s.line_width / s.size;
    if s.line_width > 0.0
        && k > 0.0
        && let Some(inner) = shape_path(s.kind, cx, cy, rx * k, ry * k)
    {
        paint.blend_mode = tiny_skia::BlendMode::Clear;
        pixmap.fill_path(&inner, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
    }
    let mask: Vec<u8> = pixmap.data().chunks_exact(4).map(|p| p[3]).collect();
    Some(RasterImage::from_masks(w, h, &mask, s.color, None))
}

/// システムにあるフォントファミリー
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFamily {
    /// 保存する名前(フォントが持つ最初の名前。多くは英語名)
    pub name: String,
    /// 一覧に出す名前(日本語名などがあれば「日本語名 (英語名)」)
    pub label: String,
}

/// システムのフォントファミリーを名前順で返す(読み込みに少し時間がかかるので、起動時に別スレッドで呼ぶ)
pub fn system_font_families() -> Vec<FontFamily> {
    let fonts = FontSystem::new();
    let mut map = std::collections::BTreeMap::new();
    for face in fonts.db().faces() {
        let Some((name, _)) = face.families.first() else { continue };
        // 英語以外(日本語など)の名前があれば併記する
        let local = face.families.iter().map(|(n, _)| n).find(|n| !n.is_ascii() && *n != name);
        let label = match local {
            Some(l) => format!("{l} ({name})"),
            None => name.clone(),
        };
        map.entry(name.clone()).or_insert(label);
    }
    let mut v: Vec<FontFamily> = map.into_iter().map(|(name, label)| FontFamily { name, label }).collect();
    v.sort_by_key(|f| f.label.to_lowercase());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_text_and_decorations() {
        let mut r = TextRasterizer::new();
        let style = |align: i64, decoration: i64, text: &str| TextStyle {
            text: text.into(),
            size: 40.0,
            font: String::new(),
            color: Color::WHITE,
            color2: Color { r: 255, g: 0, b: 0 },
            decoration,
            bold: false,
            italic: false,
            align,
            spacing_x: 0.0,
            spacing_y: 0.0,
        };
        // 横書き 1 行は横長、縦書き 1 列は縦長
        let h = r.render(&style(0, 0, "あいうえお")).unwrap();
        assert!(h.width > h.height * 3);
        let v = r.render(&style(9, 0, "あいうえお")).unwrap();
        assert!(v.height > v.width * 3, "{}x{}", v.width, v.height);
        // 縦書き 2 行 = 2 列(1 列の約 2 倍の幅)
        let v2 = r.render(&style(9, 0, "あいうえお\nかき")).unwrap();
        assert!(v2.width as f32 > v.width as f32 * 1.8 && v2.height == v.height);
        // 基準点: 上寄[右] = 右上、中央[中] = 中央、下寄[左] = 左下
        assert_eq!(v.pivot, [v.width as f32, 0.0]);
        let c = r.render(&style(13, 0, "あい")).unwrap();
        assert_eq!(c.pivot, [c.width as f32 / 2.0, c.height as f32 / 2.0]);
        let bl = r.render(&style(17, 0, "あい")).unwrap();
        assert_eq!(bl.pivot, [0.0, bl.height as f32]);
        // 2 列目(短い列)の揃え: 上寄なら上端、下寄なら下端に文字がある
        let has_ink = |img: &RasterImage, x0: u32, x1: u32, y0: u32, y1: u32| {
            (y0..y1).any(|y| (x0..x1).any(|x| img.rgba[((y * img.width + x) * 4 + 3) as usize] > 128))
        };
        let top = r.render(&style(9, 0, "あいうえお\nか")).unwrap();
        let bottom = r.render(&style(11, 0, "あいうえお\nか")).unwrap();
        let (half, hh) = (top.width / 2, top.height);
        assert!(has_ink(&top, 0, half, 0, hh / 4) && !has_ink(&top, 0, half, hh * 3 / 4, hh));
        assert!(has_ink(&bottom, 0, half, hh * 3 / 4, hh) && !has_ink(&bottom, 0, half, 0, hh / 4));
        // 縦書き用の記号に置き換わる
        assert_eq!(vertical_form('「'), '﹁');
        assert_eq!(vertical_form('ー'), '︱');

        // 文字装飾: 縁取りは文字の周りに装飾色(赤)のピクセルができ、標準には無い
        let red = |img: &RasterImage| img.rgba.chunks(4).any(|p| p[3] > 200 && p[0] > 200 && p[1] < 60);
        assert!(!red(&r.render(&style(0, 0, "あ")).unwrap()));
        for deco in [1, 3, 4] {
            assert!(red(&r.render(&style(0, deco, "あ")).unwrap()), "装飾 {deco}");
        }
        // 縦書きにも装飾がかかる
        assert!(red(&r.render(&style(9, 3, "あい")).unwrap()));
    }

    #[test]
    fn font_families() {
        let v = system_font_families();
        // 名前の重複が無く、描画側の名前の照合に使える
        let mut names: Vec<&str> = v.iter().map(|f| f.name.as_str()).collect();
        names.dedup();
        assert_eq!(names.len(), v.len());
        let r = TextRasterizer::new();
        if let Some(f) = v.first() {
            assert!(r.has_family(&f.name));
        }
    }

    #[test]
    fn shape_basic() {
        let img = render_shape(&ShapeStyle { kind: 1, size: 100.0, aspect: 0.0, line_width: 4000.0, color: Color::WHITE }).unwrap();
        assert_eq!((img.width, img.height), (100, 100));
        let a = |x: u32, y: u32| img.rgba[((y * 100 + x) * 4 + 3) as usize];
        assert_eq!(a(50, 50), 255);
        assert_eq!(a(0, 0), 0);

        // 枠線のみ: 中心は抜けている
        let ring = render_shape(&ShapeStyle { kind: 2, size: 100.0, aspect: 0.0, line_width: 10.0, color: Color::WHITE }).unwrap();
        assert_eq!(ring.rgba[((50 * 100 + 50) * 4 + 3) as usize], 0);
        assert_eq!(ring.rgba[((50 * 100 + 2) * 4 + 3) as usize], 255);

        // 縦横比
        let tall = render_shape(&ShapeStyle { kind: 2, size: 100.0, aspect: 50.0, line_width: 4000.0, color: Color::WHITE }).unwrap();
        assert_eq!((tall.width, tall.height), (50, 100));
    }

    #[test]
    fn text_renders_japanese() {
        let mut r = TextRasterizer::new();
        let style = TextStyle {
            text: "日本語テキスト\n2行目".into(),
            size: 40.0,
            font: "存在しないフォント".into(),
            color: Color::WHITE,
            color2: Color::default(),
            decoration: 3,
            bold: false,
            italic: false,
            align: 4,
            spacing_x: 0.0,
            spacing_y: 0.0,
        };
        let img = r.render(&style).unwrap();
        assert!(img.width > 100 && img.height > 80, "{}x{}", img.width, img.height);
        let covered = img.rgba.chunks_exact(4).filter(|p| p[3] > 128).count();
        assert!(covered > 500, "グリフが描画されていない: {covered}");
        assert_eq!(img.pivot, [img.width as f32 / 2.0, img.height as f32 / 2.0]);
    }
}
