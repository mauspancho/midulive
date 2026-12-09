// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Render de la composición en la GPU con Metal, directamente sobre IOSurfaces.
//!
//! La app decide las capas y sus uniformes (`DrawQuad`); aquí viven los objetos
//! de Metal (dispositivo, pipelines, texturas) y los pases. Cada quad se dibuja
//! con el mismo shader en los planos Y y CbCr del buffer de destino, así que no
//! hay texturas intermedias ni copias por CPU.
//!
//! CoreImage sólo se usa para decodificar imágenes de archivo una vez.

use crate::macos::ci::{self, ImageExt};
use crate::macos::draw::{Rect, TextLayout};
use crate::macos::frame::{BufferPool, PixelBuffer};
use crate::macos::metal::{self, CachedTexture, MetalTextureCache, RenderEncoderExt};
use crate::types::{ColorMatrix, PixelFormat};
pub use crate::types::{QuadUniforms, TargetFormat};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_image::CIImage;
use objc2_core_video::{CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface, CVPixelBufferGetWidthOfPlane};
use objc2_foundation::{NSString, ns_string};
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCompileOptions, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction,
    MTLPixelFormat, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter, MTLSamplerState,
    MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};

const SHADERS: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Uniforms {
    float4 rect;   // esquinas en clip space: x0, y0 (arriba-izq), x1, y1 (abajo-der)
    float4 color;  // color sólido (modo 0)
    float4 decode; // y_offset, y_scale, c_scale, opacidad
    float4 region; // parte visible de la textura (recorte): u0, v0, u1, v1
    int4 modes;    // origen (0 color, 1 BGRA, 2 NV12), color origen (bit0 = BT.709, bit1 = Display P3),
                   // plano destino (1 = Y, 2 = CbCr), flags destino (bit0 = 709, bit1 = rango vídeo)
    float4 shape;  // forma en px de destino: ancho, alto, radio de las esquinas, grosor del borde
    float4 quad;   // quad en px de destino: ancho, alto; sombra: desenfoque (px), opacidad
    float4 border; // color del borde (rgb)
    int4 fx;       // x: recortar a la forma, y: máscara de persona (textura 2), z: capa de sombra; w: hay recorte de UV
};

struct VertexOut {
    float4 position [[position]];
    float2 uv;
    float2 local; // 0..1 dentro del quad
};

vertex VertexOut layer_vertex(uint vid [[vertex_id]], constant Uniforms &u [[buffer(0)]]) {
    const float2 unit[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(1, 0), float2(1, 1), float2(0, 1),
    };
    float2 p = unit[vid];
    VertexOut out;
    out.position = float4(mix(u.rect.x, u.rect.z, p.x), mix(u.rect.y, u.rect.w, p.y), 0.0, 1.0);
    out.uv = mix(u.region.xy, u.region.zw, p);
    out.local = p;
    return out;
}

// Mantiene la muestra dentro del recorte: el filtrado lineal no debe mezclar
// el texel vecino que queda fuera (aparecería como una línea en el borde).
float2 inside(float2 uv, constant Uniforms &u, float2 size) {
    if (!u.fx.w) return uv; // El sampler ClampToEdge ya limita la textura completa.
    float4 region = u.region;
    float2 half_texel = 0.5 / size;
    float2 mid = (region.xy + region.zw) * 0.5;
    float2 lo = min(region.xy + half_texel, mid);
    float2 hi = max(region.zw - half_texel, mid);
    return clamp(uv, lo, hi);
}

// Muestreo nítido para reducciones >1,25× (p. ej. pantalla 4K Retina o cámara 4K → 1080p):
// filtro Lanczos-2 separable de 4×4 taps en espacio de píxel de destino. Sólo
// filtra bien hasta 2×: con más reducción las muestras se saltan texels (moiré
// en el texto fino). Lo que se reduce más llega ya reducido por `box_fragment`
// (ver `Compositor::reduce_strong_downscales`). Para cualquier plano.
float4 sample_filtered(texture2d<float> t, sampler smp, float2 uv, constant Uniforms &u) {
    float2 size = float2(t.get_width(), t.get_height());
    float2 dst_step = (u.region.zw - u.region.xy) / max(u.quad.xy, float2(1.0));
    float2 scale = dst_step * size;
    if (max(scale.x, scale.y) <= 1.25) {
        return t.sample(smp, inside(uv, u, size));
    }
    const float off[4] = { -1.25, -0.4167, 0.4167, 1.25 };
    const float w[4]   = { -0.0704, 0.5704, 0.5704, -0.0704 };
    float4 sum = float4(0.0);
    for (int j = 0; j < 4; j++) {
        float4 row = float4(0.0);
        for (int i = 0; i < 4; i++) {
            float2 p = inside(uv + float2(off[i], off[j]) * dst_step, u, size);
            row += t.sample(smp, p) * w[i];
        }
        sum += row * w[j];
    }
    return sum;
}

float4 sample_bgra(texture2d<float> t, sampler smp, float2 uv, constant Uniforms &u) {
    float4 sum = saturate(sample_filtered(t, smp, uv, u));
    sum.rgb = min(sum.rgb, sum.aaa);
    return sum;
}

float sample_luma(texture2d<float> t, sampler smp, float2 uv, constant Uniforms &u) {
    return saturate(sample_filtered(t, smp, uv, u).r);
}

// Distancia con signo (en px) al rectángulo redondeado centrado: negativa dentro.
float rounded_box(float2 p, float2 half_size, float r) {
    r = clamp(r, 0.0, min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// Máscara de la persona con contraste: lo que Vision ve a medias (fondo que
// asoma, objetos dudosos) desaparece y el borde se afila sin perder el antialias.
float matte(texture2d<float> person, sampler smp, float2 uv) {
    return smoothstep(0.3, 0.7, person.sample(smp, uv).r);
}

float3 srgb_to_linear(float3 c) {
    return select(pow((c + 0.055) / 1.055, 2.4), c / 12.92, c <= 0.04045);
}

float3 linear_to_srgb(float3 c) {
    c = saturate(c);
    return select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
}

// Convierte primarios Display P3 (D65) a sRGB / Rec. 709 en luz lineal.
float3 p3_to_srgb(float3 c) {
    float3 lin = srgb_to_linear(saturate(c));
    float3 out = float3(
         1.2249401 * lin.r - 0.2249401 * lin.g,
        -0.0420569 * lin.r + 1.0420569 * lin.g,
        -0.0196376 * lin.r - 0.0786361 * lin.g + 1.0982737 * lin.b
    );
    return linear_to_srgb(out);
}

float4 to_target(float3 rgb, float alpha, constant Uniforms &u) {
    bool bt709 = (u.modes.w & 1) != 0;
    bool video_range = (u.modes.w & 2) != 0;
    float3 k = bt709 ? float3(0.2126, 0.7152, 0.0722) : float3(0.299, 0.587, 0.114);
    float luma = dot(k, rgb); // premultiplicada
    if (u.modes.z == 1) {
        float value = video_range ? (16.0 / 255.0) * alpha + luma * (219.0 / 255.0) : luma;
        return float4(value, 0.0, 0.0, alpha);
    }
    float cb = (rgb.b - luma) / (bt709 ? 1.8556 : 1.772);
    float cr = (rgb.r - luma) / (bt709 ? 1.5748 : 1.402);
    float scale = video_range ? 224.0 / 255.0 : 1.0;
    float center = video_range ? 128.0 / 255.0 : 0.5;
    return float4(center * alpha + cb * scale, center * alpha + cr * scale, 0.0, alpha);
}

fragment float4 layer_fragment(VertexOut in [[stage_in]],
                               constant Uniforms &u [[buffer(0)]],
                               texture2d<float> tex0 [[texture(0)]],
                               texture2d<float> tex1 [[texture(1)]],
                               texture2d<float> person [[texture(2)]],
                               sampler smp [[sampler(0)]]) {
    float opacity = u.decode.w;

    // Sombra: negro con la forma (o la silueta de la persona) desenfocada.
    if (u.fx.z == 1) {
        float a;
        if (u.fx.y == 1) {
            float2 step = u.quad.z / max(u.quad.xy, float2(1.0)) * (u.region.zw - u.region.xy);
            float sum = 0.0;
            for (int i = -1; i <= 1; i++) {
                for (int j = -1; j <= 1; j++) {
                    sum += matte(person, smp, in.uv + float2(i, j) * step);
                }
            }
            a = sum / 9.0;
        } else {
            float2 p = (in.local - 0.5) * u.quad.xy;
            float d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
            float blur = max(u.quad.z, 0.5);
            a = 1.0 - smoothstep(-blur, blur, d);
        }
        a *= u.quad.w * opacity;
        return to_target(float3(0.0), a, u);
    }

    // Color premultiplicado de la capa.
    float3 rgb;
    float alpha;
    if (u.modes.x == 0) {
        rgb = u.color.rgb * opacity;
        alpha = opacity;
    } else if (u.modes.x == 1) {
        float4 c = sample_bgra(tex0, smp, in.uv, u); // ya premultiplicado
        if ((u.modes.y & 2) != 0 && c.a > 0.0001) {
            c.rgb = p3_to_srgb(c.rgb / c.a) * c.a;
        }
        rgb = c.rgb * opacity;
        alpha = c.a * opacity;
    } else {
        float y = (sample_luma(tex0, smp, in.uv, u) - u.decode.x) * u.decode.y;
        float c_center = (u.decode.x > 0.0) ? (128.0 / 255.0) : 0.5;
        // El croma (a media resolución) con el mismo filtro: con su propio
        // tamaño, su reducción es la mitad que la de la luma.
        float2 c = (saturate(sample_filtered(tex1, smp, in.uv, u).rg) - c_center) * u.decode.z;
        float3 v;
        if ((u.modes.y & 1) != 0) {
            v = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
        } else {
            v = float3(y + 1.402 * c.y, y - 0.3441 * c.x - 0.7141 * c.y, y + 1.772 * c.x);
        }
        if ((u.modes.y & 2) != 0) {
            v = p3_to_srgb(v);
        }
        rgb = saturate(v) * opacity;
        alpha = opacity;
    }

    // Quitar el fondo: la máscara de Vision deja sólo a la persona.
    if (u.fx.y == 1) {
        float m = matte(person, smp, in.uv);
        rgb *= m;
        alpha *= m;
    }

    // Máscara redondeada o circular y borde (antialias de 1 px).
    if (u.fx.x == 1) {
        float2 p = (in.local - 0.5) * u.quad.xy;
        float d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
        float outer = saturate(0.5 - d);
        float bw = u.shape.w;
        if (bw > 0.0) {
            float inner = saturate(0.5 - (d + bw));
            float ring = outer - inner;
            rgb = rgb * inner + u.border.rgb * ring * opacity;
            alpha = alpha * inner + ring * opacity;
        } else {
            rgb *= outer;
            alpha *= outer;
        }
    }
    return to_target(rgb, alpha, u);
}

// Reducción previa por bloques: cada texel de salida es la media de un bloque
// de n×n texels de origen (n potencia de 2), con muestras bilineales en la
// esquina de cada 2×2. Triángulo que cubre todo el destino.
struct BoxOut {
    float4 position [[position]];
};

vertex BoxOut box_vertex(uint vid [[vertex_id]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    BoxOut out;
    out.position = float4(p * 2.0 - 1.0, 0.0, 1.0);
    return out;
}

fragment float4 box_fragment(BoxOut in [[stage_in]],
                             constant float4 &params [[buffer(0)]], // n, ancho y alto de salida
                             texture2d<float> src [[texture(0)]],
                             sampler smp [[sampler(0)]]) {
    float2 out_size = params.yz;
    float2 block = 1.0 / out_size;
    float2 origin = floor(in.position.xy) * block;
    int m = max(int(params.x) / 2, 1);
    float4 sum = float4(0.0);
    for (int j = 0; j < m; j++) {
        for (int i = 0; i < m; i++) {
            sum += src.sample(smp, origin + (float2(i, j) + 0.5) / float(m) * block);
        }
    }
    return sum / float(m * m);
}
"#;

type CommandBuffer = ProtocolObject<dyn MTLCommandBuffer>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

/// Dispositivo, cola, pipelines y sampler de la composición. Se comparte entre
/// los lienzos: `clone` sólo retiene los mismos objetos de Metal.
#[derive(Clone)]
pub struct Gpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline_y: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    pipeline_cbcr: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    /// `box_fragment` para BGRA, luma y croma.
    reduce: [(MTLPixelFormat, Retained<ProtocolObject<dyn MTLRenderPipelineState>>); 3],
    sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
}

fn build_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    format: MTLPixelFormat,
) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vertex = library.newFunctionWithName(ns_string!("layer_vertex"))?;
    let fragment = library.newFunctionWithName(ns_string!("layer_fragment"))?;
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setVertexFunction(Some(&vertex));
    descriptor.setFragmentFunction(Some(&fragment));
    let attachment = metal::pipeline_color_attachment(&descriptor);
    attachment.setPixelFormat(format);
    // Mezcla "source-over" con color premultiplicado.
    attachment.setBlendingEnabled(true);
    attachment.setRgbBlendOperation(MTLBlendOperation::Add);
    attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
    attachment.setSourceRGBBlendFactor(MTLBlendFactor::One);
    attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    match device.newRenderPipelineStateWithDescriptor_error(&descriptor) {
        Ok(state) => Some(state),
        Err(e) => {
            log::warn!("Metal: no se pudo crear el pipeline: {}", e.localizedDescription());
            None
        }
    }
}

fn build_reduce_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    format: MTLPixelFormat,
) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vertex = library.newFunctionWithName(ns_string!("box_vertex"))?;
    let fragment = library.newFunctionWithName(ns_string!("box_fragment"))?;
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setVertexFunction(Some(&vertex));
    descriptor.setFragmentFunction(Some(&fragment));
    metal::pipeline_color_attachment(&descriptor).setPixelFormat(format);
    match device.newRenderPipelineStateWithDescriptor_error(&descriptor) {
        Ok(state) => Some(state),
        Err(e) => {
            log::warn!("Metal: no se pudo crear el pipeline de reducción: {}", e.localizedDescription());
            None
        }
    }
}

impl Gpu {
    /// Crea el dispositivo y compila los shaders. `None` si no hay Metal.
    pub fn prepare() -> Option<Self> {
        let device = MTLCreateSystemDefaultDevice()?;
        let queue = device.newCommandQueue()?;
        let library = match device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), Some(&MTLCompileOptions::new()))
        {
            Ok(library) => library,
            Err(e) => {
                log::warn!("Metal: error compilando shaders: {}", e.localizedDescription());
                return None;
            }
        };
        let pipeline_y = build_pipeline(&device, &library, MTLPixelFormat::R8Unorm)?;
        let pipeline_cbcr = build_pipeline(&device, &library, MTLPixelFormat::RG8Unorm)?;
        let reduce = [MTLPixelFormat::BGRA8Unorm, MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm]
            .map(|format| build_reduce_pipeline(&device, &library, format).map(|p| (format, p)));
        let [Some(r0), Some(r1), Some(r2)] = reduce else { return None };
        let reduce = [r0, r1, r2];
        let sampler_desc = MTLSamplerDescriptor::new();
        sampler_desc.setMinFilter(MTLSamplerMinMagFilter::Linear);
        sampler_desc.setMagFilter(MTLSamplerMinMagFilter::Linear);
        sampler_desc.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
        sampler_desc.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
        let sampler = device.newSamplerStateWithDescriptor(&sampler_desc)?;
        Some(Self { device, queue, pipeline_y, pipeline_cbcr, reduce, sampler })
    }

    /// Nombre del dispositivo (p. ej. «Apple M3»).
    pub fn name(&self) -> String {
        self.device.name().to_string()
    }

    /// Identificador del dispositivo en el registro de IOKit (para leer su uso).
    pub fn registry_id(&self) -> u64 {
        self.device.registryID()
    }
}

/// Imagen estática (archivo, texto, tarjeta) en un buffer BGRA premultiplicado.
/// Su textura Metal se crea al dibujarla por primera vez y vive exactamente lo
/// que la imagen: se comparte entre los dos lienzos y nunca retiene una captura.
pub struct GpuImage {
    buffer: PixelBuffer,
    texture: std::cell::OnceCell<Texture>,
}

impl GpuImage {
    pub fn new(buffer: PixelBuffer) -> Self {
        Self { buffer, texture: Default::default() }
    }

    pub fn buffer(&self) -> &PixelBuffer {
        &self.buffer
    }

    /// Memoria que ocupa (4 bytes por píxel).
    pub fn bytes(&self) -> u64 {
        self.buffer.width() as u64 * self.buffer.height() as u64 * 4
    }

    /// ¿Ya tiene su textura en la GPU?
    pub fn uploaded(&self) -> bool {
        self.texture.get().is_some()
    }
}

/// Planos Y y CbCr de un destino ya dibujado en el mismo envío: otra pasada los
/// lee (transiciones, preview escalado) y el driver ve la dependencia.
#[derive(Clone)]
pub struct TargetPlanes([Texture; 2]);

/// De dónde sale el color de un quad.
pub enum QuadSource<'a> {
    /// Color sólido (`QuadUniforms::color`).
    None,
    /// Frame BGRA.
    Bgra(&'a PixelBuffer),
    /// Frame NV12 (planos Y y CbCr).
    Nv12(&'a PixelBuffer),
    /// Imagen estática.
    Image(&'a GpuImage),
    /// Planos dibujados antes en el mismo envío.
    Rendered(&'a TargetPlanes),
}

/// Un quad listo para dibujar: sus uniformes, su origen y la máscara de la
/// persona. Si la máscara tiene textura, `Renderer::draw` pone `fx[1] = 1`.
pub struct DrawQuad<'a> {
    pub uniforms: QuadUniforms,
    pub source: QuadSource<'a>,
    pub mask: Option<&'a PixelBuffer>,
}

/// Un envío a la GPU en preparación: los pases se encolan en él y se envían
/// juntos con `Renderer::commit`.
pub struct Batch(Retained<CommandBuffer>);

/// Envío a Metal ya encolado (`commit`), pendiente de `waitUntilCompleted`.
pub struct PendingRender {
    command: Retained<CommandBuffer>,
    buffer: PixelBuffer,
    preview: Option<PixelBuffer>,
}

// Sólo guarda descriptores. Las superficies de captura y de los pools conservan
// su ciclo de vida aunque cambien las resoluciones o desaparezca una fuente.
type TextureLayout = (MTLPixelFormat, usize, usize, MTLTextureUsage);
const MAX_TEXTURE_LAYOUTS: usize = 24;

/// Estado de render de un lienzo: texturas de los buffers, descriptores y
/// copias reducidas que se reutilizan entre frames.
pub struct Renderer {
    gpu: Gpu,
    tex_cache: Option<MetalTextureCache>,
    in_flight_textures: Vec<CachedTexture>,
    frames_since_flush: u32,
    descriptors: std::collections::VecDeque<(TextureLayout, Retained<MTLTextureDescriptor>)>,
    /// Copias reducidas de las texturas que se reducen mucho (ver `reduce_strong_downscales`).
    reduced_pool: Vec<Texture>,
}

/// Una capa lista para dibujar: sus uniformes y sus texturas (plano principal,
/// croma y máscara de la persona).
type PreparedLayer = (QuadUniforms, Option<Texture>, Option<Texture>, Option<Texture>);

/// Texturas reducidas que se conservan para los frames siguientes.
const REDUCED_POOL_MAX: usize = 6;

/// Reducción (texels de origen por píxel de destino, en el eje mayor) con la
/// que se dibujará `texture` en la capa.
fn downscale(uniforms: &QuadUniforms, texture: &Texture) -> f32 {
    let [u0, v0, u1, v1] = uniforms.region;
    let sx = (u1 - u0).abs() * texture.width() as f32 / uniforms.quad[0].max(1.0);
    let sy = (v1 - v0).abs() * texture.height() as f32 / uniforms.quad[1].max(1.0);
    sx.max(sy)
}

/// Factor de reducción previa (potencia de 2) que deja `scale` en 2× o menos.
fn reduction_factor(scale: f32) -> usize {
    if scale <= 2.5 {
        return 1;
    }
    let levels = (scale / 2.0).log2().ceil().clamp(1.0, 6.0) as u32;
    1 << levels
}

impl Renderer {
    pub fn new(gpu: &Gpu) -> Self {
        let tex_cache = MetalTextureCache::new(&gpu.device);
        Self {
            gpu: gpu.clone(),
            tex_cache,
            in_flight_textures: Vec::with_capacity(16),
            frames_since_flush: 0,
            descriptors: Default::default(),
            reduced_pool: Vec::new(),
        }
    }

    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Empieza un envío a la cola Metal.
    pub fn begin(&self) -> Option<Batch> {
        self.gpu.queue.commandBuffer().map(Batch)
    }

    /// Encola en `batch` el dibujo de `quads` en los planos de `target` (NV12),
    /// borrados antes al color `clear` (Y, Cb, Cr). Con `sampled`, otra pasada
    /// del mismo envío puede leer los planos devueltos.
    pub fn draw(
        &mut self,
        batch: &Batch,
        quads: &[DrawQuad],
        target: &PixelBuffer,
        format: TargetFormat,
        clear: [f64; 3],
        sampled: bool,
    ) -> Option<TargetPlanes> {
        let usage = if sampled {
            MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead
        } else {
            MTLTextureUsage::RenderTarget
        };
        let planes = self.nv12_textures(target, usage)?;
        // Texturas de origen (una vez por capa, compartidas por ambos pases).
        let mut prepared: Vec<PreparedLayer> = Vec::with_capacity(quads.len());
        for quad in quads {
            let mut uniforms = quad.uniforms;
            let person = match quad.mask {
                Some(mask) => match self.plane_texture(mask, 0, MTLPixelFormat::R8Unorm, MTLTextureUsage::ShaderRead) {
                    Some(texture) => {
                        uniforms.fx[1] = 1;
                        Some(texture)
                    }
                    None => None,
                },
                None => None,
            };
            match quad.source {
                QuadSource::None => prepared.push((uniforms, None, None, person)),
                QuadSource::Rendered(TargetPlanes([y, cbcr])) => {
                    prepared.push((uniforms, Some(y.clone()), Some(cbcr.clone()), None));
                }
                QuadSource::Image(image) => {
                    let texture = match image.texture.get() {
                        Some(texture) => texture.clone(),
                        None => {
                            let (w, h) = (image.buffer.width(), image.buffer.height());
                            let Some(texture) = self.uncached_plane_texture(
                                &image.buffer,
                                0,
                                MTLPixelFormat::BGRA8Unorm,
                                w,
                                h,
                                MTLTextureUsage::ShaderRead,
                            ) else {
                                continue;
                            };
                            let _ = image.texture.set(texture.clone());
                            texture
                        }
                    };
                    prepared.push((uniforms, Some(texture), None, person));
                }
                QuadSource::Bgra(frame) => {
                    let Some(tex) = self.plane_texture(frame, 0, MTLPixelFormat::BGRA8Unorm, MTLTextureUsage::ShaderRead) else {
                        continue;
                    };
                    prepared.push((uniforms, Some(tex), None, person));
                }
                QuadSource::Nv12(frame) => {
                    let Some([y, c]) = self.nv12_textures(frame, MTLTextureUsage::ShaderRead) else { continue };
                    prepared.push((uniforms, Some(y), Some(c), person));
                }
            }
        }

        self.reduce_strong_downscales(&mut prepared, &batch.0)?;

        let TargetFormat::Nv12 { bt601, video_range } = format;
        let flags = (!bt601) as i32 | ((video_range as i32) << 1);
        let [y, cb, cr] = clear;
        let passes = [
            (&planes[0], &self.gpu.pipeline_y, 1i32, [y, 0.0]),
            (&planes[1], &self.gpu.pipeline_cbcr, 2i32, [cb, cr]),
        ];
        for (texture, pipeline, plane_mode, clear) in passes {
            let descriptor = MTLRenderPassDescriptor::new();
            let attachment = metal::pass_color_attachment(&descriptor);
            attachment.setTexture(Some(texture));
            attachment.setLoadAction(MTLLoadAction::Clear);
            attachment.setStoreAction(MTLStoreAction::Store);
            attachment.setClearColor(MTLClearColor { red: clear[0], green: clear[1], blue: 0.0, alpha: 1.0 });
            let encoder = batch.0.renderCommandEncoderWithDescriptor(&descriptor)?;
            encoder.setViewport(MTLViewport {
                originX: 0.0,
                originY: 0.0,
                width: texture.width() as f64,
                height: texture.height() as f64,
                znear: 0.0,
                zfar: 1.0,
            });
            encoder.setRenderPipelineState(pipeline);
            encoder.set_fragment_sampler(&self.gpu.sampler, 0);
            for (uniforms, tex0, tex1, person) in &prepared {
                let mut uniforms = *uniforms;
                uniforms.modes[2] = plane_mode;
                uniforms.modes[3] = flags;
                encoder.set_vertex_value(&uniforms, 0);
                encoder.set_fragment_value(&uniforms, 0);
                encoder.set_fragment_texture(tex0.as_deref(), 0);
                encoder.set_fragment_texture(tex1.as_deref().or(tex0.as_deref()), 1);
                encoder.set_fragment_texture(person.as_deref(), 2);
                encoder.draw_triangles(0, 6);
            }
            encoder.endEncoding();
        }
        Some(TargetPlanes(planes))
    }

    /// Envía `batch` a la GPU sin esperar. `output` y `preview` son los buffers
    /// que devolverá `complete`.
    pub fn commit(&mut self, batch: Batch, output: PixelBuffer, preview: Option<PixelBuffer>) -> PendingRender {
        batch.0.commit();
        PendingRender { command: batch.0, buffer: output, preview }
    }

    /// Descarta un envío que no se pudo preparar.
    pub fn cancel(&mut self, batch: Batch) {
        self.in_flight_textures.clear();
        drop(batch);
    }

    /// Espera a la GPU. Devuelve los buffers del envío si terminó bien.
    pub fn complete(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        pending.command.waitUntilCompleted();
        self.in_flight_textures.clear();
        self.frames_since_flush = self.frames_since_flush.wrapping_add(1);
        if self.frames_since_flush.is_multiple_of(60)
            && let Some(cache) = &self.tex_cache
        {
            cache.flush();
        }
        (pending.command.status() == MTLCommandBufferStatus::Completed).then_some((pending.buffer, pending.preview))
    }

    /// El lienzo queda inactivo: suelta las texturas de los buffers.
    pub fn release_unused(&mut self) {
        self.in_flight_textures.clear();
        if let Some(cache) = &self.tex_cache {
            cache.flush();
        }
    }

    fn nv12_textures(&mut self, buffer: &PixelBuffer, usage: MTLTextureUsage) -> Option<[Texture; 2]> {
        Some([
            self.plane_texture(buffer, 0, MTLPixelFormat::R8Unorm, usage)?,
            self.plane_texture(buffer, 1, MTLPixelFormat::RG8Unorm, usage)?,
        ])
    }

    fn plane_texture(&mut self, buffer: &PixelBuffer, plane: usize, format: MTLPixelFormat, usage: MTLTextureUsage) -> Option<Texture> {
        let width = CVPixelBufferGetWidthOfPlane(buffer.as_cv(), plane);
        let height = CVPixelBufferGetHeightOfPlane(buffer.as_cv(), plane);
        // Los buffers no planares (BGRA) devuelven 0 en las consultas por plano.
        let (width, height) = if width == 0 { (buffer.width(), buffer.height()) } else { (width, height) };
        if let Some(cache) = &self.tex_cache
            && let Some(cached) = cache.texture(buffer, plane, format, width, height, usage)
        {
            let texture = cached.texture.clone();
            self.in_flight_textures.push(cached);
            return Some(texture);
        }
        self.uncached_plane_texture(buffer, plane, format, width, height, usage)
    }

    fn uncached_plane_texture(
        &mut self,
        buffer: &PixelBuffer,
        plane: usize,
        format: MTLPixelFormat,
        width: usize,
        height: usize,
        usage: MTLTextureUsage,
    ) -> Option<Texture> {
        let surface = CVPixelBufferGetIOSurface(Some(buffer.as_cv()))?;
        let layout = (format, width, height, usage);
        let descriptor = if let Some((_, hit)) = self.descriptors.iter().find(|(key, _)| *key == layout) {
            hit
        } else {
            let descriptor = metal::texture_2d_descriptor(format, width, height)?;
            descriptor.setUsage(usage);
            if self.descriptors.len() == MAX_TEXTURE_LAYOUTS {
                self.descriptors.pop_front();
            }
            self.descriptors.push_back((layout, descriptor));
            &self.descriptors.back()?.1
        };
        self.gpu.device.newTextureWithDescriptor_iosurface_plane(descriptor, &surface, plane)
    }

    /// Las texturas que se reducen más de 2,5× (una pantalla 4K en un recuadro
    /// o en el lienzo vertical) se sustituyen por una copia reducida por bloques
    /// hasta que quede 2× o menos: el Lanczos de 4 taps sólo filtra bien hasta
    /// ahí y, sin ella, las líneas finas y el texto salen con moiré y parpadean
    /// al moverse. Sale en la GPU, en el mismo comando, antes de dibujar.
    fn reduce_strong_downscales(
        &mut self,
        prepared: &mut [PreparedLayer],
        command: &CommandBuffer,
    ) -> Option<()> {
        let mut used = vec![false; self.reduced_pool.len()];
        for (uniforms, tex0, tex1, _) in prepared.iter_mut() {
            for slot in [tex0, tex1] {
                let Some(texture) = slot.as_ref() else { continue };
                let n = reduction_factor(downscale(uniforms, texture));
                if n == 1 {
                    continue;
                }
                let format = texture.pixelFormat();
                let Some((_, pipeline)) = self.gpu.reduce.iter().find(|(f, _)| *f == format) else { continue };
                let (w, h) = (texture.width().div_ceil(n), texture.height().div_ceil(n));
                let free = self.reduced_pool.iter().enumerate().position(|(i, r)| {
                    !used[i] && r.pixelFormat() == format && (r.width(), r.height()) == (w, h)
                });
                let ix = match free {
                    Some(ix) => ix,
                    None => {
                        let Some(created) = metal::private_texture(&self.gpu.device, format, w, h) else {
                            continue;
                        };
                        self.reduced_pool.push(created);
                        used.push(false);
                        self.reduced_pool.len() - 1
                    }
                };
                used[ix] = true;
                let reduced = self.reduced_pool[ix].clone();
                let descriptor = MTLRenderPassDescriptor::new();
                let attachment = metal::pass_color_attachment(&descriptor);
                attachment.setTexture(Some(&reduced));
                attachment.setLoadAction(MTLLoadAction::DontCare);
                attachment.setStoreAction(MTLStoreAction::Store);
                let encoder = command.renderCommandEncoderWithDescriptor(&descriptor)?;
                encoder.setRenderPipelineState(pipeline);
                encoder.set_fragment_sampler(&self.gpu.sampler, 0);
                encoder.set_fragment_value(&[n as f32, w as f32, h as f32, 0.0], 0);
                encoder.set_fragment_texture(Some(texture), 0);
                encoder.draw_triangles(0, 3);
                encoder.endEncoding();
                *slot = Some(reduced);
            }
        }
        // Se conservan las usadas ahora y, de las demás, las más recientes.
        while self.reduced_pool.len() > REDUCED_POOL_MAX {
            let Some(ix) = used.iter().position(|u| !u) else { break };
            self.reduced_pool.remove(ix);
            used.remove(ix);
        }
        Some(())
    }
}

fn load(path: &str) -> Option<Retained<CIImage>> {
    if path.is_empty() || !std::path::Path::new(path).is_file() {
        return None;
    }
    ci::load(path)
}

/// Dibuja una imagen de CoreImage en un buffer BGRA premultiplicado con `device`.
fn rasterize_on(device: &ProtocolObject<dyn MTLDevice>, image: Retained<CIImage>) -> Option<PixelBuffer> {
    let extent = image.bounds();
    let (w, h) = (extent.size.width.ceil(), extent.size.height.ceil());
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 || w > 16384.0 || h > 16384.0 {
        return None;
    }
    // `ci::render` vacía las cachés de CoreImage al acabar (retiene cientos de MB).
    let pool = BufferPool::new(w as u32, h as u32, PixelFormat::Bgra8, ColorMatrix::Bt709)?;
    let mut buffer = pool.next_mut()?;
    let color_space = crate::macos::cg::srgb()?;
    ci::render(device, &image, &mut buffer, extent, &color_space);
    Some(buffer.into_shared())
}

/// Imagen de un archivo (PNG, JPEG, HEIC…) en un buffer BGRA premultiplicado,
/// para `GpuImage::new`. Tarda decenas de ms: no es para el hilo de composición.
pub fn load_image(path: &str) -> Option<PixelBuffer> {
    let device = MTLCreateSystemDefaultDevice()?;
    rasterize_on(&device, load(path)?)
}

/// Tamaño en píxeles de una imagen en disco.
pub fn image_size(path: &str) -> Option<(f32, f32)> {
    let extent = load(path)?.bounds();
    Some((extent.size.width as f32, extent.size.height as f32))
}

/// Referencia de CoreImage para los tests de paridad de las tarjetas (sólo
/// macOS). Con `size`, compone sobre un fondo transparente de ese tamaño los
/// rectángulos redondeados (`fills`: caja, color sRGB con alfa y radio) y los
/// textos (`texts`: texto y origen de su caja), en orden, y recorta al tamaño.
/// Sin `size`, es el único texto tal cual.
pub fn core_image_reference(
    size: Option<(f64, f64)>,
    fills: &[(Rect, [f64; 4], f64)],
    texts: &[(&TextLayout, (f64, f64))],
) -> Option<PixelBuffer> {
    let device = MTLCreateSystemDefaultDevice()?;
    let image = match size {
        None => {
            let [(text, _)] = texts else { return None };
            ci::layout_image(text)?
        }
        Some((w, h)) => {
            let bounds = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
            let mut image = ci::rounded_rect(bounds, 0.0, [0.0; 4])?;
            for (rect, fill, radius) in fills {
                let shape_rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(rect.w, rect.h));
                let shape = ci::rounded_rect(shape_rect, radius.min(rect.w.min(rect.h) / 2.0), *fill)?;
                image = shape.translated(rect.x, rect.y).over(&image);
            }
            for (text, origin) in texts {
                let text = ci::layout_image(text)?;
                let extent = text.bounds();
                image = text.translated(origin.0 - extent.origin.x, origin.1 - extent.origin.y).over(&image);
            }
            image.cropped(bounds)
        }
    };
    rasterize_on(&device, image)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Medido antes de mover `Uniforms` fuera del compositor: 144 bytes con
    /// alineación 4 (todos los campos son de 4 bytes). Metal copia los bytes, así
    /// que la alineación del valor en Rust no le afecta.
    const EXPECTED_SIZE: usize = 144;

    #[test]
    fn uniforms_layout_is_stable() {
        assert_eq!(std::mem::size_of::<QuadUniforms>(), EXPECTED_SIZE);
        assert_eq!(std::mem::align_of::<QuadUniforms>(), 4);
    }

    #[test]
    fn missing_files_have_no_image() {
        assert!(load_image("").is_none());
        assert!(image_size("/no/existe.png").is_none());
    }
}
