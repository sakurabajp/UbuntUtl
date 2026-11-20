//! フレーム合成(コンポジタ)。
//!
//! 処理の流れ(AviUtl 拡張編集のモデルと同じ):
//! 1. `utl_core::eval` で現在フレームに見えるオブジェクトと標準描画の値を求める
//! 2. オブジェクトごとに元画像を用意する(テキスト・図形は CPU でラスタライズ、動画・画像は FrameServer から取得)
//!    元画像はオブジェクト単位でテクスチャにキャッシュし、内容が変わったときだけ再アップロードする
//! 3. レイヤー順に、位置・拡大率・回転・透明度・合成モードを GPU で適用して
//!    Rgba16Float(リニア・乗算済みアルファ)のキャンバスへ描き込む
//! 4. キャンバスを表示/出力用の Rgba8UnormSrgb テクスチャへ書き出す

mod fx;
pub mod raster;
mod scene;

pub use fx::Effect;
pub use scene::RenderReport;

use bytemuck::{Pod, Zeroable};
use raster::{RasterImage, TextRasterizer};
use std::collections::HashMap;
use std::num::NonZeroU64;
use utl_core::{Frame, Project};
use utl_media::FrameServer;

pub use wgpu;

const CANVAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DrawUniform {
    /// 画像の (u, v, 0, 1) → クリップ座標(列優先)
    matrix: [[f32; 4]; 4],
    opacity: f32,
    /// 1.0 = マスクで切り抜く
    clip: f32,
    /// 下地を読む合成モード(.exo の blend 値)
    mode: f32,
    /// 1.0 = 画像のアルファを無視して不透明に描く(動画の「アルファチャンネルを読み込む」が無効のとき)
    opaque: f32,
}

/// 合成方法: 固定機能のブレンドで済むものと、下地を読んでシェーダで計算するもの
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Blend {
    Fixed(BlendMode),
    /// オーバーレイ(5)・輝度(8)・色差(9)・陰影(10)・明暗(11)・差分(12)
    Backdrop(i32),
}

impl Blend {
    pub fn from_exo(v: i64) -> Self {
        match v {
            1 => Blend::Fixed(BlendMode::Add),
            2 => Blend::Fixed(BlendMode::Subtract),
            3 => Blend::Fixed(BlendMode::Multiply),
            4 => Blend::Fixed(BlendMode::Screen),
            6 => Blend::Fixed(BlendMode::Lighten),
            7 => Blend::Fixed(BlendMode::Darken),
            5 | 8..=12 => Blend::Backdrop(v as i32),
            _ => Blend::Fixed(BlendMode::Normal),
        }
    }
}

/// AviUtl の合成モード(標準描画の blend)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendMode {
    Normal,
    Add,
    Subtract,
    Multiply,
    Screen,
    Lighten,
    Darken,
}

impl BlendMode {
    const ALL: [BlendMode; 7] = [
        BlendMode::Normal,
        BlendMode::Add,
        BlendMode::Subtract,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Lighten,
        BlendMode::Darken,
    ];

    fn state(self) -> wgpu::BlendState {
        use wgpu::{BlendComponent as C, BlendFactor as F, BlendOperation as O};
        let over_alpha = C { src_factor: F::One, dst_factor: F::OneMinusSrcAlpha, operation: O::Add };
        let keep_alpha = C { src_factor: F::Zero, dst_factor: F::One, operation: O::Add };
        let (color, alpha) = match self {
            BlendMode::Normal => (over_alpha, over_alpha),
            BlendMode::Add => (C { src_factor: F::One, dst_factor: F::One, operation: O::Add }, over_alpha),
            BlendMode::Subtract => (C { src_factor: F::One, dst_factor: F::One, operation: O::ReverseSubtract }, keep_alpha),
            BlendMode::Multiply => (C { src_factor: F::Dst, dst_factor: F::OneMinusSrcAlpha, operation: O::Add }, keep_alpha),
            BlendMode::Screen => (C { src_factor: F::One, dst_factor: F::OneMinusSrc, operation: O::Add }, over_alpha),
            BlendMode::Lighten => (C { src_factor: F::One, dst_factor: F::One, operation: O::Max }, over_alpha),
            BlendMode::Darken => (C { src_factor: F::One, dst_factor: F::One, operation: O::Min }, keep_alpha),
        };
        wgpu::BlendState { color, alpha }
    }
}

/// フィルタ効果を適用した画像の (幅, 高さ, 余白, 基準点のずれ)
type FxResult = (u32, u32, (u32, u32), (f32, f32));

/// フィルタ効果を適用した結果
struct FxCached {
    key: u64,
    width: u32,
    height: u32,
    pad: (u32, u32),
    shift: (f32, f32),
    bind_group: wgpu::BindGroup,
    _texture: wgpu::Texture,
}

/// オブジェクトごとのテクスチャキャッシュ
struct CachedTexture {
    /// 内容のハッシュ(変わったら再アップロード)
    content: u64,
    width: u32,
    height: u32,
    pivot: [f32; 2],
    /// テクスチャ 1 ピクセルが表す大きさ(通常 1。プロキシなど縮小した画像では 1 より大きい)
    scale: f32,
    /// アルファを無視して不透明に扱う
    opaque: bool,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    last_used: u64,
    fx: Option<FxCached>,
}

/// 1 回の合成で描くもの
struct DrawItem {
    slot: u64,
    blend: Blend,
    /// クリッピングのマスクにする描画項目(1 つ上のレイヤーのオブジェクト)
    mask: Option<usize>,
    /// フィルタ効果を通した(乗算済みアルファの)画像を描く
    premul: bool,
    uniform: DrawUniform,
    /// 空でなければフィルタオブジェクト: 画像は描かず、ここまでのキャンバスにこの効果をかける
    canvas_effects: Vec<Effect>,
    /// マスクとしてだけ使い、それ自体は描かない(シーンチェンジのワイプ)
    mask_only: bool,
}

impl DrawItem {
    fn canvas_filter(slot: u64, effects: Vec<Effect>) -> Self {
        let uniform = DrawUniform { matrix: [[0.0; 4]; 4], opacity: 0.0, clip: 0.0, mode: 0.0, opaque: 0.0 };
        Self { slot, blend: Blend::Fixed(BlendMode::Normal), mask: None, premul: false, uniform, canvas_effects: effects, mask_only: false }
    }
}

pub struct Compositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// (固定ブレンド or 下地読み(None), 乗算済み画像か) → パイプライン
    pipelines: HashMap<(Option<BlendMode>, bool), wgpu::RenderPipeline>,
    aux_layout: wgpu::BindGroupLayout,
    /// 合成用の作業テクスチャ(大きさごと。ネストしたシーンも使う)
    targets: HashMap<(u32, u32), Targets>,
    /// マスクを描くとき用(マスク自身を読まないよう 1x1 のダミーを束ねる)
    aux_dummy_bind_group: wgpu::BindGroup,
    fx: fx::FxPipelines,
    fx_plan: fx::FxPlan,
    present_pipeline: wgpu::RenderPipeline,
    /// 透明な背景のシーン用(ストレートアルファで書き出す)
    present_alpha_pipeline: wgpu::RenderPipeline,
    draw_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    present_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    uniform_capacity: u64,
    uniform_stride: u64,
    draw_bind_group: wgpu::BindGroup,
    size: (u32, u32),
    output: wgpu::Texture,
    output_view: wgpu::TextureView,
    output_generation: u64,
    textures: HashMap<u64, CachedTexture>,
    generation: u64,
    /// シーンオブジェクトの画像に振る内容 ID
    content_counter: u64,
    /// 文字毎に個別オブジェクトのテキスト: スロット → (内容, [(文字のスロット, 中心のずれ, 何文字目)])
    char_cache: HashMap<u64, (u64, Vec<CharSlot>)>,
    text: TextRasterizer,
    /// 再生中に先読みさせる動画フレーム数(停止中は 0 にする)
    pub prefetch_frames: usize,
    /// 出力を透過付き(ストレートアルファ)にする。false なら黒背景に重ねた不透明な画像
    pub transparent_output: bool,
}

/// 文字毎に個別オブジェクトの 1 文字: (テクスチャのスロット, テキストの基準点から文字の中心までのずれ, 何文字目)
type CharSlot = (u64, [f32; 2], usize);

/// 合成用の作業テクスチャ一式
struct Targets {
    /// 合成先(Rgba16Float・リニア・乗算済みアルファ)
    canvas: wgpu::Texture,
    /// クリッピング用マスク・合成モード用の下地(キャンバスと同じ大きさ)
    mask: wgpu::Texture,
    backdrop: wgpu::Texture,
    aux_bind_group: wgpu::BindGroup,
    present_bind_group: wgpu::BindGroup,
    last_used: u64,
}

fn make_target(device: &wgpu::Device, label: &str, (w, h): (u32, u32), format: wgpu::TextureFormat, extra: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | extra,
        view_formats: &[],
    })
}

impl Compositor {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("utl-composite"),
            source: wgpu::ShaderSource::Wgsl(include_str!("composite.wgsl").into()),
        });
        let uniform_size = std::mem::size_of::<DrawUniform>() as u64;
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("utl-draw"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(uniform_size),
                },
                count: None,
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("utl-source"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let present_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("utl-present"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });

        let aux_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let aux_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("utl-aux"),
            entries: &[aux_entry(0), aux_entry(1)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("utl-composite"),
            bind_group_layouts: &[&draw_layout, &texture_layout, &aux_layout],
            push_constant_ranges: &[],
        });
        let make_pipeline = |mode: Option<BlendMode>, premul: bool| {
            let fs = match (mode, premul) {
                (None, false) => "fs_backdrop",
                (None, true) => "fs_backdrop_premul",
                (Some(BlendMode::Darken), false) => "fs_darken",
                (Some(BlendMode::Darken), true) => "fs_darken_premul",
                (Some(_), false) => "fs_main",
                (Some(_), true) => "fs_premul",
            };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("utl-composite"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: CANVAS_FORMAT,
                        // 下地読みのモードはシェーダで合成済みの値をそのまま書く
                        blend: mode.map(BlendMode::state),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        let pipelines = BlendMode::ALL
            .iter()
            .map(|&m| Some(m))
            .chain([None])
            .flat_map(|m| [false, true].map(|premul| ((m, premul), make_pipeline(m, premul))))
            .collect();
        let fx = fx::FxPipelines::new(&device);

        let present_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("utl-present"),
            bind_group_layouts: &[&present_layout],
            push_constant_ranges: &[],
        });
        let make_present = |fs: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("utl-present"),
                layout: Some(&present_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_full"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: OUTPUT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        let present_pipeline = make_present("fs_present");
        let present_alpha_pipeline = make_present("fs_present_alpha");

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("utl-linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment);
        let uniform_stride = uniform_size.div_ceil(align) * align;
        let (uniform_buffer, draw_bind_group) = Self::make_uniforms(&device, &draw_layout, uniform_stride, 64);

        let size = (1, 1);
        let dummy = make_target(&device, "utl-dummy", (1, 1), CANVAS_FORMAT, wgpu::TextureUsages::empty());
        let aux_dummy_bind_group = Self::make_aux_bind_group(&device, &aux_layout, &dummy, &dummy);
        let output = make_target(&device, "utl-output", size, OUTPUT_FORMAT, wgpu::TextureUsages::COPY_SRC);
        let output_view = output.create_view(&Default::default());

        Self {
            device,
            queue,
            pipelines,
            aux_layout,
            targets: HashMap::new(),
            aux_dummy_bind_group,
            fx,
            fx_plan: fx::FxPlan::default(),
            present_pipeline,
            present_alpha_pipeline,
            draw_layout,
            texture_layout,
            present_layout,
            sampler,
            uniform_buffer,
            uniform_capacity: 64,
            uniform_stride,
            draw_bind_group,
            size,
            output,
            output_view,
            output_generation: 0,
            textures: HashMap::new(),
            generation: 0,
            content_counter: 1 << 62,
            char_cache: HashMap::new(),
            text: TextRasterizer::new(),
            prefetch_frames: 0,
            transparent_output: false,
        }
    }

    fn make_uniforms(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, stride: u64, capacity: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("utl-draw-uniforms"),
            size: stride * capacity,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("utl-draw"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(std::mem::size_of::<DrawUniform>() as u64),
                }),
            }],
        });
        (buffer, bind_group)
    }

    fn make_aux_bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, mask: &wgpu::Texture, backdrop: &wgpu::Texture) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("utl-aux"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&mask.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&backdrop.create_view(&Default::default())) },
            ],
        })
    }

    fn make_present_bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, canvas: &wgpu::Texture) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("utl-present"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&canvas.create_view(&Default::default())),
            }],
        })
    }

    /// 合成結果(Rgba8UnormSrgb)。サイズ変更で作り直されたら [`Self::output_generation`] が増える
    pub fn output_view(&self) -> &wgpu::TextureView {
        &self.output_view
    }

    pub fn output_texture(&self) -> &wgpu::Texture {
        &self.output
    }

    pub fn output_generation(&self) -> u64 {
        self.output_generation
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// 出力テクスチャの大きさを合わせる
    fn resize(&mut self, size: (u32, u32)) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.output = make_target(&self.device, "utl-output", size, OUTPUT_FORMAT, wgpu::TextureUsages::COPY_SRC);
        self.output_view = self.output.create_view(&Default::default());
        self.output_generation += 1;
    }

    fn clamp_size(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let max = self.device.limits().max_texture_dimension_2d;
        (w.clamp(1, max), h.clamp(1, max))
    }

    /// `size` の作業テクスチャを取り出す(使い終わったら [`Self::put_targets`] で戻す)
    fn take_targets(&mut self, size: (u32, u32)) -> Targets {
        if let Some(t) = self.targets.remove(&size) {
            return t;
        }
        // COPY_DST: フィルタオブジェクトの結果を書き戻すため
        let canvas = make_target(&self.device, "utl-canvas", size, CANVAS_FORMAT, wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST);
        let mask = make_target(&self.device, "utl-mask", size, CANVAS_FORMAT, wgpu::TextureUsages::empty());
        let backdrop = make_target(&self.device, "utl-backdrop", size, CANVAS_FORMAT, wgpu::TextureUsages::COPY_DST);
        let aux_bind_group = Self::make_aux_bind_group(&self.device, &self.aux_layout, &mask, &backdrop);
        let present_bind_group = Self::make_present_bind_group(&self.device, &self.present_layout, &canvas);
        Targets { canvas, mask, backdrop, aux_bind_group, present_bind_group, last_used: self.generation }
    }

    fn put_targets(&mut self, size: (u32, u32), mut t: Targets) {
        t.last_used = self.generation;
        self.targets.insert(size, t);
    }

    /// `slot` のテクスチャを `content` の内容にする(変わっていなければ何もしない)
    fn upload(&mut self, slot: u64, content: u64, make: impl FnOnce(&mut TextRasterizer) -> Option<RasterImage>) -> bool {
        if let Some(t) = self.textures.get_mut(&slot)
            && t.content == content
        {
            t.last_used = self.generation;
            return true;
        }
        let Some(img) = make(&mut self.text) else {
            self.textures.remove(&slot);
            return false;
        };
        self.upload_image(slot, content, img.width, img.height, &img.rgba, img.pivot);
        true
    }

    /// `slot` のテクスチャを `width`x`height` で用意する(大きさが同じなら作り直さない)
    fn ensure_texture(&mut self, slot: u64, content: u64, width: u32, height: u32, pivot: [f32; 2]) {
        let reuse = self.textures.get(&slot).is_some_and(|t| t.width == width && t.height == height);
        if !reuse {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("utl-source"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                // RENDER_ATTACHMENT: シーンオブジェクトはここへ直接描き込む
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("utl-source"),
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            self.textures.insert(
                slot,
                CachedTexture { content, width, height, pivot, scale: 1.0, opaque: false, texture, bind_group, last_used: self.generation, fx: None },
            );
        }
        let t = self.textures.get_mut(&slot).unwrap();
        t.content = content;
        t.fx = None;
        t.pivot = pivot;
        t.scale = 1.0;
        t.last_used = self.generation;
    }

    fn upload_image(&mut self, slot: u64, content: u64, width: u32, height: u32, rgba: &[u8], pivot: [f32; 2]) {
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        self.ensure_texture(slot, content, width, height, pivot);
        let t = &self.textures[&slot];
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &t.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * width), rows_per_image: Some(height) },
            size,
        );
    }

    /// `slot` の画像にフィルタ効果を適用した結果を用意する(`key` が同じなら前回の結果を使う)
    /// 戻り値は (幅, 高さ, 余白, 基準点のずれ)
    fn ensure_fx(&mut self, slot: u64, key: u64, effects: &[Effect]) -> Option<FxResult> {
        let t = self.textures.get_mut(&slot)?;
        if let Some(f) = &t.fx
            && f.key == key
        {
            return Some((f.width, f.height, f.pad, f.shift));
        }
        let out = self.fx.plan(&self.device, &mut self.fx_plan, &t.texture, t.opaque, false, effects);
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("utl-fx-result"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&out.texture.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let r = (out.width, out.height, out.pad, out.shift);
        t.fx = Some(FxCached { key, width: out.width, height: out.height, pad: out.pad, shift: out.shift, bind_group, _texture: out.texture });
        Some(r)
    }

    /// 出力テクスチャを CPU に読み戻す(RGBA8・sRGB、行の詰め物なし)。GPU の完了を待つ。
    /// 動画ファイル出力やテストに使う。
    pub fn read_output(&self) -> Vec<u8> {
        let (w, h) = self.size;
        let row = 4 * w;
        let padded = row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("utl-readback"),
            size: u64::from(padded * h),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("utl-readback") });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.output,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        let data = slice.get_mapped_range();
        let mut out = Vec::with_capacity((row * h) as usize);
        for y in 0..h {
            let start = (y * padded) as usize;
            out.extend_from_slice(&data[start..start + row as usize]);
        }
        drop(data);
        buffer.unmap();
        out
    }

    /// `frame` を合成して出力テクスチャに書き込む(編集中のシーン)。
    pub fn render(&mut self, project: &Project, frame: Frame, media: &FrameServer) -> RenderReport {
        self.render_scaled(project, frame, media, 1.0)
    }

    /// プレビュー用: シーンの解像度の `scale` 倍(0.25 など)で合成する。
    /// 出力テクスチャもその大きさになる。報告する座標はシーンの座標のまま
    pub fn render_scaled(&mut self, project: &Project, frame: Frame, media: &FrameServer, scale: f32) -> RenderReport {
        self.generation += 1;
        let scale = scale.clamp(0.05, 1.0);
        let view = project.current_view();
        let size = self.clamp_size((
            ((view.width as f32 * scale).round() as u32).max(1),
            ((view.height as f32 * scale).round() as u32).max(1),
        ));
        self.resize(size);
        // 実際のキャンバス寸法に合わせた縮小率(丸め誤差を吸収)
        let ps = size.0 as f32 / view.width.max(1) as f32;
        let mut nest = scene::Nest::root(view.index);
        let (items, report) = scene::build(self, project, &view, frame, media, ps, &mut nest);

        // 長く使われていないテクスチャ・作業テクスチャを解放
        let generation = self.generation;
        self.textures.retain(|_, t| generation - t.last_used < 120);
        self.targets.retain(|_, t| generation - t.last_used < 120);

        let output = self.output_view.clone();
        self.encode_items(&items, size, &output, self.transparent_output);
        report
    }

    /// シーン `view` の `frame` を、シーンオブジェクトの画像としてスロット `slot` のテクスチャに描く
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_scene_to_slot(
        &mut self,
        slot: u64,
        project: &Project,
        view: &utl_core::SceneView,
        frame: Frame,
        media: &FrameServer,
        ps: f32,
        alpha: bool,
        nest: &mut scene::Nest,
        report: &mut RenderReport,
    ) {
        let size = self.clamp_size((
            ((view.width as f32 * ps).round() as u32).max(1),
            ((view.height as f32 * ps).round() as u32).max(1),
        ));
        let (items, child) = scene::build(self, project, view, frame, media, ps, nest);
        report.waiting |= child.waiting;
        report.errors.extend(child.errors);
        // 毎回描き直すので、内容 ID は毎回変える(フィルタ効果のキャッシュを使わせない)
        self.content_counter += 1;
        let content = self.content_counter;
        self.ensure_texture(slot, content, size.0, size.1, [size.0 as f32 / 2.0, size.1 as f32 / 2.0]);
        let t = self.textures.get_mut(&slot).unwrap();
        t.scale = view.width as f32 / size.0 as f32;
        let dst = t.texture.create_view(&Default::default());
        self.encode_items(&items, size, &dst, alpha);
    }

    /// 描画項目を `size` のキャンバスで合成し、`dst`(Rgba8UnormSrgb)へ書き出して GPU に送る。
    /// `alpha` が false なら黒背景に重ねた不透明な画像、true ならストレートアルファの画像にする
    fn encode_items(&mut self, items: &[DrawItem], size: (u32, u32), dst: &wgpu::TextureView, alpha: bool) {
        // フィルタ効果の予定(オブジェクトの分は合成の前に作ってある)。
        // フィルタオブジェクト・部分フィルタの、キャンバスの写しにかける処理も同じ予定に積んでおき、その順番が来たら記録する
        let mut plan = std::mem::take(&mut self.fx_plan);
        let object_passes = plan.passes.len();
        let mut canvas_fx = HashMap::new();
        for (i, item) in items.iter().enumerate().filter(|(_, it)| !it.canvas_effects.is_empty()) {
            let src = make_target(&self.device, "utl-canvas-copy", size, CANVAS_FORMAT, wgpu::TextureUsages::COPY_DST);
            let first = plan.passes.len();
            let out = self.fx.plan(&self.device, &mut plan, &src, false, true, &item.canvas_effects);
            canvas_fx.insert(i, (src, out, first..plan.passes.len()));
        }

        // 描画パラメータをまとめて転送。マスクとして描く分は、切り抜き・合成モード無しの写しを末尾に足す
        let mut uniforms: Vec<DrawUniform> = items.iter().map(|i| i.uniform).collect();
        let mut mask_uniform = HashMap::new();
        for item in items {
            if let Some(m) = item.mask
                && let std::collections::hash_map::Entry::Vacant(e) = mask_uniform.entry(m)
            {
                e.insert(uniforms.len());
                uniforms.push(DrawUniform { clip: 0.0, mode: 0.0, ..items[m].uniform });
            }
        }
        // 部分フィルタ: 効果をかけた写し(余白付き)をキャンバスにぴったり重ねて、マスクの形で描く
        let mut partial_uniform = HashMap::new();
        for (i, item) in items.iter().enumerate() {
            if let (Some(_), Some((_, out, _))) = (item.mask, canvas_fx.get(&i)) {
                let (px, py) = (out.pad.0 as f32 / size.0 as f32, out.pad.1 as f32 / size.1 as f32);
                let (x0, y0, x1, y1) = (-px, -py, 1.0 + px, 1.0 + py);
                let matrix = [
                    [2.0 * (x1 - x0), 0.0, 0.0, 0.0],
                    [0.0, -2.0 * (y1 - y0), 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                    [2.0 * x0 - 1.0, 1.0 - 2.0 * y0, 0.5, 1.0],
                ];
                partial_uniform.insert(i, uniforms.len());
                uniforms.push(DrawUniform { matrix, opacity: 1.0, clip: item.uniform.clip, mode: 0.0, opaque: 0.0 });
            }
        }
        let n = uniforms.len() as u64;
        if n > self.uniform_capacity {
            let cap = n.next_power_of_two();
            (self.uniform_buffer, self.draw_bind_group) = Self::make_uniforms(&self.device, &self.draw_layout, self.uniform_stride, cap);
            self.uniform_capacity = cap;
        }
        if n > 0 {
            let mut bytes = vec![0u8; (self.uniform_stride * n) as usize];
            for (i, u) in uniforms.iter().enumerate() {
                let off = i * self.uniform_stride as usize;
                bytes[off..off + std::mem::size_of::<DrawUniform>()].copy_from_slice(bytemuck::bytes_of(u));
            }
            self.queue.write_buffer(&self.uniform_buffer, 0, &bytes);
        }

        let targets = self.take_targets(size);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("utl-render") });
        self.fx.upload(&self.device, &self.queue, &plan);
        self.fx.encode_range(&self.device, &mut encoder, &plan, 0..object_passes);

        let canvas_view = targets.canvas.create_view(&Default::default());
        let mask_view = targets.mask.create_view(&Default::default());
        let begin = |encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>, label: &str| {
            encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(label),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime()
        };
        // 描画項目の画像
        let source = |item: &DrawItem| -> Option<&wgpu::BindGroup> {
            let t = self.textures.get(&item.slot)?;
            match (&t.fx, item.premul) {
                (Some(f), true) => Some(&f.bind_group),
                (_, true) => None,
                (_, false) => Some(&t.bind_group),
            }
        };
        let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };

        let mut pass = begin(&mut encoder, &canvas_view, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), "utl-composite");
        for (i, item) in items.iter().enumerate() {
            if let Some((src, out, range)) = canvas_fx.get(&i) {
                drop(pass);
                encoder.copy_texture_to_texture(targets.canvas.as_image_copy(), src.as_image_copy(), extent);
                self.fx.encode_range(&self.device, &mut encoder, &plan, range.clone());
                if let (Some(m), Some(&u)) = (item.mask, partial_uniform.get(&i)) {
                    // 部分フィルタ: 形のマスクを描き、効果をかけた写しをその形(または形の外)だけ重ねる
                    if let Some(mask_bg) = source(&items[m]) {
                        let mut mp = begin(&mut encoder, &mask_view, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), "utl-mask");
                        mp.set_pipeline(&self.pipelines[&(Some(BlendMode::Normal), items[m].premul)]);
                        mp.set_bind_group(0, &self.draw_bind_group, &[(mask_uniform[&m] as u64 * self.uniform_stride) as u32]);
                        mp.set_bind_group(1, mask_bg, &[]);
                        mp.set_bind_group(2, &self.aux_dummy_bind_group, &[]);
                        mp.draw(0..4, 0..1);
                    }
                    let filtered = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("utl-partial"),
                        layout: &self.texture_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&out.texture.create_view(&Default::default())),
                            },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                        ],
                    });
                    pass = begin(&mut encoder, &canvas_view, wgpu::LoadOp::Load, "utl-composite");
                    pass.set_pipeline(&self.pipelines[&(Some(BlendMode::Normal), true)]);
                    pass.set_bind_group(0, &self.draw_bind_group, &[(u as u64 * self.uniform_stride) as u32]);
                    pass.set_bind_group(1, &filtered, &[]);
                    pass.set_bind_group(2, &targets.aux_bind_group, &[]);
                    pass.draw(0..4, 0..1);
                    continue;
                }
                // 効果で広がった余白は捨て、キャンバスと同じ範囲を書き戻す
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &out.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: out.pad.0, y: out.pad.1, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    targets.canvas.as_image_copy(),
                    extent,
                );
                pass = begin(&mut encoder, &canvas_view, wgpu::LoadOp::Load, "utl-composite");
                continue;
            }
            if item.mask_only {
                continue;
            }
            let Some(bind_group) = source(item) else { continue };
            // クリッピング: マスク(上のオブジェクト)を別テクスチャに描く
            if let Some(m) = item.mask
                && let Some(mask_bg) = source(&items[m])
            {
                drop(pass);
                let mut mp = begin(&mut encoder, &mask_view, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), "utl-mask");
                mp.set_pipeline(&self.pipelines[&(Some(BlendMode::Normal), items[m].premul)]);
                mp.set_bind_group(0, &self.draw_bind_group, &[(mask_uniform[&m] as u64 * self.uniform_stride) as u32]);
                mp.set_bind_group(1, mask_bg, &[]);
                mp.set_bind_group(2, &self.aux_dummy_bind_group, &[]);
                mp.draw(0..4, 0..1);
                drop(mp);
                pass = begin(&mut encoder, &canvas_view, wgpu::LoadOp::Load, "utl-composite");
            }
            // 下地を読む合成モード: ここまでのキャンバスを写しておく
            let fixed = match item.blend {
                Blend::Fixed(b) => Some(b),
                Blend::Backdrop(_) => {
                    drop(pass);
                    encoder.copy_texture_to_texture(targets.canvas.as_image_copy(), targets.backdrop.as_image_copy(), extent);
                    pass = begin(&mut encoder, &canvas_view, wgpu::LoadOp::Load, "utl-composite");
                    None
                }
            };
            pass.set_pipeline(&self.pipelines[&(fixed, item.premul)]);
            pass.set_bind_group(0, &self.draw_bind_group, &[(i as u64 * self.uniform_stride) as u32]);
            pass.set_bind_group(1, bind_group, &[]);
            pass.set_bind_group(2, &targets.aux_bind_group, &[]);
            pass.draw(0..4, 0..1);
        }
        drop(pass);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("utl-present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(if alpha { &self.present_alpha_pipeline } else { &self.present_pipeline });
            pass.set_bind_group(0, &targets.present_bind_group, &[]);
            pass.draw(0..4, 0..1);
        }
        self.queue.submit([encoder.finish()]);
        self.put_targets(size, targets);
    }
}
