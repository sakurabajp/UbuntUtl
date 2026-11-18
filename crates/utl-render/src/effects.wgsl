// フィルタ効果。作業テクスチャは Rgba16Float(リニア・乗算済みアルファ)。
// 各パスは全画面の四角形を描き、@builtin(position) のピクセル座標で処理する。

struct P {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<f32>,
    d: vec4<f32>,
};

@group(0) @binding(0) var<uniform> p: P;
// t0: フィルタ可能な入力(サンプラーで補間読み可)
@group(1) @binding(0) var t0: texture_2d<f32>;
@group(1) @binding(1) var s0: sampler;
// t1: 補助入力(距離場の座標など。textureLoad のみ)
@group(1) @binding(2) var t1: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    return vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

fn in_bounds(q: vec2<i32>, dims: vec2<u32>) -> bool {
    return q.x >= 0 && q.y >= 0 && q.x < i32(dims.x) && q.y < i32(dims.y);
}

// ---- 取り込み: 元画像(sRGB・ストレートアルファ)を余白付きの作業テクスチャへ ----
// p.a.xy = 余白(px)  p.a.z = 1 ならアルファを無視して不透明にする
@fragment
fn fs_import(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(pos.xy) - vec2<i32>(p.a.xy);
    if !in_bounds(q, textureDimensions(t0)) {
        return vec4<f32>(0.0);
    }
    let c = textureLoad(t0, q, 0);
    let a = select(c.a, 1.0, p.a.z > 0.5);
    return vec4<f32>(c.rgb * a, a);
}

// ---- 取り込み(キャンバス): 既にリニア・乗算済みなのでそのまま写す ----
@fragment
fn fs_import_premul(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(pos.xy) - vec2<i32>(p.a.xy);
    if !in_bounds(q, textureDimensions(t0)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(t0, q, 0);
}

// ---- 色調補正 ----
// p.a = (明るさ, コントラスト, 色相[度], 輝度)  p.b.x = 彩度, p.b.y = 飽和する(1/0)  ※ 100% = 1.0
fn hue_rotate(c: vec3<f32>, deg: f32) -> vec3<f32> {
    // 灰色軸 (1,1,1) まわりの回転
    let k = vec3<f32>(0.57735);
    let r = radians(deg);
    let cs = cos(r);
    let sn = sin(r);
    return c * cs + cross(k, c) * sn + k * dot(k, c) * (1.0 - cs);
}

@fragment
fn fs_color(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let src = textureLoad(t0, vec2<i32>(pos.xy), 0);
    if src.a <= 0.0 {
        return src;
    }
    // ガンマ空間で補正する(AviUtl の見た目に近づけるため)
    var c = pow(max(src.rgb / src.a, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
    let bright = p.a.x;
    if bright >= 1.0 {
        c = c + (vec3<f32>(1.0) - c) * (bright - 1.0);
    } else {
        c = c * bright;
    }
    c = (c - vec3<f32>(0.5)) * p.a.y + vec3<f32>(0.5);
    c = hue_rotate(c, p.a.z);
    c = c * p.a.w;
    let gray = dot(c, vec3<f32>(0.299, 0.587, 0.114));
    c = mix(vec3<f32>(gray), c, p.b.x);
    if p.b.y > 0.5 {
        c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        // 飽和させない: 色相を保ったまま収める
        c = max(c, vec3<f32>(0.0));
        let m = max(c.r, max(c.g, c.b));
        if m > 1.0 {
            c = c / m;
        }
    }
    return vec4<f32>(pow(c, vec3<f32>(2.2)) * src.a, src.a);
}

// ---- ぼかし(1 方向のガウシアン。縦横 2 回で使う) ----
// p.a = (方向x, 方向y, 半径px, サンプル間隔px)  p.b.x = 光の強さ(加算する明るさの倍率)
@fragment
fn fs_blur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let dir = p.a.xy;
    let radius = p.a.z;
    if radius < 0.5 {
        return textureLoad(t0, vec2<i32>(pos.xy), 0);
    }
    let step = max(p.a.w, 1.0);
    let sigma = max(radius / 2.0, 0.5);
    let n = i32(ceil(radius / step));
    var sum = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var i = -n; i <= n; i = i + 1) {
        let off = f32(i) * step;
        let w = exp(-(off * off) / (2.0 * sigma * sigma));
        sum = sum + textureSampleLevel(t0, s0, (pos.xy + dir * off) / dims, 0.0) * w;
        wsum = wsum + w;
    }
    var r = sum / wsum;
    r = vec4<f32>(r.rgb * (1.0 + p.b.x), r.a);
    return r;
}

// ---- 縁取り: Jump Flooding で「最も近い不透明ピクセル」の座標を求める ----
// 種: 不透明(α >= 0.5)なら自分の座標、それ以外は (-1, -1)
@fragment
fn fs_seed(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(t0, vec2<i32>(pos.xy), 0);
    if c.a >= 0.5 {
        return vec4<f32>(floor(pos.xy), 0.0, 1.0);
    }
    return vec4<f32>(-1.0, -1.0, 0.0, 1.0);
}

// p.a.x = 探索距離(px)
@fragment
fn fs_jfa(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = textureDimensions(t1);
    let here = floor(pos.xy);
    let k = i32(p.a.x);
    var best = textureLoad(t1, vec2<i32>(here), 0).xy;
    var bd = 1e20;
    if best.x >= 0.0 {
        bd = distance(best, here);
    }
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let q = vec2<i32>(here) + vec2<i32>(dx, dy) * k;
            if !in_bounds(q, dims) {
                continue;
            }
            let s = textureLoad(t1, q, 0).xy;
            if s.x >= 0.0 {
                let d = distance(s, here);
                if d < bd {
                    bd = d;
                    best = s;
                }
            }
        }
    }
    return vec4<f32>(best, 0.0, 1.0);
}

// 縁取りの合成: 元画像の下に、距離 size 以内を縁の色で塗ったものを敷く
// p.a = (サイズ, ぼかし幅)  p.b = 縁の色(リニア)
@fragment
fn fs_outline(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(pos.xy);
    let orig = textureLoad(t0, q, 0);
    let s = textureLoad(t1, q, 0).xy;
    var d = 1e20;
    if s.x >= 0.0 {
        d = distance(s, floor(pos.xy));
    }
    let size = p.a.x;
    let soft = max(p.a.y, 0.0);
    let a = 1.0 - smoothstep(size - soft, size + 1.0, d);
    let edge = vec4<f32>(p.b.rgb * a, a);
    return orig + edge * (1.0 - orig.a);
}

// ---- ガンマ空間での色計算の補助 ----
fn unpremul_gamma(c: vec4<f32>) -> vec3<f32> {
    if c.a <= 0.0 {
        return vec3<f32>(0.0);
    }
    return pow(max(c.rgb / c.a, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
}

fn premul_linear(g: vec3<f32>, a: f32) -> vec4<f32> {
    return vec4<f32>(pow(clamp(g, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2)) * a, a);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.299, 0.587, 0.114));
}

// ---- シャドー: t0 = ぼかした画像(アルファを使う)、t1 = 元画像 ----
// p.a = (ずらす x, ずらす y, 濃さ 0〜1)  p.b = 影の色(リニア)
@fragment
fn fs_shadow(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let orig = textureLoad(t1, vec2<i32>(pos.xy), 0);
    let sa = textureSampleLevel(t0, s0, (pos.xy - p.a.xy) / dims, 0.0).a * p.a.z;
    let shadow = vec4<f32>(p.b.rgb * sa, sa);
    return orig + shadow * (1.0 - orig.a);
}

// ---- 発光: 明るい部分だけを取り出す ----
// p.a.x = しきい値(輝度 0〜1)
@fragment
fn fs_threshold(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(t0, vec2<i32>(pos.xy), 0);
    let l = luma(unpremul_gamma(c));
    return c * smoothstep(p.a.x, p.a.x + 0.05, l);
}

// 発光の合成: t1 = 元画像に、t0 = ぼかした光を強さ倍して加える
// p.a.x = 強さ
@fragment
fn fs_add_glow(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = vec2<i32>(pos.xy);
    let orig = textureLoad(t1, q, 0);
    let g = textureLoad(t0, q, 0) * p.a.x;
    return vec4<f32>(orig.rgb + g.rgb, max(orig.a, min(g.a, 1.0)));
}

// ---- モザイク: ブロック内を 4x4 点の平均で塗る ----
// p.a.x = ブロックの大きさ(px)
@fragment
fn fs_mosaic(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let size = max(p.a.x, 1.0);
    let origin = floor(pos.xy / size) * size;
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < 4; y = y + 1) {
        for (var x = 0; x < 4; x = x + 1) {
            let o = origin + (vec2<f32>(f32(x), f32(y)) + 0.5) * size / 4.0;
            sum = sum + textureSampleLevel(t0, s0, o / dims, 0.0);
        }
    }
    return sum / 16.0;
}

// ---- 単色化 ----
// p.a = (強さ 0〜1, 輝度を保持する 1/0)  p.b = 色(ガンマ空間)
@fragment
fn fs_mono(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(t0, vec2<i32>(pos.xy), 0);
    if c.a <= 0.0 {
        return c;
    }
    let g = unpremul_gamma(c);
    var mono = p.b.rgb;
    if p.a.y > 0.5 {
        // 色の明るさを元の輝度に合わせる
        mono = p.b.rgb * (luma(g) / max(luma(p.b.rgb), 1e-3));
    }
    return premul_linear(mix(g, mono, p.a.x), c.a);
}

// ---- 反転 ----
// p.a = (上下, 左右, 輝度, 色相)  p.b.x = 透明度  (各 1/0)
@fragment
fn fs_invert(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(t0));
    var q = vec2<i32>(pos.xy);
    if p.a.x > 0.5 {
        q.y = dims.y - 1 - q.y;
    }
    if p.a.y > 0.5 {
        q.x = dims.x - 1 - q.x;
    }
    let c = textureLoad(t0, q, 0);
    var a = c.a;
    var g = unpremul_gamma(c);
    if p.a.z > 0.5 {
        // 色相を保ったまま明るさを反転
        g = g + vec3<f32>(1.0 - 2.0 * luma(g));
    }
    if p.a.w > 0.5 {
        // 色相を 180° 回す(灰色軸に対して点対称)
        let m = (max(g.r, max(g.g, g.b)) + min(g.r, min(g.g, g.b)));
        g = vec3<f32>(m) - g;
    }
    if p.b.x > 0.5 {
        a = 1.0 - a;
    }
    return premul_linear(g, a);
}

// ---- クリッピング ----
// p.a = (上, 下, 左, 右)(元画像の端から、px)  p.b.xy = 取り込み時の余白
@fragment
fn fs_clip(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let lo = p.b.xy + vec2<f32>(p.a.z, p.a.x);
    let hi = dims - p.b.xy - vec2<f32>(p.a.w, p.a.y);
    if pos.x < lo.x || pos.y < lo.y || pos.x >= hi.x || pos.y >= hi.y {
        return vec4<f32>(0.0);
    }
    return textureLoad(t0, vec2<i32>(pos.xy), 0);
}

// ---- グラデーション ----
// p.a = (強さ 0〜1, 中心X, 中心Y, 角度[度])  p.b = (幅, 形状)  p.c / p.d = 色1 / 色2(ガンマ空間, a = その端の不透明度)
@fragment
fn fs_gradient(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(t0, vec2<i32>(pos.xy), 0);
    if c.a <= 0.0 {
        return c;
    }
    let dims = vec2<f32>(textureDimensions(t0));
    let d = pos.xy - (dims * 0.5 + p.a.yz);
    let w = max(p.b.x, 1.0);
    var t: f32;
    if p.b.y < 0.5 {
        // 線: 角度 0 で上(色1)→ 下(色2)
        let r = radians(p.a.w);
        t = dot(d, vec2<f32>(-sin(r), cos(r))) / w + 0.5;
    } else if p.b.y < 1.5 {
        t = length(d) / w;
    } else {
        t = max(abs(d.x), abs(d.y)) / w;
    }
    t = clamp(t, 0.0, 1.0);
    let g = mix(p.c, p.d, t);
    return premul_linear(mix(unpremul_gamma(c), g.rgb, g.a * p.a.x), c.a);
}

// ---- 方向ブラー: 指定方向に前後へ均等にぼかす ----
// p.a.xy = ぼかす方向と長さ(px)
@fragment
fn fs_dirblur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let n = 48;
    var sum = vec4<f32>(0.0);
    for (var i = 0; i <= n; i = i + 1) {
        let o = (f32(i) / f32(n) - 0.5) * p.a.xy;
        sum = sum + textureSampleLevel(t0, s0, (pos.xy + o) / dims, 0.0);
    }
    return sum / f32(n + 1);
}

// ---- 放射ブラー: 中心に向かってぼかす ----
// p.a = (中心X, 中心Y(画像中心から), 範囲 0〜1)
@fragment
fn fs_radblur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let center = dims * 0.5 + p.a.xy;
    let n = 48;
    var sum = vec4<f32>(0.0);
    for (var i = 0; i <= n; i = i + 1) {
        let k = 1.0 - p.a.z * f32(i) / f32(n);
        sum = sum + textureSampleLevel(t0, s0, (center + (pos.xy - center) * k) / dims, 0.0);
    }
    return sum / f32(n + 1);
}

// ---- 色ずれ: 赤と青を逆向きにずらす ----
// p.a = (ずれX, ずれY, 強さ 0〜1)
@fragment
fn fs_chroma_shift(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(t0));
    let c = textureSampleLevel(t0, s0, pos.xy / dims, 0.0);
    let r = textureSampleLevel(t0, s0, (pos.xy - p.a.xy) / dims, 0.0);
    let b = textureSampleLevel(t0, s0, (pos.xy + p.a.xy) / dims, 0.0);
    let shifted = vec4<f32>(r.r, c.g, b.b, max(c.a, max(r.a, b.a)));
    return mix(c, shifted, p.a.z);
}

fn rgb_to_hsv(c: vec3<f32>) -> vec3<f32> {
    let mx = max(c.r, max(c.g, c.b));
    let mn = min(c.r, min(c.g, c.b));
    let d = mx - mn;
    var h = 0.0;
    if d > 1e-5 {
        if mx == c.r {
            h = (c.g - c.b) / d;
        } else if mx == c.g {
            h = (c.b - c.r) / d + 2.0;
        } else {
            h = (c.r - c.g) / d + 4.0;
        }
        h = fract(h / 6.0 + 1.0);
    }
    return vec3<f32>(h, select(0.0, d / mx, mx > 1e-5), mx);
}

// ---- クロマキー: キー色に近い色相・彩度の部分を透過する ----
// p.a = (色相範囲 0〜1, 彩度範囲 0〜1, 境界の幅 0〜1, 色彩補正 1/0)  p.b.rgb = キー色(ガンマ空間)
@fragment
fn fs_chromakey(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(t0, vec2<i32>(pos.xy), 0);
    if c.a <= 0.0 {
        return c;
    }
    var g = unpremul_gamma(c);
    let hsv = rgb_to_hsv(g);
    let key = rgb_to_hsv(p.b.rgb);
    let dh = abs(fract(hsv.x - key.x + 0.5) - 0.5) * 2.0;
    let ds = abs(hsv.y - key.y);
    // 範囲の内側は透明、境界の幅で滑らかにつなぐ
    let edge = max(p.a.z, 1e-3);
    let k = max(smoothstep(p.a.x, p.a.x + edge, dh), smoothstep(p.a.y, p.a.y + edge, ds));
    // 無彩色(黒・白・灰)はキーにしない
    let keyed = select(1.0, k, hsv.y > 0.05);
    if p.a.w > 0.5 {
        // 色彩補正: 残った部分のキー色のかぶりを減らす
        let near = 1.0 - smoothstep(p.a.x, p.a.x * 3.0 + edge, dh);
        g = mix(g, vec3<f32>(luma(g)), near * 0.8);
    }
    return premul_linear(g, c.a * keyed);
}

// ---- ルミナンスキー: 輝度で透過する ----
// p.a = (基準輝度 0〜1, ぼかし 0〜1, 種類: 0 = 暗い部分を透過 / 1 = 明るい部分を透過)
@fragment
fn fs_lumakey(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(t0, vec2<i32>(pos.xy), 0);
    if c.a <= 0.0 {
        return c;
    }
    let g = unpremul_gamma(c);
    let l = luma(g);
    let soft = max(p.a.y, 1e-3);
    var keep = smoothstep(p.a.x - soft * 0.5, p.a.x + soft * 0.5, l);
    if p.a.z > 0.5 {
        keep = 1.0 - keep;
    }
    return premul_linear(g, c.a * keep);
}
