//! オブジェクト単位のフィルタ効果(GPU)。
//!
//! 元画像 → 取り込み(余白付き・リニア乗算済み) → 効果を順に適用 → 結果テクスチャ。
//! 結果は乗算済みアルファの Rgba16Float で、合成時は `fs_premul` 系のパイプラインで描く。

use std::num::NonZeroU64;

const WORK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const SEED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Float;

/// 評価済みのフィルタ効果(値は 100% = 1.0 に正規化済み)
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Color { bright: f32, contrast: f32, hue: f32, luminance: f32, saturation: f32, saturate: bool },
    Blur { radius: f32, aspect: f32, glow: f32, fixed_size: bool },
    /// `color` はリニア RGB
    Outline { size: f32, soft: f32, color: [f32; 3] },
    /// `color` はリニア RGB、`density` は 0〜1
    Shadow { dx: f32, dy: f32, density: f32, spread: f32, color: [f32; 3] },
    /// `threshold` は輝度 0〜1、`strength` は加える明るさの倍率
    Glow { strength: f32, spread: f32, threshold: f32 },
    Mosaic { size: f32 },
    /// `color` はガンマ空間の RGB、`strength` は 0〜1
    Mono { strength: f32, color: [f32; 3], keep_luma: bool },
    Invert { vertical: bool, horizontal: bool, luma: bool, hue: bool, alpha: bool },
    /// 上下左右を切り取る(px)。`recenter` なら残った部分の中心を基準点にする
    Clip { top: f32, bottom: f32, left: f32, right: f32, recenter: bool },
    /// `shape`: 0 = 線、1 = 円、2 = 四角。色はガンマ空間、`alpha1/2` はその端の不透明度(色なし = 0)
    Gradient { strength: f32, center: [f32; 2], angle: f32, width: f32, shape: i32, color1: [f32; 3], alpha1: f32, color2: [f32; 3], alpha2: f32 },
    DirBlur { range: f32, angle: f32, fixed_size: bool },
    /// `amount` は 0〜1、`center` は画像中心からのずれ(px)
    RadialBlur { amount: f32, center: [f32; 2], fixed_size: bool },
    /// 赤と青を逆向きにずらす
    ChromaShift { width: f32, angle: f32, strength: f32 },
    /// `key` はガンマ空間の色。範囲はいずれも 0〜1
    ChromaKey { hue_range: f32, sat_range: f32, edge: f32, key: [f32; 3], despill: bool },
    /// `level`・`soft` は 0〜1。`kind`: 0 = 暗い部分を透過、1 = 明るい部分を透過
    LumaKey { level: f32, soft: f32, kind: i32 },
}

impl Effect {
    /// ピクセル単位の大きさ(ぼかし半径・縁の太さ・影のずれなど)を `k` 倍した効果
    pub(crate) fn scaled(self, k: f32) -> Effect {
        if k == 1.0 {
            return self;
        }
        match self {
            Effect::Blur { radius, aspect, glow, fixed_size } => Effect::Blur { radius: radius * k, aspect, glow, fixed_size },
            Effect::Outline { size, soft, color } => Effect::Outline { size: size * k, soft: soft * k, color },
            Effect::Shadow { dx, dy, density, spread, color } => {
                Effect::Shadow { dx: dx * k, dy: dy * k, density, spread: spread * k, color }
            }
            Effect::Glow { strength, spread, threshold } => Effect::Glow { strength, spread: spread * k, threshold },
            Effect::Mosaic { size } => Effect::Mosaic { size: (size * k).max(1.0) },
            Effect::Clip { top, bottom, left, right, recenter } => {
                Effect::Clip { top: top * k, bottom: bottom * k, left: left * k, right: right * k, recenter }
            }
            Effect::Gradient { strength, center, angle, width, shape, color1, alpha1, color2, alpha2 } => Effect::Gradient {
                strength,
                center: [center[0] * k, center[1] * k],
                angle,
                width: width * k,
                shape,
                color1,
                alpha1,
                color2,
                alpha2,
            },
            Effect::DirBlur { range, angle, fixed_size } => Effect::DirBlur { range: range * k, angle, fixed_size },
            Effect::RadialBlur { amount, center, fixed_size } => {
                Effect::RadialBlur { amount, center: [center[0] * k, center[1] * k], fixed_size }
            }
            Effect::ChromaShift { width, angle, strength } => Effect::ChromaShift { width: width * k, angle, strength },
            e @ (Effect::Color { .. } | Effect::Mono { .. } | Effect::Invert { .. } | Effect::ChromaKey { .. } | Effect::LumaKey { .. }) => e,
        }
    }

    /// 横・縦の半径(ぼかし)。縦横比が正なら横、負なら縦を縮める
    fn blur_radii(radius: f32, aspect: f32) -> (f32, f32) {
        let a = (aspect / 100.0).clamp(-1.0, 1.0);
        (radius * (1.0 - a.max(0.0)), radius * (1.0 + a.min(0.0)))
    }

    /// `w`x`h` の画像の周囲に必要な余白(px)。画像の大きさで決まるもの(放射ブラー)を含む
    fn pad_for(&self, w: u32, h: u32) -> (u32, u32) {
        match *self {
            Effect::RadialBlur { amount, center, fixed_size: false } => {
                // 中心から距離 D の点は D × (1 - 範囲) までを集めるので、半径 R の画像は R / (1 - 範囲) まで広がる
                let k = (amount / (1.0 - amount).max(0.25)).min(3.0);
                let rx = (w as f32 / 2.0 + center[0].abs()) * k;
                let ry = (h as f32 / 2.0 + center[1].abs()) * k;
                (rx.ceil() as u32, ry.ceil() as u32)
            }
            _ => self.pad(),
        }
    }

    /// 画像の周囲に必要な余白(px)
    fn pad(&self) -> (u32, u32) {
        match *self {
            Effect::Color { .. } => (0, 0),
            Effect::Blur { radius, aspect, fixed_size, .. } => {
                if fixed_size {
                    (0, 0)
                } else {
                    let (rx, ry) = Self::blur_radii(radius, aspect);
                    (rx.ceil() as u32, ry.ceil() as u32)
                }
            }
            Effect::Outline { size, soft, .. } => {
                let p = (size.max(0.0) + soft.max(0.0)).ceil() as u32 + 1;
                (p, p)
            }
            Effect::Shadow { dx, dy, spread, .. } => {
                let s = spread.max(0.0);
                ((dx.abs() + s).ceil() as u32, (dy.abs() + s).ceil() as u32)
            }
            Effect::Glow { spread, .. } => {
                let s = spread.max(0.0).ceil() as u32;
                (s, s)
            }
            Effect::DirBlur { range, angle, fixed_size: false } => {
                let (s, c) = angle.to_radians().sin_cos();
                ((range * s.abs() / 2.0).ceil() as u32, (range * c.abs() / 2.0).ceil() as u32)
            }
            Effect::ChromaShift { width, .. } => {
                let w = width.max(0.0).ceil() as u32;
                (w, w)
            }
            Effect::Mosaic { .. }
            | Effect::Mono { .. }
            | Effect::Invert { .. }
            | Effect::Clip { .. }
            | Effect::Gradient { .. }
            | Effect::DirBlur { .. }
            | Effect::RadialBlur { .. }
            | Effect::ChromaKey { .. }
            | Effect::LumaKey { .. } => (0, 0),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct FxUniform([f32; 16]);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FxKind {
    Import,
    ImportPremul,
    Color,
    Blur,
    Seed,
    Jfa,
    Outline,
    Shadow,
    Threshold,
    AddGlow,
    Mosaic,
    Mono,
    Invert,
    Clip,
    Gradient,
    DirBlur,
    RadialBlur,
    ChromaShift,
    ChromaKey,
    LumaKey,
}

pub(crate) struct FxPass {
    kind: FxKind,
    t0: wgpu::TextureView,
    t1: wgpu::TextureView,
    target: wgpu::TextureView,
    uniform: usize,
}

/// 1 回の合成で実行するフィルタ処理の予定(パラメータは最後にまとめて GPU へ転送する)
#[derive(Default)]
pub(crate) struct FxPlan {
    pub passes: Vec<FxPass>,
    pub uniforms: Vec<FxUniform>,
}

impl FxPlan {
    fn uniform(&mut self, v: [f32; 16]) -> usize {
        self.uniforms.push(FxUniform(v));
        self.uniforms.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }
}

/// フィルタ処理の結果
pub(crate) struct FxOutput {
    pub texture: wgpu::Texture,
    pub width: u32,
    pub height: u32,
    pub pad: (u32, u32),
    /// 基準点のずれ(px。クリッピングで中心の位置を変更したとき)
    pub shift: (f32, f32),
}

pub(crate) struct FxPipelines {
    uniform_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    pipelines: Vec<(FxKind, wgpu::RenderPipeline)>,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    uniform_capacity: u64,
    stride: u64,
}

fn vec16(a: [f32; 4], b: [f32; 4]) -> [f32; 16] {
    vec16x4(a, b, [0.0; 4], [0.0; 4])
}

fn vec16x4(a: [f32; 4], b: [f32; 4], c: [f32; 4], d: [f32; 4]) -> [f32; 16] {
    let mut v = [0.0; 16];
    v[..4].copy_from_slice(&a);
    v[4..8].copy_from_slice(&b);
    v[8..12].copy_from_slice(&c);
    v[12..].copy_from_slice(&d);
    v
}

impl FxPipelines {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("utl-effects"),
            source: wgpu::ShaderSource::Wgsl(include_str!("effects.wgsl").into()),
        });
        let size = std::mem::size_of::<FxUniform>() as u64;
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("utl-fx-uniform"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size),
                },
                count: None,
            }],
        });
        let tex = |binding, filterable| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("utl-fx-texture"),
            entries: &[
                tex(0, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex(2, false),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("utl-fx"),
            bind_group_layouts: &[&uniform_layout, &texture_layout],
            push_constant_ranges: &[],
        });
        let make = |entry: &str, format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        let pipelines = vec![
            (FxKind::Import, make("fs_import", WORK_FORMAT)),
            (FxKind::ImportPremul, make("fs_import_premul", WORK_FORMAT)),
            (FxKind::Color, make("fs_color", WORK_FORMAT)),
            (FxKind::Blur, make("fs_blur", WORK_FORMAT)),
            (FxKind::Seed, make("fs_seed", SEED_FORMAT)),
            (FxKind::Jfa, make("fs_jfa", SEED_FORMAT)),
            (FxKind::Outline, make("fs_outline", WORK_FORMAT)),
            (FxKind::Shadow, make("fs_shadow", WORK_FORMAT)),
            (FxKind::Threshold, make("fs_threshold", WORK_FORMAT)),
            (FxKind::AddGlow, make("fs_add_glow", WORK_FORMAT)),
            (FxKind::Mosaic, make("fs_mosaic", WORK_FORMAT)),
            (FxKind::Mono, make("fs_mono", WORK_FORMAT)),
            (FxKind::Invert, make("fs_invert", WORK_FORMAT)),
            (FxKind::Clip, make("fs_clip", WORK_FORMAT)),
            (FxKind::Gradient, make("fs_gradient", WORK_FORMAT)),
            (FxKind::DirBlur, make("fs_dirblur", WORK_FORMAT)),
            (FxKind::RadialBlur, make("fs_radblur", WORK_FORMAT)),
            (FxKind::ChromaShift, make("fs_chroma_shift", WORK_FORMAT)),
            (FxKind::ChromaKey, make("fs_chromakey", WORK_FORMAT)),
            (FxKind::LumaKey, make("fs_lumakey", WORK_FORMAT)),
        ];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("utl-fx"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let stride = size.div_ceil(align) * align;
        let (uniform_buffer, uniform_bind_group) = Self::make_uniforms(device, &uniform_layout, stride, 16);
        Self { uniform_layout, texture_layout, sampler, pipelines, uniform_buffer, uniform_bind_group, uniform_capacity: 16, stride }
    }

    fn make_uniforms(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, stride: u64, capacity: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("utl-fx-uniforms"),
            size: stride * capacity,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("utl-fx-uniforms"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(std::mem::size_of::<FxUniform>() as u64),
                }),
            }],
        });
        (buffer, bind_group)
    }

    fn target(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("utl-fx-work"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            // COPY_SRC: フィルタオブジェクトの結果をキャンバスへ書き戻すため
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    /// `source`(sRGB・ストレートアルファ)に `effects` を順に適用する処理を `plan` に積む
    /// `opaque` なら元画像のアルファを無視する。`premul` なら元画像は合成中のキャンバス
    /// (Rgba16Float・リニア・乗算済み。フィルタオブジェクト用)
    pub fn plan(&self, device: &wgpu::Device, plan: &mut FxPlan, source: &wgpu::Texture, opaque: bool, premul: bool, effects: &[Effect]) -> FxOutput {
        let max = device.limits().max_texture_dimension_2d;
        let (sw, sh) = (source.width(), source.height());
        let (mut px, mut py) = effects.iter().map(|e| e.pad_for(sw, sh)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        px = px.min(max.saturating_sub(sw) / 2);
        py = py.min(max.saturating_sub(sh) / 2);
        let (w, h) = (sw + px * 2, sh + py * 2);

        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let mut cur = Self::target(device, w, h, WORK_FORMAT);
        let mut next = Self::target(device, w, h, WORK_FORMAT);
        let src_view = view(source);
        let u = plan.uniform(vec16([px as f32, py as f32, f32::from(u8::from(opaque)), 0.0], [0.0; 4]));
        let import = if premul { FxKind::ImportPremul } else { FxKind::Import };
        plan.passes.push(FxPass { kind: import, t0: src_view.clone(), t1: src_view, target: view(&cur), uniform: u });
        let mut shift = (0.0f32, 0.0f32);
        // 1 パスで済む効果
        let simple = |plan: &mut FxPlan, cur: &mut wgpu::Texture, next: &mut wgpu::Texture, kind: FxKind, u: [f32; 16]| {
            let u = plan.uniform(u);
            plan.passes.push(FxPass { kind, t0: view(cur), t1: view(cur), target: view(next), uniform: u });
            std::mem::swap(cur, next);
        };

        for e in effects {
            match *e {
                Effect::Clip { top, bottom, left, right, recenter } => {
                    simple(plan, &mut cur, &mut next, FxKind::Clip, vec16([top, bottom, left, right], [px as f32, py as f32, 0.0, 0.0]));
                    if recenter {
                        shift.0 += (left - right) / 2.0;
                        shift.1 += (top - bottom) / 2.0;
                    }
                }
                Effect::Gradient { strength, center, angle, width, shape, color1, alpha1, color2, alpha2 } => simple(
                    plan,
                    &mut cur,
                    &mut next,
                    FxKind::Gradient,
                    vec16x4(
                        [strength, center[0], center[1], angle],
                        [width, shape as f32, 0.0, 0.0],
                        [color1[0], color1[1], color1[2], alpha1],
                        [color2[0], color2[1], color2[2], alpha2],
                    ),
                ),
                Effect::DirBlur { range, angle, .. } => {
                    let (s, c) = angle.to_radians().sin_cos();
                    // 角度 0 は縦方向(AviUtl に合わせた想定。未検証)
                    simple(plan, &mut cur, &mut next, FxKind::DirBlur, vec16([s * range, -c * range, 0.0, 0.0], [0.0; 4]));
                }
                Effect::RadialBlur { amount, center, .. } => {
                    simple(plan, &mut cur, &mut next, FxKind::RadialBlur, vec16([center[0], center[1], amount, 0.0], [0.0; 4]));
                }
                Effect::ChromaShift { width, angle, strength } => {
                    let (s, c) = angle.to_radians().sin_cos();
                    simple(plan, &mut cur, &mut next, FxKind::ChromaShift, vec16([c * width, s * width, strength, 0.0], [0.0; 4]));
                }
                Effect::ChromaKey { hue_range, sat_range, edge, key, despill } => simple(
                    plan,
                    &mut cur,
                    &mut next,
                    FxKind::ChromaKey,
                    vec16([hue_range, sat_range, edge, f32::from(u8::from(despill))], [key[0], key[1], key[2], 0.0]),
                ),
                Effect::LumaKey { level, soft, kind } => {
                    simple(plan, &mut cur, &mut next, FxKind::LumaKey, vec16([level, soft, kind as f32, 0.0], [0.0; 4]));
                }
                Effect::Color { bright, contrast, hue, luminance, saturation, saturate } => {
                    let u = plan.uniform(vec16([bright, contrast, hue, luminance], [saturation, f32::from(u8::from(saturate)), 0.0, 0.0]));
                    plan.passes.push(FxPass { kind: FxKind::Color, t0: view(&cur), t1: view(&cur), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
                Effect::Blur { radius, aspect, glow, .. } => {
                    let (rx, ry) = Effect::blur_radii(radius, aspect);
                    // 半径が大きいときはサンプル間隔を広げて、1 ピクセルあたり最大 65 回程度に抑える
                    for (dir, r, g) in [([1.0, 0.0], rx, 0.0), ([0.0, 1.0], ry, glow)] {
                        let step = (r / 32.0).max(1.0);
                        let u = plan.uniform(vec16([dir[0], dir[1], r, step], [g, 0.0, 0.0, 0.0]));
                        plan.passes.push(FxPass { kind: FxKind::Blur, t0: view(&cur), t1: view(&cur), target: view(&next), uniform: u });
                        std::mem::swap(&mut cur, &mut next);
                    }
                }
                Effect::Shadow { dx, dy, density, spread, color } => {
                    // 元画像を残したまま、ぼかした写しを作って影にする
                    let (a, b) = (Self::target(device, w, h, WORK_FORMAT), Self::target(device, w, h, WORK_FORMAT));
                    Self::blur2(plan, &cur, &a, &b, spread, 0.0);
                    let u = plan.uniform(vec16([dx, dy, density, 0.0], [color[0], color[1], color[2], 1.0]));
                    plan.passes.push(FxPass { kind: FxKind::Shadow, t0: view(&b), t1: view(&cur), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
                Effect::Glow { strength, spread, threshold } => {
                    let (a, b) = (Self::target(device, w, h, WORK_FORMAT), Self::target(device, w, h, WORK_FORMAT));
                    let u = plan.uniform(vec16([threshold, 0.0, 0.0, 0.0], [0.0; 4]));
                    plan.passes.push(FxPass { kind: FxKind::Threshold, t0: view(&cur), t1: view(&cur), target: view(&a), uniform: u });
                    let c = Self::target(device, w, h, WORK_FORMAT);
                    Self::blur2(plan, &a, &b, &c, spread, 0.0);
                    let u = plan.uniform(vec16([strength, 0.0, 0.0, 0.0], [0.0; 4]));
                    plan.passes.push(FxPass { kind: FxKind::AddGlow, t0: view(&c), t1: view(&cur), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
                Effect::Mosaic { size } => {
                    let u = plan.uniform(vec16([size, 0.0, 0.0, 0.0], [0.0; 4]));
                    plan.passes.push(FxPass { kind: FxKind::Mosaic, t0: view(&cur), t1: view(&cur), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
                Effect::Mono { strength, color, keep_luma } => {
                    let u = plan.uniform(vec16([strength, f32::from(u8::from(keep_luma)), 0.0, 0.0], [color[0], color[1], color[2], 1.0]));
                    plan.passes.push(FxPass { kind: FxKind::Mono, t0: view(&cur), t1: view(&cur), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
                Effect::Invert { vertical, horizontal, luma, hue, alpha } => {
                    let f = |b: bool| f32::from(u8::from(b));
                    let u = plan.uniform(vec16([f(vertical), f(horizontal), f(luma), f(hue)], [f(alpha), 0.0, 0.0, 0.0]));
                    plan.passes.push(FxPass { kind: FxKind::Invert, t0: view(&cur), t1: view(&cur), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
                Effect::Outline { size, soft, color } => {
                    let a = Self::target(device, w, h, SEED_FORMAT);
                    let b = Self::target(device, w, h, SEED_FORMAT);
                    let u = plan.uniform([0.0; 16]);
                    plan.passes.push(FxPass { kind: FxKind::Seed, t0: view(&cur), t1: view(&cur), target: view(&a), uniform: u });
                    // 探索距離を半分ずつにしながら伝播(最後に距離 1 をもう一度行い精度を上げる)
                    let reach = (size + soft + 1.0).ceil().max(1.0) as u32;
                    let mut steps: Vec<u32> = std::iter::successors(Some(reach.next_power_of_two()), |k| (*k > 1).then_some(k / 2)).collect();
                    steps.push(1);
                    let (mut sa, mut sb) = (a, b);
                    for k in steps {
                        let u = plan.uniform(vec16([k as f32, 0.0, 0.0, 0.0], [0.0; 4]));
                        plan.passes.push(FxPass { kind: FxKind::Jfa, t0: view(&cur), t1: view(&sa), target: view(&sb), uniform: u });
                        std::mem::swap(&mut sa, &mut sb);
                    }
                    let u = plan.uniform(vec16([size, soft, 0.0, 0.0], [color[0], color[1], color[2], 1.0]));
                    plan.passes.push(FxPass { kind: FxKind::Outline, t0: view(&cur), t1: view(&sa), target: view(&next), uniform: u });
                    std::mem::swap(&mut cur, &mut next);
                }
            }
        }
        FxOutput { texture: cur, width: w, height: h, pad: (px, py), shift }
    }

    /// `src` を縦横にぼかして `dst` に書く(`tmp` は作業用)
    fn blur2(plan: &mut FxPlan, src: &wgpu::Texture, tmp: &wgpu::Texture, dst: &wgpu::Texture, radius: f32, glow: f32) {
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let step = (radius / 32.0).max(1.0);
        let u = plan.uniform(vec16([1.0, 0.0, radius, step], [0.0; 4]));
        plan.passes.push(FxPass { kind: FxKind::Blur, t0: view(src), t1: view(src), target: view(tmp), uniform: u });
        let u = plan.uniform(vec16([0.0, 1.0, radius, step], [glow, 0.0, 0.0, 0.0]));
        plan.passes.push(FxPass { kind: FxKind::Blur, t0: view(tmp), t1: view(tmp), target: view(dst), uniform: u });
    }

    /// 予定したパスのパラメータを GPU に転送する(1 回の合成で 1 度だけ呼ぶ)
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, plan: &FxPlan) {
        if plan.is_empty() {
            return;
        }
        let n = plan.uniforms.len() as u64;
        if n > self.uniform_capacity {
            let cap = n.next_power_of_two();
            (self.uniform_buffer, self.uniform_bind_group) = Self::make_uniforms(device, &self.uniform_layout, self.stride, cap);
            self.uniform_capacity = cap;
        }
        let mut bytes = vec![0u8; (self.stride * n) as usize];
        for (i, u) in plan.uniforms.iter().enumerate() {
            let off = i * self.stride as usize;
            bytes[off..off + std::mem::size_of::<FxUniform>()].copy_from_slice(bytemuck::bytes_of(u));
        }
        queue.write_buffer(&self.uniform_buffer, 0, &bytes);
    }

    /// 予定したパスのうち `range` を記録する([`Self::upload`] の後で)
    pub fn encode_range(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, plan: &FxPlan, range: std::ops::Range<usize>) {
        for pass in &plan.passes[range] {
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("utl-fx"),
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&pass.t0) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&pass.t1) },
                ],
            });
            let pipeline = &self.pipelines.iter().find(|(k, _)| *k == pass.kind).unwrap().1;
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("utl-fx"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &pass.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rp.set_pipeline(pipeline);
            rp.set_bind_group(0, &self.uniform_bind_group, &[(pass.uniform as u64 * self.stride) as u32]);
            rp.set_bind_group(1, &bind_group, &[]);
            rp.draw(0..4, 0..1);
        }
    }
}
