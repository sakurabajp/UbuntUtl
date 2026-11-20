// オブジェクトをキャンバス(Rgba16Float, リニア, 乗算済みアルファ)へ描き込むシェーダ。

struct Draw {
    matrix: mat4x4<f32>, // 画像の (u, v, 0, 1) → クリップ座標(遠近を含む)
    opacity: f32,
    clip: f32,           // 1 = マスク(上のオブジェクト)の形で切り抜く
    mode: f32,           // 下地を読む合成モード(.exo の blend 値)
    opaque: f32,         // 1 = 画像のアルファを無視する
};

@group(0) @binding(0) var<uniform> d: Draw;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;
// クリッピング用のマスクと、下地を読む合成モード用のキャンバスの写し
@group(2) @binding(0) var mask_tex: texture_2d<f32>;
@group(2) @binding(1) var backdrop_tex: texture_2d<f32>;

// clip: 1 = マスクの形で切り抜く / 2 = マスクの形を抜く(反転。部分フィルタ)
fn apply_mask(c: vec4<f32>, pos: vec4<f32>) -> vec4<f32> {
    if d.clip > 1.5 {
        return c * (1.0 - textureLoad(mask_tex, vec2<i32>(pos.xy), 0).a);
    }
    if d.clip > 0.5 {
        return c * textureLoad(mask_tex, vec2<i32>(pos.xy), 0).a;
    }
    return c;
}

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VOut {
    let uv = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    var o: VOut;
    // w に奥行きが入るので、テクスチャは遠近に合わせて補間される
    o.pos = d.matrix * vec4<f32>(uv, 0.0, 1.0);
    o.uv = uv;
    return o;
}

// テクスチャは sRGB(ストレートアルファ)。サンプル時にリニアへ変換される
fn premultiplied(uv: vec2<f32>) -> vec4<f32> {
    let c = textureSample(tex, samp, uv);
    let a = select(c.a, 1.0, d.opaque > 0.5) * d.opacity;
    return vec4<f32>(c.rgb * a, a);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return apply_mask(premultiplied(in.uv), in.pos);
}

// 比較(暗)用: 透明部分が結果に影響しないよう白に寄せてから min を取る
@fragment
fn fs_darken(in: VOut) -> @location(0) vec4<f32> {
    let p = apply_mask(premultiplied(in.uv), in.pos);
    return vec4<f32>(p.rgb + vec3<f32>(1.0 - p.a), p.a);
}

// フィルタ効果を通した画像(Rgba16Float・リニア・乗算済みアルファ)用
@fragment
fn fs_premul(in: VOut) -> @location(0) vec4<f32> {
    return apply_mask(textureSample(tex, samp, in.uv) * d.opacity, in.pos);
}

@fragment
fn fs_darken_premul(in: VOut) -> @location(0) vec4<f32> {
    let p = apply_mask(textureSample(tex, samp, in.uv) * d.opacity, in.pos);
    return vec4<f32>(p.rgb + vec3<f32>(1.0 - p.a), p.a);
}

// ---- 下地を読む合成モード(W3C Compositing の式。色の計算はガンマ空間で行う) ----

fn lum(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.3, 0.59, 0.11));
}

fn clip_color(c: vec3<f32>) -> vec3<f32> {
    let l = lum(c);
    let n = min(c.r, min(c.g, c.b));
    let x = max(c.r, max(c.g, c.b));
    var r = c;
    if n < 0.0 {
        r = l + (r - l) * l / max(l - n, 1e-6);
    }
    if x > 1.0 {
        r = l + (r - l) * (1.0 - l) / max(x - l, 1e-6);
    }
    return r;
}

fn set_lum(c: vec3<f32>, l: f32) -> vec3<f32> {
    return clip_color(c + (l - lum(c)));
}

fn hard_light(cb: vec3<f32>, cs: vec3<f32>) -> vec3<f32> {
    let multiply = cb * 2.0 * cs;
    let screen = 1.0 - (1.0 - cb) * (1.0 - (2.0 * cs - 1.0));
    return select(screen, multiply, cs <= vec3<f32>(0.5));
}

fn soft_light(cb: vec3<f32>, cs: vec3<f32>) -> vec3<f32> {
    let dd = select(sqrt(cb), ((16.0 * cb - 12.0) * cb + 4.0) * cb, cb <= vec3<f32>(0.25));
    let lo = cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb);
    let hi = cb + (2.0 * cs - 1.0) * (dd - cb);
    return select(hi, lo, cs <= vec3<f32>(0.5));
}

fn blend_fn(mode: i32, cb: vec3<f32>, cs: vec3<f32>) -> vec3<f32> {
    switch mode {
        case 5: { return hard_light(cs, cb); }         // オーバーレイ
        case 8: { return set_lum(cb, lum(cs)); }       // 輝度
        case 9: { return set_lum(cs, lum(cb)); }       // 色差
        case 10: { return soft_light(cb, cs); }        // 陰影(ソフトライトで近似)
        case 11: { return hard_light(cb, cs); }        // 明暗(ハードライトで近似)
        case 12: { return abs(cb - cs); }              // 差分
        default: { return cs; }
    }
}

fn to_gamma(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn composite_backdrop(s: vec4<f32>, pos: vec4<f32>) -> vec4<f32> {
    let b = textureLoad(backdrop_tex, vec2<i32>(pos.xy), 0);
    let cs = select(vec3<f32>(0.0), s.rgb / s.a, s.a > 0.0);
    let cb = select(vec3<f32>(0.0), b.rgb / b.a, b.a > 0.0);
    let mixed = to_linear(clamp(blend_fn(i32(d.mode), to_gamma(cb), to_gamma(cs)), vec3<f32>(0.0), vec3<f32>(1.0)));
    let rgb = (1.0 - s.a) * b.rgb + (1.0 - b.a) * s.rgb + s.a * b.a * mixed;
    return vec4<f32>(rgb, s.a + b.a - s.a * b.a);
}

@fragment
fn fs_backdrop(in: VOut) -> @location(0) vec4<f32> {
    return composite_backdrop(apply_mask(premultiplied(in.uv), in.pos), in.pos);
}

@fragment
fn fs_backdrop_premul(in: VOut) -> @location(0) vec4<f32> {
    return composite_backdrop(apply_mask(textureSample(tex, samp, in.uv) * d.opacity, in.pos), in.pos);
}

// ---- キャンバス → 表示用テクスチャ(Rgba8UnormSrgb) ----

@group(0) @binding(0) var canvas: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    return vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_present(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(canvas, vec2<i32>(pos.xy), 0);
    // 背景は黒(AviUtl と同じ)
    return vec4<f32>(c.rgb, 1.0);
}

// 透明な背景のシーン: ストレートアルファにして書き出す(シーンオブジェクトの画像として使う)
@fragment
fn fs_present_alpha(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(canvas, vec2<i32>(pos.xy), 0);
    if c.a <= 0.0 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(c.rgb / c.a, c.a);
}
