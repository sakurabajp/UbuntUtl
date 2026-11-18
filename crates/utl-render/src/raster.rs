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
        let spans = parse_spans(s);
        if spans.iter().all(|sp| sp.text.trim().is_empty()) || s.size < 1.0 {
            return None;
        }
        // 装飾の幅は、いちばん大きい文字に合わせる
        let size = spans.iter().map(|sp| sp.size).fold(s.size, f32::max).min(1000.0);
        let pad = match s.decoration {
            1 | 2 => (size / 16.0).ceil().max(1.0),
            3 => (size / 12.0).ceil().max(1.0),
            4 => (size / 24.0).ceil().max(1.0),
            _ => 0.0,
        } as i32
            + 1;
        let vertical = s.align >= 9;
        let (front, w, h) = self.layout_rgba(s, &spans, pad, vertical, false)?;
        // 装飾(影・縁)は、同じ配置で装飾色(color2)で描いた絵から作る
        let back = match s.decoration {
            1..=4 => {
                let (src, _, _) = self.layout_rgba(s, &spans, pad, vertical, true)?;
                Some(match s.decoration {
                    1 | 2 => {
                        let off = pad - 1;
                        let mut shadow = shift_rgba(&src, w, h, off, off);
                        if s.decoration == 2 {
                            shadow.chunks_mut(4).for_each(|p| p[3] /= 2);
                        }
                        shadow
                    }
                    _ => dilate_rgba(&src, w, h, pad - 1),
                })
            }
            _ => None,
        };
        let rgba = compose(&front, back.as_deref(), s.color);
        let mut img = RasterImage { width: w, height: h, rgba, pivot: [0.0; 2] };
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

    /// 範囲 `sp` の書式。`decoration_color` なら文字色の代わりに装飾色で塗る
    fn span_attrs<'a>(&self, sp: &'a Span, metrics: Metrics, letter_spacing: f32, decoration_color: bool) -> Attrs<'a> {
        // Windows のフォント名(MS UI Gothic 等)が無い場合はシステムの既定サンセリフ
        let family = if self.has_family(&sp.font) { Family::Name(&sp.font) } else { Family::SansSerif };
        let c = if decoration_color { sp.color2 } else { sp.color };
        let mut attrs =
            Attrs::new().family(family).metrics(metrics).letter_spacing(letter_spacing / sp.size).color(CtColor::rgb(c.r, c.g, c.b));
        if sp.bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        if sp.italic {
            attrs = attrs.style(Style::Italic);
        }
        attrs
    }

    fn layout_rgba(&mut self, s: &TextStyle, spans: &[Span], pad: i32, vertical: bool, deco: bool) -> Option<(Vec<u8>, u32, u32)> {
        if vertical { self.vertical_rgba(s, spans, pad, deco) } else { self.horizontal_rgba(s, spans, pad, deco) }
    }

    /// バッファの文字を、RGBA(幅 w)の (ox, oy) の位置に、文字ごとの色で描く
    fn draw_rgba(&mut self, buffer: &mut Buffer, img: &mut [u8], w: u32, h: u32, ox: i32, oy: i32) {
        buffer.draw(&mut self.fonts, &mut self.cache, CtColor::rgb(255, 255, 255), |x, y, gw, gh, c| {
            let a = c.a();
            if a == 0 {
                return;
            }
            for yy in 0..gh as i32 {
                for xx in 0..gw as i32 {
                    let (px, py) = (x + xx + ox, y + yy + oy);
                    if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h {
                        let i = ((py as u32 * w + px as u32) * 4) as usize;
                        if a > img[i + 3] {
                            img[i..i + 4].copy_from_slice(&[c.r(), c.g(), c.b(), a]);
                        }
                    }
                }
            }
        });
    }

    /// 横書き(余白 `pad` 付き)
    fn horizontal_rgba(&mut self, s: &TextStyle, spans: &[Span], pad: i32, deco: bool) -> Option<(Vec<u8>, u32, u32)> {
        let metrics = |size: f32| Metrics::new(size, (size * 1.2 + s.spacing_y).max(1.0));
        let rich: Vec<(&str, Attrs)> =
            spans.iter().map(|sp| (sp.text.as_str(), self.span_attrs(sp, metrics(sp.size), s.spacing_x, deco))).collect();
        let base = self.span_attrs(&spans[0], metrics(s.size), s.spacing_x, deco);
        let align = match s.align.rem_euclid(3) {
            0 => Align::Left,
            1 => Align::Center,
            _ => Align::Right,
        };
        let mut buffer = Buffer::new(&mut self.fonts, metrics(s.size));
        buffer.set_size(None, None);
        buffer.set_rich_text(rich.iter().map(|(t, a)| (*t, a.clone())), &base, Shaping::Advanced, Some(align));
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
        let mut img = vec![0u8; (w * h * 4) as usize];
        self.draw_rgba(&mut buffer, &mut img, w, h, pad, pad);
        Some((img, w, h))
    }

    /// 縦書き。各行を 1 列とし、右の列から左へ並べる。字間は spacing_x、列の間は spacing_y を使う
    fn vertical_rgba(&mut self, s: &TextStyle, spans: &[Span], pad: i32, deco: bool) -> Option<(Vec<u8>, u32, u32)> {
        let k = (s.align - 9).clamp(0, 8);
        let vjust = (k % 3) as f32;
        let metrics = |size: f32| Metrics::new(size, (size * 1.1 + s.spacing_x).max(1.0));
        // 行(= 列)ごとに、(文字, 範囲) の並びに分ける
        let mut cols: Vec<Vec<(String, &Span)>> = vec![Vec::new()];
        for sp in spans {
            for c in sp.text.chars() {
                if c == '\n' {
                    cols.push(Vec::new());
                } else if c != '\r' {
                    cols.last_mut().unwrap().push((vertical_form(c).to_string(), sp));
                }
            }
        }
        // 1 文字ずつ改行して中央揃えにすると、縦に並んだ 1 列になる
        let mut columns = Vec::new();
        for col in &cols {
            let col_size = col.iter().map(|(_, sp)| sp.size).fold(0.0f32, f32::max);
            let col_w = ((if col_size > 0.0 { col_size } else { s.size }) * 1.2 + s.spacing_y).max(1.0).ceil();
            let mut rich: Vec<(&str, Attrs)> = Vec::new();
            for (i, (ch, sp)) in col.iter().enumerate() {
                let a = self.span_attrs(sp, metrics(sp.size), 0.0, deco);
                if i > 0 {
                    rich.push(("\n", a.clone()));
                }
                rich.push((ch.as_str(), a));
            }
            let base = self.span_attrs(&spans[0], metrics(s.size), 0.0, deco);
            let mut buffer = Buffer::new(&mut self.fonts, metrics(s.size));
            buffer.set_size(Some(col_w), None);
            buffer.set_rich_text(rich.iter().map(|(t, a)| (*t, a.clone())), &base, Shaping::Advanced, Some(Align::Center));
            buffer.shape_until_scroll(&mut self.fonts, false);
            let col_h = if col.is_empty() {
                0.0
            } else {
                buffer.layout_runs().map(|r| r.line_top + r.line_height).fold(0.0f32, f32::max).ceil()
            };
            columns.push((buffer, col_w, col_h));
        }
        let text_h = columns.iter().map(|c| c.2).fold(0.0f32, f32::max);
        let text_w: f32 = columns.iter().map(|c| c.1).sum();
        if text_h <= 0.0 {
            return None;
        }
        let w = (text_w as i32 + pad * 2).clamp(1, MAX_SIZE as i32) as u32;
        let h = (text_h as i32 + pad * 2).clamp(1, MAX_SIZE as i32) as u32;
        let mut img = vec![0u8; (w * h * 4) as usize];
        let mut right = text_w;
        for (buffer, col_w, col_h) in columns.iter_mut() {
            right -= *col_w;
            // 列の中の揃え(上寄・中央・下寄)
            let y = pad + ((text_h - *col_h) * vjust / 2.0) as i32;
            self.draw_rgba(buffer, &mut img, w, h, pad + right as i32, y);
        }
        Some((img, w, h))
    }
}

/// テキスト制御文字で区切った範囲(この範囲の書式)
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub size: f32,
    pub font: String,
    pub bold: bool,
    pub italic: bool,
    pub color: Color,
    pub color2: Color,
}

/// AviUtl のテキスト制御文字を解釈して、書式ごとの範囲に分ける。
/// - `<#RRGGBB>` 文字色、`<#RRGGBB,RRGGBB>` 文字色と装飾色、`<#>` 元の色に戻す
/// - `<sN>` 大きさ、`<sN,フォント>`、`<sN,フォント,B|I|BI>`(大きさは省略可)、`<s>` 元に戻す
/// - `<rN>`(表示速度)・`<wN>`(待機)・`<cN>`(消去)・`<pX,Y>`(位置)は未対応で、表示もしない
/// - それ以外の `<…>` はそのまま文字として表示する
pub fn parse_spans(s: &TextStyle) -> Vec<Span> {
    let base = Span { text: String::new(), size: s.size, font: s.font.clone(), bold: s.bold, italic: s.italic, color: s.color, color2: s.color2 };
    let mut cur = base.clone();
    let mut out: Vec<Span> = Vec::new();
    let mut text = String::new();
    let flush = |out: &mut Vec<Span>, text: &mut String, cur: &Span| {
        if !text.is_empty() {
            out.push(Span { text: std::mem::take(text), ..cur.clone() });
        }
    };
    let mut rest = s.text.as_str();
    while let Some(i) = rest.find('<') {
        text.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('>').and_then(|j| apply_tag(&after[..j], &base, &cur).map(|next| (j, next))) {
            Some((j, next)) => {
                if next != cur {
                    flush(&mut out, &mut text, &cur);
                    cur = next;
                }
                rest = &after[j + 1..];
            }
            None => {
                text.push('<');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    flush(&mut out, &mut text, &cur);
    if out.is_empty() {
        out.push(base);
    }
    out
}

/// テキスト中の制御文字の認識結果(入力欄の下に表示して、書き間違いに気付けるようにする)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagReport {
    /// 色(`<#…>`)・大きさ/フォント(`<s…>`)・未対応で取り除いたもの(`<r>` など)の数
    pub colors: usize,
    pub sizes: usize,
    pub ignored: usize,
    /// 制御文字に見えるが解釈できなかったもの(`<#zz>` など)
    pub invalid: Vec<String>,
    /// 全角の「＜」「＃」などで書かれていて、制御文字にならないもの
    pub fullwidth: Vec<String>,
}

pub fn tag_report(text: &str) -> TagReport {
    let base = Span { text: String::new(), size: 34.0, font: String::new(), bold: false, italic: false, color: Color::WHITE, color2: Color::default() };
    let mut r = TagReport::default();
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('>') else { break };
        let tag = &after[..j];
        match apply_tag(tag, &base, &base) {
            Some(_) if tag.starts_with('#') => r.colors += 1,
            Some(_) if tag.starts_with('s') => r.sizes += 1,
            Some(_) => r.ignored += 1,
            None if tag.starts_with('#') || tag.starts_with('s') => r.invalid.push(format!("<{tag}>")),
            None => {}
        }
        rest = &after[j + 1..];
    }
    // 日本語入力のまま打った全角の制御文字(＜＃…＞、＜ｓ…＞ など)
    let mut rest = text;
    while let Some(i) = rest.find(['＜', '<']) {
        let open = rest[i..].chars().next().unwrap();
        let after = &rest[i + open.len_utf8()..];
        let Some(j) = after.find(['＞', '>']) else { break };
        let tag = &after[..j];
        let close = after[j..].chars().next().unwrap();
        let has_fullwidth = open == '＜' || close == '＞' || tag.chars().any(|c| ('！'..='～').contains(&c));
        let looks_like_tag = tag.starts_with(['#', '＃', 's', 'ｓ']);
        if has_fullwidth && looks_like_tag && j <= 40 {
            r.fullwidth.push(format!("{open}{tag}{close}"));
        }
        rest = &after[j..];
    }
    r
}

/// 制御文字 1 つ(`<` `>` の中身)を適用した書式。制御文字でなければ None
fn apply_tag(tag: &str, base: &Span, cur: &Span) -> Option<Span> {
    let mut next = cur.clone();
    if let Some(v) = tag.strip_prefix('#') {
        if v.is_empty() {
            next.color = base.color;
            next.color2 = base.color2;
            return Some(next);
        }
        let mut it = v.split(',');
        next.color = Color::parse_hex(it.next()?)?;
        if let Some(c2) = it.next() {
            next.color2 = Color::parse_hex(c2)?;
        }
        return it.next().is_none().then_some(next);
    }
    if let Some(v) = tag.strip_prefix('s') {
        if v.is_empty() {
            (next.size, next.bold, next.italic) = (base.size, base.bold, base.italic);
            next.font = base.font.clone();
            return Some(next);
        }
        let parts: Vec<&str> = v.splitn(3, ',').collect();
        let size = parts[0].trim();
        if !size.is_empty() {
            next.size = size.parse::<f32>().ok()?.clamp(1.0, 1000.0);
        }
        if let Some(f) = parts.get(1).map(|f| f.trim()).filter(|f| !f.is_empty()) {
            next.font = f.to_string();
        }
        if let Some(st) = parts.get(2).map(|s| s.trim()) {
            if !st.chars().all(|c| matches!(c, 'B' | 'I')) {
                return None;
            }
            next.bold = st.contains('B');
            next.italic = st.contains('I');
        }
        return Some(next);
    }
    // 表示速度・待機・消去・位置: 書式は変えず、文字としても出さない
    let mut chars = tag.chars();
    let first = chars.next()?;
    let args = chars.as_str();
    let numeric = !args.is_empty() || first == 'c';
    if matches!(first, 'r' | 'w' | 'c' | 'p') && numeric && args.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '+' | '-' | '*')) {
        return Some(next);
    }
    None
}

/// 文字色の絵の下に装飾の絵を重ねる(ストレートアルファ)。透明部分の色は `fill` で埋めて、縁の黒ずみを防ぐ
fn compose(front: &[u8], back: Option<&[u8]>, fill: Color) -> Vec<u8> {
    let mut out = Vec::with_capacity(front.len());
    for (i, f) in front.chunks(4).enumerate() {
        let a1 = f[3] as f32 / 255.0;
        let (rgb, a) = match back {
            Some(b) => {
                let b = &b[i * 4..i * 4 + 4];
                let a2 = b[3] as f32 / 255.0 * (1.0 - a1);
                let a = a1 + a2;
                if a <= 0.0 {
                    ([fill.r, fill.g, fill.b], 0.0)
                } else {
                    let mix = |k: usize| ((f[k] as f32 * a1 + b[k] as f32 * a2) / a).round() as u8;
                    ([mix(0), mix(1), mix(2)], a)
                }
            }
            None if a1 > 0.0 => ([f[0], f[1], f[2]], a1),
            None => ([fill.r, fill.g, fill.b], 0.0),
        };
        out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], (a * 255.0).round() as u8]);
    }
    out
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

fn shift_rgba(img: &[u8], w: u32, h: u32, dx: i32, dy: i32) -> Vec<u8> {
    let mut out = vec![0u8; img.len()];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let (sx, sy) = (x - dx, y - dy);
            if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                let (d, s) = (((y as u32 * w + x as u32) * 4) as usize, ((sy as u32 * w + sx as u32) * 4) as usize);
                out[d..d + 4].copy_from_slice(&img[s..s + 4]);
            }
        }
    }
    out
}

/// 円形の範囲で、最も不透明な画素の色とアルファを取る(縁取り用)
fn dilate_rgba(img: &[u8], w: u32, h: u32, r: i32) -> Vec<u8> {
    let offsets: Vec<(i32, i32)> = (-r..=r)
        .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
        .filter(|(dx, dy)| dx * dx + dy * dy <= r * r + r)
        .collect();
    let mut out = vec![0u8; img.len()];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut best: Option<usize> = None;
            for &(dx, dy) in &offsets {
                let (sx, sy) = (x + dx, y + dy);
                if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                    let s = ((sy as u32 * w + sx as u32) * 4) as usize;
                    if img[s + 3] > best.map_or(0, |b| img[b + 3]) {
                        best = Some(s);
                        if img[s + 3] == 255 {
                            break;
                        }
                    }
                }
            }
            if let Some(s) = best {
                let d = ((y as u32 * w + x as u32) * 4) as usize;
                out[d..d + 4].copy_from_slice(&img[s..s + 4]);
            }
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

    fn plain(text: &str) -> TextStyle {
        TextStyle {
            text: text.into(),
            size: 40.0,
            font: "F".into(),
            color: Color::WHITE,
            color2: Color::default(),
            decoration: 0,
            bold: false,
            italic: false,
            align: 0,
            spacing_x: 0.0,
            spacing_y: 0.0,
        }
    }

    #[test]
    fn control_tags() {
        let red = Color { r: 255, g: 0, b: 0 };
        let blue = Color { r: 0, g: 0, b: 255 };
        let sp = parse_spans(&plain("あ<#ff0000>い<s120>う<#>え<s>お"));
        let summary: Vec<(&str, f32, Color)> = sp.iter().map(|s| (s.text.as_str(), s.size, s.color)).collect();
        assert_eq!(
            summary,
            vec![("あ", 40.0, Color::WHITE), ("い", 40.0, red), ("う", 120.0, red), ("え", 120.0, Color::WHITE), ("お", 40.0, Color::WHITE)]
        );
        // 装飾色・フォント・太字斜体
        let sp = parse_spans(&plain("<#ff0000,0000ff><s,Noto Sans,BI>x<s60,G>y"));
        assert_eq!((sp[0].color, sp[0].color2, sp[0].size, sp[0].font.as_str(), sp[0].bold, sp[0].italic), (red, blue, 40.0, "Noto Sans", true, true));
        assert_eq!((sp[1].size, sp[1].font.as_str(), sp[1].bold), (60.0, "G", true));
        // 未対応の制御文字は消え、制御文字でないものはそのまま
        let text: String = parse_spans(&plain("a<r10>b<w5>c<c>d<p+10,-5>e <b>f<#zz>g<s1x>h<")).iter().map(|s| s.text.clone()).collect();
        assert_eq!(text, "abcde <b>f<#zz>g<s1x>h<");
        // 制御文字だけのテキストは描かない
        let mut r = TextRasterizer::new();
        assert!(r.render(&plain("<#ff0000><s80>")).is_none());

        // 描画: 赤い部分と白い部分があり、大きい文字の分だけ背が高くなる
        let small = r.render(&plain("あい")).unwrap();
        let img = r.render(&plain("あ<#ff0000>い")).unwrap();
        let has = |img: &RasterImage, c: [u8; 3]| img.rgba.chunks(4).any(|p| p[3] > 200 && p[..3] == c);
        assert!(has(&img, [255, 255, 255]) && has(&img, [255, 0, 0]));
        let big = r.render(&plain("あ<s120>い")).unwrap();
        assert!(big.height as f32 > small.height as f32 * 2.0, "{} vs {}", big.height, small.height);
        // 縁取りの色も範囲ごとに変わる
        let mut st = plain("あ<#ffffff,0000ff>い");
        st.decoration = 3;
        st.color2 = red;
        let img = r.render(&st).unwrap();
        assert!(has(&img, [255, 0, 0]) && has(&img, [0, 0, 255]));
        // 縦書きでも効く
        let mut st = plain("あ<#ff0000>い<s100>う");
        st.align = 9;
        let img = r.render(&st).unwrap();
        assert!(has(&img, [255, 0, 0]) && img.height > img.width);
    }

    #[test]
    fn tag_report_finds_mistakes() {
        let r = tag_report("a<#ff0000>b<s80>c<s>d<#>e<r5>f<#zz>g＜＃ｆｆ００００＞h<＃ff0000>i<sみ>");
        assert_eq!((r.colors, r.sizes, r.ignored), (2, 2, 1));
        assert_eq!(r.invalid, vec!["<#zz>".to_string(), "<sみ>".to_string()]);
        assert_eq!(r.fullwidth, vec!["＜＃ｆｆ００００＞".to_string(), "<＃ff0000>".to_string()]);
        assert_eq!(tag_report("普通の文字 <b> 1 < 2"), TagReport::default());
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
