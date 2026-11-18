// オブジェクトをキャンバス(Rgba16Float, リニア, 乗算済みアルファ)へ描き込むシェーダ。

struct Draw {
    canvas: vec2<f32>,  // キャンバスサイズ(px)
    pos: vec2<f32>,     // 基準点のキャンバス座標(左上原点, px)
    size: vec2<f32>,    // 拡大後の画像サイズ(px)
    pivot: vec2<f32>,   // 拡大後の画像内の基準点(px)
    rot: vec2<f32>,     // (cos, sin)
    opacity: f32,
    _pad: f32,
};

@group(0) @binding(0) var<uniform> d: Draw;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VOut {
    let uv = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let local = uv * d.size - d.pivot;
    let r = vec2<f32>(local.x * d.rot.x - local.y * d.rot.y, local.x * d.rot.y + local.y * d.rot.x);
    let p = d.pos + r;
    var o: VOut;
    o.pos = vec4<f32>(p.x / d.canvas.x * 2.0 - 1.0, 1.0 - p.y / d.canvas.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

// テクスチャは sRGB(ストレートアルファ)。サンプル時にリニアへ変換される
fn premultiplied(uv: vec2<f32>) -> vec4<f32> {
    let c = textureSample(tex, samp, uv);
    let a = c.a * d.opacity;
    return vec4<f32>(c.rgb * a, a);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return premultiplied(in.uv);
}

// 比較(暗)用: 透明部分が結果に影響しないよう白に寄せてから min を取る
@fragment
fn fs_darken(in: VOut) -> @location(0) vec4<f32> {
    let p = premultiplied(in.uv);
    return vec4<f32>(p.rgb + vec3<f32>(1.0 - p.a), p.a);
}

// フィルタ効果を通した画像(Rgba16Float・リニア・乗算済みアルファ)用
@fragment
fn fs_premul(in: VOut) -> @location(0) vec4<f32> {
    return textureSample(tex, samp, in.uv) * d.opacity;
}

@fragment
fn fs_darken_premul(in: VOut) -> @location(0) vec4<f32> {
    let p = textureSample(tex, samp, in.uv) * d.opacity;
    return vec4<f32>(p.rgb + vec3<f32>(1.0 - p.a), p.a);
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
