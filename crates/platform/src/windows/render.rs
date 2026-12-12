// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Render de la composición con Direct3D 11 sobre texturas propias.
//!
//! La aplicación decide las capas y sus uniformes (`DrawQuad`); aquí viven el
//! dispositivo, los shaders, las texturas y los pases. Cada quad se dibuja con
//! el mismo shader en los planos Y y CbCr del destino NV12 (dos texturas), así
//! que no hay texturas intermedias por capa.
//!
//! A diferencia de macOS, los frames viven en memoria de la CPU (captura GDI,
//! codificador por software), así que las fuentes se suben a textura al
//! dibujarlas y el resultado se lee de la GPU al terminar el envío. Cuando la
//! captura pase a WGC, el mismo contrato admitirá frames respaldados por
//! textura sin copias.

use super::frame::PixelBuffer;
pub use crate::types::{ColorMatrix, QuadUniforms, TargetFormat};
use std::cell::OnceCell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::size_of;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob, ID3DInclude,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer,
    ID3D11ClassLinkage, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{BOOL, Interface, s};

/// Shaders de las capas, portados del MSL de macOS. Un quad son seis vértices
/// generados por `SV_VertexID`; no hay búfer de vértices.
const LAYER_HLSL: &str = r#"
cbuffer Uniforms : register(b0)
{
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

Texture2D<float4> tex0 : register(t0);
Texture2D<float4> tex1 : register(t1);
Texture2D<float4> person : register(t2);
SamplerState smp : register(s0);

struct VertexOut
{
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    float2 local : TEXCOORD1;
};

VertexOut layer_vertex(uint vid : SV_VertexID)
{
    const float2 unit[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(1, 0), float2(1, 1), float2(0, 1)
    };
    float2 p = unit[vid];
    VertexOut o;
    o.position = float4(lerp(rect.x, rect.z, p.x), lerp(rect.y, rect.w, p.y), 0.0, 1.0);
    o.uv = lerp(region.xy, region.zw, p);
    o.local = p;
    return o;
}

// Mantiene la muestra dentro del recorte: el filtrado lineal no debe mezclar
// el texel vecino que queda fuera (aparecería como una línea en el borde).
float2 inside_uv(float2 uv, float2 size)
{
    if (fx.w == 0) return uv; // El sampler ClampToEdge ya limita la textura completa.
    float2 half_texel = 0.5 / size;
    float2 mid = (region.xy + region.zw) * 0.5;
    float2 lo = min(region.xy + half_texel, mid);
    float2 hi = max(region.zw - half_texel, mid);
    return clamp(uv, lo, hi);
}

// Muestreo nítido para reducciones >1,25× (p. ej. pantalla 4K Retina o cámara 4K → 1080p):
// filtro Lanczos-2 separable de 4×4 taps en espacio de píxel de destino. Sólo
// filtra bien hasta 2×: con más reducción las muestras se saltan texels (moiré
// en el texto fino). Lo que se reduce más llega ya reducido por `box_fragment`.
float4 sample_filtered(Texture2D<float4> t, float2 uv)
{
    uint tex_w, tex_h;
    t.GetDimensions(tex_w, tex_h);
    float2 size = float2(tex_w, tex_h);
    float2 dst_step = (region.zw - region.xy) / max(quad.xy, float2(1.0, 1.0));
    float2 scale = dst_step * size;
    if (max(scale.x, scale.y) <= 1.25)
    {
        return t.Sample(smp, inside_uv(uv, size));
    }
    const float off[4] = { -1.25, -0.4167, 0.4167, 1.25 };
    const float w[4] = { -0.0704, 0.5704, 0.5704, -0.0704 };
    float4 sum = float4(0.0, 0.0, 0.0, 0.0);
    [unroll] for (int j = 0; j < 4; j++)
    {
        float4 row = float4(0.0, 0.0, 0.0, 0.0);
        [unroll] for (int i = 0; i < 4; i++)
        {
            float2 p = inside_uv(uv + float2(off[i], off[j]) * dst_step, size);
            row += t.Sample(smp, p) * w[i];
        }
        sum += row * w[j];
    }
    return sum;
}

float4 sample_bgra(Texture2D<float4> t, float2 uv)
{
    float4 c = saturate(sample_filtered(t, uv));
    c.rgb = min(c.rgb, c.aaa);
    return c;
}

float sample_luma(Texture2D<float4> t, float2 uv)
{
    return saturate(sample_filtered(t, uv).r);
}

// Distancia con signo (en px) al rectángulo redondeado centrado: negativa dentro.
float rounded_box(float2 p, float2 half_size, float r)
{
    r = clamp(r, 0.0, min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// Máscara de la persona con contraste: lo que Vision ve a medias (fondo que
// asoma, objetos dudosos) desaparece y el borde se afila sin perder el antialias.
float matte(float2 uv)
{
    return smoothstep(0.3, 0.7, person.Sample(smp, uv).r);
}

float srgb_to_linear(float c)
{
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}

float linear_to_srgb(float c)
{
    c = saturate(c);
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

// Convierte primarios Display P3 (D65) a sRGB / Rec. 709 en luz lineal.
float3 p3_to_srgb(float3 c)
{
    float3 lin = float3(srgb_to_linear(saturate(c.r)), srgb_to_linear(saturate(c.g)), srgb_to_linear(saturate(c.b)));
    float3 res = float3(
         1.2249401 * lin.r - 0.2249401 * lin.g,
        -0.0420569 * lin.r + 1.0420569 * lin.g,
        -0.0196376 * lin.r - 0.0786361 * lin.g + 1.0982737 * lin.b
    );
    return float3(linear_to_srgb(res.r), linear_to_srgb(res.g), linear_to_srgb(res.b));
}

float4 to_target(float3 rgb, float alpha)
{
    bool bt709 = (modes.w & 1) != 0;
    bool video_range = (modes.w & 2) != 0;
    float3 k = bt709 ? float3(0.2126, 0.7152, 0.0722) : float3(0.299, 0.587, 0.114);
    float luma = dot(k, rgb); // premultiplicada
    if (modes.z == 1)
    {
        float value = video_range ? (16.0 / 255.0) * alpha + luma * (219.0 / 255.0) : luma;
        return float4(value, 0.0, 0.0, alpha);
    }
    float cb = (rgb.b - luma) / (bt709 ? 1.8556 : 1.772);
    float cr = (rgb.r - luma) / (bt709 ? 1.5748 : 1.402);
    float scale = video_range ? 224.0 / 255.0 : 1.0;
    float center = video_range ? 128.0 / 255.0 : 0.5;
    return float4(center * alpha + cb * scale, center * alpha + cr * scale, 0.0, alpha);
}

float4 layer_fragment(VertexOut i) : SV_Target
{
    float opacity = decode.w;

    // Sombra: negro con la forma (o la silueta de la persona) desenfocada.
    if (fx.z == 1)
    {
        float a;
        if (fx.y == 1)
        {
            float2 delta = quad.z / max(quad.xy, float2(1.0, 1.0)) * (region.zw - region.xy);
            float sum = 0.0;
            [unroll] for (int iy = -1; iy <= 1; iy++)
            {
                [unroll] for (int ix = -1; ix <= 1; ix++)
                {
                    sum += matte(i.uv + float2(ix, iy) * delta);
                }
            }
            a = sum / 9.0;
        }
        else
        {
            float2 p = (i.local - 0.5) * quad.xy;
            float d = rounded_box(p, shape.xy * 0.5, shape.z);
            float blur = max(quad.z, 0.5);
            a = 1.0 - smoothstep(-blur, blur, d);
        }
        a *= quad.w * opacity;
        return to_target(float3(0.0, 0.0, 0.0), a);
    }

    // Color premultiplicado de la capa.
    float3 rgb;
    float alpha;
    if (modes.x == 0)
    {
        rgb = color.rgb * opacity;
        alpha = opacity;
    }
    else if (modes.x == 1)
    {
        float4 c = sample_bgra(tex0, i.uv); // ya premultiplicado
        if ((modes.y & 2) != 0 && c.a > 0.0001)
        {
            c.rgb = p3_to_srgb(c.rgb / c.a) * c.a;
        }
        rgb = c.rgb * opacity;
        alpha = c.a * opacity;
    }
    else
    {
        float y = (sample_luma(tex0, i.uv) - decode.x) * decode.y;
        float c_center = (decode.x > 0.0) ? (128.0 / 255.0) : 0.5;
        // El croma (a media resolución) con el mismo filtro: con su propio
        // tamaño, su reducción es la mitad que la de la luma.
        float2 c = (saturate(sample_filtered(tex1, i.uv).rg) - c_center) * decode.z;
        float3 v;
        if ((modes.y & 1) != 0)
        {
            v = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
        }
        else
        {
            v = float3(y + 1.402 * c.y, y - 0.3441 * c.x - 0.7141 * c.y, y + 1.772 * c.x);
        }
        if ((modes.y & 2) != 0)
        {
            v = p3_to_srgb(v);
        }
        rgb = saturate(v) * opacity;
        alpha = opacity;
    }

    // Quitar el fondo: la máscara de Vision deja sólo a la persona.
    if (fx.y == 1)
    {
        float m = matte(i.uv);
        rgb *= m;
        alpha *= m;
    }

    // Máscara redondeada o circular y borde (antialias de 1 px).
    if (fx.x == 1)
    {
        float2 p = (i.local - 0.5) * quad.xy;
        float d = rounded_box(p, shape.xy * 0.5, shape.z);
        float outer = saturate(0.5 - d);
        float bw = shape.w;
        if (bw > 0.0)
        {
            float inner = saturate(0.5 - (d + bw));
            float ring = outer - inner;
            rgb = rgb * inner + border.rgb * ring * opacity;
            alpha = alpha * inner + ring * opacity;
        }
        else
        {
            rgb *= outer;
            alpha *= outer;
        }
    }
    return to_target(rgb, alpha);
}
"#;

/// Reducción previa por bloques, como el `box_fragment` de macOS.
const BOX_HLSL: &str = r#"
cbuffer BoxParams : register(b0)
{
    float4 params; // n, ancho y alto de salida
};

Texture2D<float4> src : register(t0);
SamplerState smp : register(s0);

struct BoxOut
{
    float4 position : SV_Position;
};

BoxOut box_vertex(uint vid : SV_VertexID)
{
    float2 p = float2((vid << 1) & 2, vid & 2);
    BoxOut o;
    o.position = float4(p * 2.0 - 1.0, 0.0, 1.0);
    return o;
}

// Cada texel de salida es la media de un bloque de n×n texels de origen
// (n potencia de 2), con muestras bilineales en la esquina de cada 2×2.
float4 box_fragment(BoxOut i) : SV_Target
{
    float2 out_size = params.yz;
    float2 block = 1.0 / out_size;
    float2 origin = floor(i.position.xy) * block;
    int m = max(int(params.x) / 2, 1);
    float4 sum = float4(0.0, 0.0, 0.0, 0.0);
    for (int j = 0; j < m; j++)
    {
        for (int k = 0; k < m; k++)
        {
            sum += src.Sample(smp, origin + (float2(k, j) + 0.5) / float(m) * block);
        }
    }
    return sum / float(m * m);
}
"#;

/// Dispositivo, contexto, pipelines y sampler de la composición. Se comparte
/// entre los lienzos: `clone` sólo retiene los mismos objetos de Direct3D.
#[derive(Clone)]
pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    layer_vs: ID3D11VertexShader,
    layer_ps: ID3D11PixelShader,
    box_vs: ID3D11VertexShader,
    box_ps: ID3D11PixelShader,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    name: String,
    registry_id: u64,
}

impl Gpu {
    /// Crea el dispositivo (hardware y, si falla, WARP) y compila los shaders.
    /// `None` si no hay Direct3D 11 o el compilador de shaders.
    pub fn prepare() -> Option<Self> {
        let (device, context) = create_device()?;
        let layer_vs_blob = compile(LAYER_HLSL, "layer_vertex", "vs_5_0")?;
        let layer_ps_blob = compile(LAYER_HLSL, "layer_fragment", "ps_5_0")?;
        let box_vs_blob = compile(BOX_HLSL, "box_vertex", "vs_5_0")?;
        let box_ps_blob = compile(BOX_HLSL, "box_fragment", "ps_5_0")?;
        let layer_vs = create_vertex_shader(&device, &layer_vs_blob)?;
        let layer_ps = create_pixel_shader(&device, &layer_ps_blob)?;
        let box_vs = create_vertex_shader(&device, &box_vs_blob)?;
        let box_ps = create_pixel_shader(&device, &box_ps_blob)?;
        let sampler = create_sampler(&device)?;
        let blend = create_blend(&device)?;
        let raster = create_rasterizer(&device)?;
        let (name, registry_id) = adapter_info(&device);
        log::info!("Direct3D 11: {name}");
        Some(Self {
            device,
            context,
            layer_vs,
            layer_ps,
            box_vs,
            box_ps,
            blend,
            raster,
            sampler,
            name,
            registry_id,
        })
    }

    /// Nombre del dispositivo (p. ej. «NVIDIA GeForce RTX 4070»).
    pub fn name(&self) -> String {
        self.name.clone()
    }

    /// Identificador estable del adaptador (LUID) para diagnósticos.
    pub fn registry_id(&self) -> u64 {
        self.registry_id
    }
}

/// Imagen estática (archivo, texto, tarjeta) en un buffer BGRA premultiplicado.
/// Su textura se crea al dibujarla por primera vez y vive exactamente lo que la
/// imagen: se comparte entre los dos lienzos y nunca retiene una captura.
pub struct GpuImage {
    buffer: PixelBuffer,
    texture: OnceCell<TextureRef>,
    _not_send: PhantomData<*const ()>,
}

impl GpuImage {
    pub fn new(buffer: PixelBuffer) -> Self {
        Self {
            buffer,
            texture: OnceCell::new(),
            _not_send: PhantomData,
        }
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

/// Textura y vista de recurso ya listas para muestrear.
#[derive(Clone)]
struct TextureRef {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
}

/// Planos Y y CbCr de un destino ya dibujado en el mismo envío: otra pasada los
/// lee (transiciones, preview escalado) y el orden de comandos garantiza la
/// dependencia.
#[derive(Clone)]
pub struct TargetPlanes {
    y: ID3D11Texture2D,
    c: ID3D11Texture2D,
}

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

/// Envío a la GPU en preparación. Con el contexto inmediato los comandos ya se
/// encolan al dibujar; el tipo sólo distingue el lote.
pub struct Batch;

/// Envío ya encolado, pendiente de leer los planos de la CPU.
/// Como en macOS, no es `Send` ni `Sync`.
pub struct PendingRender {
    output: PixelBuffer,
    preview: Option<PixelBuffer>,
    output_planes: Option<TargetPlanes>,
    preview_planes: Option<TargetPlanes>,
    sources: Vec<ID3D11Texture2D>,
    _not_send: PhantomData<*const ()>,
}

/// Texturas de un destino, reutilizadas entre frames del mismo buffer del pool.
struct TargetEntry {
    id: usize,
    width: u32,
    height: u32,
    planes: TargetPlanes,
}

/// Copias reducidas que se conservan para los frames siguientes.
struct Reduced {
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    texture: ID3D11Texture2D,
}

/// Staging de lectura para devolver un frame a la CPU.
struct Readback {
    width: u32,
    height: u32,
    y: ID3D11Texture2D,
    c: ID3D11Texture2D,
}

/// Una capa preparada: sus uniformes y sus texturas (plano principal, croma y
/// máscara de la persona).
struct Prepared {
    uniforms: QuadUniforms,
    tex0: Option<TextureRef>,
    tex1: Option<TextureRef>,
    person: Option<TextureRef>,
}

/// Texturas de destino que se conservan (los pools no tienen más de 8 buffers).
const MAX_TARGETS: usize = 8;
/// Texturas reducidas que se conservan para los frames siguientes.
const REDUCED_POOL_MAX: usize = 6;

/// Estado de render de un lienzo: texturas de los buffers, reducciones y
/// staging de lectura que se reutilizan entre frames.
pub struct Renderer {
    gpu: Gpu,
    layer_cb: Option<ID3D11Buffer>,
    box_cb: Option<ID3D11Buffer>,
    targets: Vec<TargetEntry>,
    batch_targets: Vec<(usize, TargetPlanes)>,
    batch_sources: Vec<ID3D11Texture2D>,
    reduced_pool: Vec<Reduced>,
    /// Uno o dos (salida y preview) de cada tamaño usado en este lienzo.
    readback: Vec<Readback>,
}

impl Renderer {
    pub fn new(gpu: &Gpu) -> Self {
        Self {
            gpu: gpu.clone(),
            layer_cb: create_constant_buffer(&gpu.device, size_of::<QuadUniforms>() as u32),
            box_cb: create_constant_buffer(&gpu.device, 16),
            targets: Vec::new(),
            batch_targets: Vec::new(),
            batch_sources: Vec::new(),
            reduced_pool: Vec::new(),
            readback: Vec::new(),
        }
    }

    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Empieza un envío. El contexto inmediato no necesita preparar nada.
    pub fn begin(&self) -> Option<Batch> {
        Some(Batch)
    }

    /// Encola el dibujo de `quads` en los planos de `target` (NV12), borrados
    /// antes al color `clear` (Y, Cb, Cr). Con `sampled`, otra pasada del mismo
    /// envío puede leer los planos devueltos.
    pub fn draw(
        &mut self,
        _batch: &Batch,
        quads: &[DrawQuad],
        target: &PixelBuffer,
        format: TargetFormat,
        clear: [f64; 3],
        _sampled: bool,
    ) -> Option<TargetPlanes> {
        if !target.is_planar() {
            return None;
        }
        let planes = self.target_planes(target)?;
        let (width, height) = (target.width() as u32, target.height() as u32);
        let mut prepared: Vec<Prepared> = Vec::with_capacity(quads.len());
        for quad in quads {
            let mut uniforms = quad.uniforms;
            let person = match quad.mask {
                Some(mask) => match upload_plane(&self.gpu.device, mask, 0, DXGI_FORMAT_R8_UNORM) {
                    Some(texture) => {
                        uniforms.fx[1] = 1;
                        self.batch_sources.push(texture.texture.clone());
                        Some(texture)
                    }
                    None => None,
                },
                None => None,
            };
            match quad.source {
                QuadSource::None => prepared.push(Prepared {
                    uniforms,
                    tex0: None,
                    tex1: None,
                    person,
                }),
                QuadSource::Rendered(planes) => {
                    let Some(y) = texture_ref(&self.gpu.device, &planes.y) else {
                        continue;
                    };
                    let Some(c) = texture_ref(&self.gpu.device, &planes.c) else {
                        continue;
                    };
                    prepared.push(Prepared {
                        uniforms,
                        tex0: Some(y),
                        tex1: Some(c),
                        person: None,
                    });
                }
                QuadSource::Image(image) => {
                    let texture = match image.texture.get() {
                        Some(texture) => texture.clone(),
                        None => {
                            let Some(texture) = upload_bgra(&self.gpu.device, image.buffer())
                            else {
                                continue;
                            };
                            let _ = image.texture.set(texture.clone());
                            texture
                        }
                    };
                    prepared.push(Prepared {
                        uniforms,
                        tex0: Some(texture),
                        tex1: None,
                        person,
                    });
                }
                QuadSource::Bgra(frame) => {
                    // Textura GPU compartida (WGC): usar directamente sin
                    // subir los píxeles de la CPU. Si no hay, subir como de
                    // costumbre.
                    let texture = if let Some(gpu) = frame.gpu_texture() {
                        texture_ref(&self.gpu.device, gpu)?
                    } else {
                        upload_bgra(&self.gpu.device, frame)?
                    };
                    self.batch_sources.push(texture.texture.clone());
                    prepared.push(Prepared {
                        uniforms,
                        tex0: Some(texture),
                        tex1: None,
                        person,
                    });
                }
                QuadSource::Nv12(frame) => {
                    let Some((y, c)) = upload_nv12(&self.gpu.device, frame) else {
                        continue;
                    };
                    self.batch_sources.push(y.texture.clone());
                    self.batch_sources.push(c.texture.clone());
                    prepared.push(Prepared {
                        uniforms,
                        tex0: Some(y),
                        tex1: Some(c),
                        person,
                    });
                }
            }
        }

        self.reduce_strong_downscales(&mut prepared)?;

        let TargetFormat::Nv12 { bt601, video_range } = format;
        let flags = i32::from(!bt601) | (i32::from(video_range) << 1);
        let [y, cb, cr] = clear;
        self.render_pass(
            &prepared,
            &planes.y,
            width,
            height,
            1,
            flags,
            [y as f32, 0.0, 0.0, 1.0],
        )?;
        self.render_pass(
            &prepared,
            &planes.c,
            width / 2,
            height / 2,
            2,
            flags,
            [cb as f32, cr as f32, 0.0, 1.0],
        )?;
        Some(planes)
    }

    /// Marca el envío como terminado. Con el contexto inmediato los comandos ya
    /// están encolados; la lectura de los planos ocurre en `complete`.
    pub fn commit(
        &mut self,
        _batch: Batch,
        output: PixelBuffer,
        preview: Option<PixelBuffer>,
    ) -> PendingRender {
        let output_planes = self.planes_for(&output);
        let preview_planes = preview.as_ref().and_then(|buffer| self.planes_for(buffer));
        self.batch_targets.clear();
        PendingRender {
            output,
            preview,
            output_planes,
            preview_planes,
            sources: std::mem::take(&mut self.batch_sources),
            _not_send: PhantomData,
        }
    }

    /// Descarta un envío que no se pudo preparar.
    pub fn cancel(&mut self, _batch: Batch) {
        self.batch_targets.clear();
        self.batch_sources.clear();
    }

    /// Espera a la GPU y devuelve los buffers del envío ya en memoria de CPU.
    pub fn complete(
        &mut self,
        pending: PendingRender,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let PendingRender {
            output,
            preview,
            output_planes,
            preview_planes,
            sources,
            ..
        } = pending;
        // `Map` ya sincroniza, pero `Flush` deja el trabajo en la GPU antes de
        // copiar y evita bloquear con comandos aún sin enviar.
        unsafe { self.gpu.context.Flush() };
        let output_planes = output_planes?;
        if !self.read_planes(&output_planes, &output) {
            return None;
        }
        if let (Some(planes), Some(buffer)) = (&preview_planes, &preview)
            && !self.read_planes(planes, buffer)
        {
            return None;
        }
        drop(sources);
        Some((output, preview))
    }

    /// El lienzo queda inactivo: suelta las texturas de los buffers.
    pub fn release_unused(&mut self) {
        self.targets.clear();
        self.batch_targets.clear();
        self.batch_sources.clear();
        self.reduced_pool.clear();
        self.readback.clear();
    }

    /// Texturas del destino, reutilizadas por identidad de buffer del pool.
    fn target_planes(&mut self, buffer: &PixelBuffer) -> Option<TargetPlanes> {
        let (width, height) = (buffer.width(), buffer.height());
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return None;
        }
        let id = buffer.id();
        let (width, height) = (width as u32, height as u32);
        if let Some(index) = self
            .targets
            .iter()
            .position(|entry| entry.id == id && entry.width == width && entry.height == height)
        {
            let entry = self.targets.remove(index);
            let planes = entry.planes.clone();
            self.targets.push(entry);
            self.remember_target(id, &planes);
            return Some(planes);
        }
        let y = create_render_texture(&self.gpu.device, width, height, DXGI_FORMAT_R8_UNORM)?;
        let c = create_render_texture(
            &self.gpu.device,
            width / 2,
            height / 2,
            DXGI_FORMAT_R8G8_UNORM,
        )?;
        let planes = TargetPlanes { y, c };
        if self.targets.len() >= MAX_TARGETS {
            self.targets.remove(0);
        }
        self.targets.push(TargetEntry {
            id,
            width,
            height,
            planes: planes.clone(),
        });
        self.remember_target(id, &planes);
        Some(planes)
    }

    fn remember_target(&mut self, id: usize, planes: &TargetPlanes) {
        if let Some(entry) = self.batch_targets.iter_mut().find(|(key, _)| *key == id) {
            entry.1 = planes.clone();
        } else {
            self.batch_targets.push((id, planes.clone()));
        }
    }

    fn planes_for(&self, buffer: &PixelBuffer) -> Option<TargetPlanes> {
        self.batch_targets
            .iter()
            .find(|(id, _)| *id == buffer.id())
            .map(|(_, planes)| planes.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pass(
        &self,
        prepared: &[Prepared],
        texture: &ID3D11Texture2D,
        width: u32,
        height: u32,
        plane_mode: i32,
        flags: i32,
        clear: [f32; 4],
    ) -> Option<()> {
        let rtv = create_render_target_view(&self.gpu.device, texture)?;
        let layer_cb = self.layer_cb.clone()?;
        let context = &self.gpu.context;
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let constant_buffer = [Some(layer_cb.clone())];
        let sampler = [Some(self.gpu.sampler.clone())];
        // SAFETY: los objetos viven en `self.gpu` o en el búfer de constantes
        // mientras dura la llamada; el contexto es el mismo que creó todo.
        unsafe {
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.gpu.layer_vs, None);
            context.PSSetShader(&self.gpu.layer_ps, None);
            context.VSSetConstantBuffers(0, Some(&constant_buffer));
            context.PSSetConstantBuffers(0, Some(&constant_buffer));
            context.PSSetSamplers(0, Some(&sampler));
            context.OMSetBlendState(&self.gpu.blend, None, u32::MAX);
            context.RSSetState(&self.gpu.raster);
            context.OMSetDepthStencilState(None, 0);
            context.RSSetViewports(Some(&[viewport]));
            context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            context.ClearRenderTargetView(&rtv, &clear);
        }
        for layer in prepared {
            let mut uniforms = layer.uniforms;
            uniforms.modes[2] = plane_mode;
            uniforms.modes[3] = flags;
            if !write_constants(&self.gpu.context, &layer_cb, &uniforms) {
                return None;
            }
            let resources = [
                layer.tex0.as_ref().map(|texture| texture.srv.clone()),
                layer.tex1.as_ref().map(|texture| texture.srv.clone()),
                layer.person.as_ref().map(|texture| texture.srv.clone()),
            ];
            // SAFETY: las vistas de recurso pertenecen a las texturas del lote,
            // que se conservan hasta `complete`; el draw usa el vertex shader
            // sin entrada (genera el quad desde `SV_VertexID`).
            unsafe {
                context.PSSetShaderResources(0, Some(&resources));
                context.Draw(6, 0);
            }
        }
        let empty = [None, None, None];
        // SAFETY: se desenlazan los recursos antes de que otra pasada los use.
        unsafe {
            context.PSSetShaderResources(0, Some(&empty));
            context.OMSetRenderTargets(None, None);
        }
        Some(())
    }

    /// Sustituye las texturas que se reducen más de 2,5× por una copia reducida
    /// por bloques hasta que queden 2× o menos, como en macOS.
    fn reduce_strong_downscales(&mut self, prepared: &mut [Prepared]) -> Option<()> {
        let mut used = vec![false; self.reduced_pool.len()];
        for layer in prepared.iter_mut() {
            for slot in [&mut layer.tex0, &mut layer.tex1] {
                let Some(current) = slot.as_ref() else {
                    continue;
                };
                let (width, height, format) = texture_size(&current.texture);
                let n = reduction_factor(downscale(&layer.uniforms, width, height));
                if n <= 1 {
                    continue;
                }
                let (reduced_w, reduced_h) = (width.div_ceil(n as u32), height.div_ceil(n as u32));
                let Some((_, texture)) =
                    self.reduced_texture(format, reduced_w, reduced_h, &mut used)
                else {
                    continue;
                };
                if self
                    .reduce_pass(&current.texture, &texture, n, reduced_w, reduced_h)
                    .is_none()
                {
                    continue;
                }
                let Some(srv) = create_shader_resource_view(&self.gpu.device, &texture) else {
                    continue;
                };
                *slot = Some(TextureRef { texture, srv });
            }
        }
        while self.reduced_pool.len() > REDUCED_POOL_MAX {
            let Some(index) = used.iter().position(|used| !used) else {
                break;
            };
            self.reduced_pool.remove(index);
            used.remove(index);
        }
        Some(())
    }

    fn reduced_texture(
        &mut self,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        used: &mut Vec<bool>,
    ) -> Option<(usize, ID3D11Texture2D)> {
        if let Some(index) = self
            .reduced_pool
            .iter()
            .enumerate()
            .position(|(index, entry)| {
                !used[index]
                    && entry.format == format
                    && entry.width == width
                    && entry.height == height
            })
        {
            used[index] = true;
            return Some((index, self.reduced_pool[index].texture.clone()));
        }
        let texture = create_render_texture(&self.gpu.device, width, height, format)?;
        self.reduced_pool.push(Reduced {
            format,
            width,
            height,
            texture: texture.clone(),
        });
        used.push(true);
        Some((self.reduced_pool.len() - 1, texture))
    }

    fn reduce_pass(
        &self,
        source: &ID3D11Texture2D,
        destination: &ID3D11Texture2D,
        factor: usize,
        width: u32,
        height: u32,
    ) -> Option<()> {
        let srv = create_shader_resource_view(&self.gpu.device, source)?;
        let rtv = create_render_target_view(&self.gpu.device, destination)?;
        let box_cb = self.box_cb.clone()?;
        let params = [factor as f32, width as f32, height as f32, 0.0];
        if !write_constants(&self.gpu.context, &box_cb, &params) {
            return None;
        }
        let constant_buffer = [Some(box_cb.clone())];
        let sampler = [Some(self.gpu.sampler.clone())];
        let resources = [Some(srv)];
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let context = &self.gpu.context;
        // SAFETY: los objetos viven en `self.gpu` o en los parámetros de la
        // función mientras dura el pase; el triángulo cubre todo el destino.
        unsafe {
            context.VSSetShader(&self.gpu.box_vs, None);
            context.PSSetShader(&self.gpu.box_ps, None);
            context.VSSetConstantBuffers(0, Some(&constant_buffer));
            context.PSSetConstantBuffers(0, Some(&constant_buffer));
            context.PSSetSamplers(0, Some(&sampler));
            context.OMSetBlendState(None, None, u32::MAX);
            context.RSSetState(&self.gpu.raster);
            context.RSSetViewports(Some(&[viewport]));
            context.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            context.PSSetShaderResources(0, Some(&resources));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
        }
        Some(())
    }

    fn read_planes(&mut self, planes: &TargetPlanes, buffer: &PixelBuffer) -> bool {
        let (width, height) = (buffer.width(), buffer.height());
        let Some((y, c)) = self.ensure_readback(width, height) else {
            return false;
        };
        if !read_plane(&self.gpu.context, &y, &planes.y, buffer, 0, width, height) {
            return false;
        }
        read_plane(
            &self.gpu.context,
            &c,
            &planes.c,
            buffer,
            1,
            width / 2,
            height / 2,
        )
    }

    fn ensure_readback(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<(ID3D11Texture2D, ID3D11Texture2D)> {
        let (width, height) = (width as u32, height as u32);
        if let Some(readback) = self
            .readback
            .iter()
            .find(|readback| (readback.width, readback.height) == (width, height))
        {
            return Some((readback.y.clone(), readback.c.clone()));
        }
        let y = create_staging_texture(&self.gpu.device, width, height, DXGI_FORMAT_R8_UNORM)?;
        let c = create_staging_texture(
            &self.gpu.device,
            width / 2,
            height / 2,
            DXGI_FORMAT_R8G8_UNORM,
        )?;
        // Salida y preview suelen tener tamaños distintos: dos entradas bastan.
        if self.readback.len() >= 2 {
            self.readback.remove(0);
        }
        self.readback.push(Readback {
            width,
            height,
            y: y.clone(),
            c: c.clone(),
        });
        Some((y, c))
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // El contexto es compartido: al soltar el último lienzo no debe quedar
        // nada enlazado a texturas suyas.
        // SAFETY: sólo desenlaza estados del contexto inmediato.
        unsafe {
            self.gpu.context.OMSetRenderTargets(None, None);
            self.gpu
                .context
                .PSSetShaderResources(0, Some(&[None, None, None]));
        }
    }
}

// ---------- Creación de objetos ----------

/// Dispositivo Direct3D 11 (hardware y, si falla, WARP) con soporte BGRA.
///
/// Lo comparten el compositor y la captura WGC: ambos necesitan un
/// dispositivo con `D3D11_CREATE_DEVICE_BGRA_SUPPORT` para convertir sus
/// superficies en texturas.
pub(crate) fn create_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: los punteros de salida apuntan a locales válidos y el SDK es
        // el de la cabecera con la que se generaron los enlaces.
        let result = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device as *mut _),
                None,
                Some(&mut context as *mut _),
            )
        };
        match result {
            Ok(()) => {
                if let (Some(device), Some(context)) = (device, context) {
                    return Some((device, context));
                }
            }
            Err(error) => log::warn!("Direct3D 11: no se pudo crear el dispositivo: {error}"),
        }
    }
    None
}

/// Compila un shader y devuelve el código objeto.
fn compile(source: &str, entry: &str, target: &str) -> Option<ID3DBlob> {
    let entry = match entry {
        "layer_vertex" => s!("layer_vertex"),
        "layer_fragment" => s!("layer_fragment"),
        "box_vertex" => s!("box_vertex"),
        "box_fragment" => s!("box_fragment"),
        _ => return None,
    };
    let target = match target {
        "vs_5_0" => s!("vs_5_0"),
        "ps_5_0" => s!("ps_5_0"),
        _ => return None,
    };
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: el fuente y los nombres viven durante la llamada; el compilador
    // escribe en los `ID3DBlob` de salida.
    let result = unsafe {
        D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            s!("midulive.hlsl"),
            None,
            None::<&ID3DInclude>,
            entry,
            target,
            D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors as *mut _),
        )
    };
    if let Err(error) = result {
        if let Some(blob) = &errors {
            log::warn!(
                "Direct3D 11: error compilando el shader: {}",
                blob_text(blob)
            );
        }
        log::warn!("Direct3D 11: no se pudo compilar el shader: {error}");
        return None;
    }
    code
}

fn blob_text(blob: &ID3DBlob) -> String {
    // SAFETY: el blob es válido y su tamaño lo informa la propia interfaz.
    unsafe {
        let pointer = blob.GetBufferPointer() as *const u8;
        let len = blob.GetBufferSize();
        String::from_utf8_lossy(std::slice::from_raw_parts(pointer, len)).into_owned()
    }
}

fn create_vertex_shader(device: &ID3D11Device, blob: &ID3DBlob) -> Option<ID3D11VertexShader> {
    let mut shader = None;
    // SAFETY: el blob contiene bytecode válido hasta que termine la llamada.
    unsafe {
        device
            .CreateVertexShader(
                shader_bytes(blob),
                None::<&ID3D11ClassLinkage>,
                Some(&mut shader as *mut _),
            )
            .ok()?;
    }
    shader
}

fn create_pixel_shader(device: &ID3D11Device, blob: &ID3DBlob) -> Option<ID3D11PixelShader> {
    let mut shader = None;
    // SAFETY: el blob contiene bytecode válido hasta que termine la llamada.
    unsafe {
        device
            .CreatePixelShader(
                shader_bytes(blob),
                None::<&ID3D11ClassLinkage>,
                Some(&mut shader as *mut _),
            )
            .ok()?;
    }
    shader
}

fn shader_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: el blob es válido mientras viva la referencia.
    unsafe {
        let pointer = blob.GetBufferPointer() as *const u8;
        std::slice::from_raw_parts(pointer, blob.GetBufferSize())
    }
}

fn create_sampler(device: &ID3D11Device) -> Option<ID3D11SamplerState> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut sampler = None;
    // SAFETY: el descriptor es válido y la salida apunta a un local.
    unsafe {
        device
            .CreateSamplerState(&desc, Some(&mut sampler as *mut _))
            .ok()?
    };
    sampler
}

fn create_blend(device: &ID3D11Device) -> Option<ID3D11BlendState> {
    let target = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: BOOL(1),
        SrcBlend: D3D11_BLEND_ONE,
        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let desc = D3D11_BLEND_DESC {
        RenderTarget: [target; 8],
        ..Default::default()
    };
    let mut blend = None;
    // SAFETY: el descriptor es válido y la salida apunta a un local.
    unsafe {
        device
            .CreateBlendState(&desc, Some(&mut blend as *mut _))
            .ok()?
    };
    blend
}

fn create_rasterizer(device: &ID3D11Device) -> Option<ID3D11RasterizerState> {
    let desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        FrontCounterClockwise: BOOL(0),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: BOOL(1),
        ScissorEnable: BOOL(0),
        MultisampleEnable: BOOL(0),
        AntialiasedLineEnable: BOOL(0),
    };
    let mut raster = None;
    // SAFETY: el descriptor es válido y la salida apunta a un local.
    unsafe {
        device
            .CreateRasterizerState(&desc, Some(&mut raster as *mut _))
            .ok()?
    };
    raster
}

fn create_constant_buffer(device: &ID3D11Device, size: u32) -> Option<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buffer = None;
    // SAFETY: el descriptor es válido y la salida apunta a un local.
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut buffer as *mut _))
            .ok()?
    };
    buffer
}

fn texture_description(
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn create_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
    data: Option<(&[u8], u32)>,
) -> Option<ID3D11Texture2D> {
    let desc = texture_description(width, height, format, usage, bind, cpu);
    let mut texture = None;
    // SAFETY: `data` apunta al plano de la CPU y CreateTexture2D copia los
    // bytes antes de volver; la salida apunta a un local.
    unsafe {
        let initial = data.map(|(bytes, pitch)| D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr() as *const c_void,
            SysMemPitch: pitch,
            SysMemSlicePitch: 0,
        });
        device
            .CreateTexture2D(
                &desc,
                initial.as_ref().map(|value| value as *const _),
                Some(&mut texture as *mut _),
            )
            .ok()?;
    }
    texture
}

fn create_render_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Option<ID3D11Texture2D> {
    create_texture(
        device,
        width,
        height,
        format,
        D3D11_USAGE_DEFAULT,
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        0,
        None,
    )
}

/// Textura de lectura (STAGING) para devolver a la CPU lo que hay en la GPU.
pub(crate) fn create_staging_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Option<ID3D11Texture2D> {
    create_texture(
        device,
        width,
        height,
        format,
        D3D11_USAGE_STAGING,
        0,
        D3D11_CPU_ACCESS_READ.0 as u32,
        None,
    )
}

fn create_shader_resource_view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
) -> Option<ID3D11ShaderResourceView> {
    let mut view = None;
    // SAFETY: la textura está creada con SHADER_RESOURCE y la salida apunta a
    // un local; el descriptor por defecto usa el formato completo.
    unsafe {
        device
            .CreateShaderResourceView(texture, None, Some(&mut view as *mut _))
            .ok()?
    };
    view
}

fn create_render_target_view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
) -> Option<ID3D11RenderTargetView> {
    let mut view = None;
    // SAFETY: la textura está creada con RENDER_TARGET y la salida apunta a un
    // local; el descriptor por defecto usa el formato completo.
    unsafe {
        device
            .CreateRenderTargetView(texture, None, Some(&mut view as *mut _))
            .ok()?
    };
    view
}

fn texture_ref(device: &ID3D11Device, texture: &ID3D11Texture2D) -> Option<TextureRef> {
    Some(TextureRef {
        texture: texture.clone(),
        srv: create_shader_resource_view(device, texture)?,
    })
}

// ---------- Subida de frames ----------

fn upload_bgra(device: &ID3D11Device, buffer: &PixelBuffer) -> Option<TextureRef> {
    let lock = buffer.lock_read()?;
    let plane = lock.plane(0)?;
    let texture = create_texture(
        device,
        plane.width as u32,
        plane.height as u32,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_USAGE_DEFAULT,
        D3D11_BIND_SHADER_RESOURCE.0 as u32,
        0,
        Some((plane.data, plane.stride as u32)),
    )?;
    texture_ref(device, &texture)
}

fn upload_nv12(device: &ID3D11Device, buffer: &PixelBuffer) -> Option<(TextureRef, TextureRef)> {
    if !buffer.is_planar() {
        return None;
    }
    let y = upload_plane(device, buffer, 0, DXGI_FORMAT_R8_UNORM)?;
    let c = upload_plane(device, buffer, 1, DXGI_FORMAT_R8G8_UNORM)?;
    Some((y, c))
}

fn upload_plane(
    device: &ID3D11Device,
    buffer: &PixelBuffer,
    plane_index: usize,
    format: DXGI_FORMAT,
) -> Option<TextureRef> {
    let lock = buffer.lock_read()?;
    let plane = lock.plane(plane_index)?;
    // El plano CbCr tiene dos componentes intercaladas: ancho a la mitad.
    let width = match format {
        DXGI_FORMAT_R8G8_UNORM => plane.width / 2,
        _ => plane.width,
    };
    if width == 0 || (format == DXGI_FORMAT_R8G8_UNORM && !plane.width.is_multiple_of(2)) {
        return None;
    }
    let texture = create_texture(
        device,
        width as u32,
        plane.height as u32,
        format,
        D3D11_USAGE_DEFAULT,
        D3D11_BIND_SHADER_RESOURCE.0 as u32,
        0,
        Some((plane.data, plane.stride as u32)),
    )?;
    texture_ref(device, &texture)
}

// ---------- Uniformes y reducción ----------

fn write_constants<T>(context: &ID3D11DeviceContext, buffer: &ID3D11Buffer, value: &T) -> bool {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: el búfer es dinámico y del tamaño de `T`; `Map` devuelve un
    // puntero válido hasta `Unmap`, donde se copian exactamente esos bytes.
    unsafe {
        if context
            .Map(
                buffer,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped as *mut _),
            )
            .is_err()
        {
            return false;
        }
        std::ptr::copy_nonoverlapping(
            value as *const T as *const u8,
            mapped.pData as *mut u8,
            size_of::<T>(),
        );
        context.Unmap(buffer, 0);
    }
    true
}

fn texture_size(texture: &ID3D11Texture2D) -> (u32, u32, DXGI_FORMAT) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `GetDesc` sólo escribe en el local.
    unsafe { texture.GetDesc(&mut desc) };
    (desc.Width, desc.Height, desc.Format)
}

/// Reducción (texels de origen por píxel de destino, en el eje mayor) con la
/// que se dibujará `texture` en la capa.
fn downscale(uniforms: &QuadUniforms, width: u32, height: u32) -> f32 {
    let [u0, v0, u1, v1] = uniforms.region;
    let sx = (u1 - u0).abs() * width as f32 / uniforms.quad[0].max(1.0);
    let sy = (v1 - v0).abs() * height as f32 / uniforms.quad[1].max(1.0);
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

// ---------- Lectura de planos ----------

fn read_plane(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    texture: &ID3D11Texture2D,
    buffer: &PixelBuffer,
    plane: usize,
    width: usize,
    height: usize,
) -> bool {
    let row_bytes = if plane == 0 { width } else { width * 2 };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: `staging` es una textura STAGING del mismo tamaño y formato que
    // `texture`; `Map` la expone para lectura hasta `Unmap`, y ahí se copia a
    // los planos de la CPU con sus propias filas.
    unsafe {
        context.CopyResource(staging, texture);
        if context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped as *mut _))
            .is_err()
        {
            return false;
        }
        let source = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        let copied = buffer.write_plane(plane, |destination, stride| {
            for row in 0..height {
                let from = std::slice::from_raw_parts(source.add(row * pitch), row_bytes);
                destination[row * stride..row * stride + row_bytes].copy_from_slice(from);
            }
        });
        context.Unmap(staging, 0);
        copied.is_some()
    }
}

fn adapter_info(device: &ID3D11Device) -> (String, u64) {
    // SAFETY: el dispositivo es válido; las interfaces se consultan a través
    // de su jerarquía COM y los descriptores son locales.
    unsafe {
        let Ok(dxgi) = device.cast::<IDXGIDevice>() else {
            return ("Direct3D 11".into(), 0);
        };
        let Ok(adapter) = dxgi.GetAdapter() else {
            return ("Direct3D 11".into(), 0);
        };
        let Ok(desc) = adapter.GetDesc() else {
            return ("Direct3D 11".into(), 0);
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let luid = (u64::from(desc.AdapterLuid.HighPart as u32) << 32)
            | u64::from(desc.AdapterLuid.LowPart);
        (
            if name.is_empty() {
                "Direct3D 11".into()
            } else {
                name
            },
            luid,
        )
    }
}

/// Imagen de un archivo (PNG, JPEG, GIF, BMP, TIFF y los códecs instalados,
/// p. ej. WebP) en un buffer BGRA premultiplicado, para `GpuImage::new`.
/// Tarda decenas de ms: no es para el hilo de composición.
pub fn load_image(path: &str) -> Option<PixelBuffer> {
    let decoded = super::imaging::decode_file(path)?;
    PixelBuffer::from_bgra(decoded.width, decoded.height, decoded.pixels, ColorMatrix::Bt709)
}

/// Tamaño en píxeles de una imagen en disco.
pub fn image_size(path: &str) -> Option<(f32, f32)> {
    let (width, height) = super::imaging::size_file(path)?;
    Some((width as f32, height as f32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::frame::{BufferPool, ColorMatrix, PixelFormat};

    /// Medido antes de mover `Uniforms` fuera del compositor: 144 bytes con
    /// alineación 4 (todos los campos son de 4 bytes).
    const EXPECTED_SIZE: usize = 144;

    #[test]
    fn uniforms_layout_is_stable() {
        assert_eq!(std::mem::size_of::<QuadUniforms>(), EXPECTED_SIZE);
        assert_eq!(std::mem::align_of::<QuadUniforms>(), 4);
    }

    #[test]
    fn compositor_is_available() {
        let gpu = Gpu::prepare().expect("Direct3D 11");
        assert!(!gpu.name().is_empty());
    }

    fn solid_quad(width: u32, height: u32, color: [f32; 4]) -> DrawQuad<'static> {
        DrawQuad {
            uniforms: QuadUniforms {
                rect: [-1.0, 1.0, 1.0, -1.0],
                color,
                decode: [0.0, 1.0, 1.0, 1.0],
                region: [0.0, 0.0, 1.0, 1.0],
                modes: [0, 1, 0, 0],
                shape: [0.0; 4],
                quad: [width as f32, height as f32, 0.0, 0.0],
                border: [0.0; 4],
                fx: [0; 4],
            },
            source: QuadSource::None,
            mask: None,
        }
    }

    fn nv12(width: u32, height: u32) -> (BufferPool, PixelBuffer) {
        let pool =
            BufferPool::new(width, height, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let buffer = pool.next().unwrap();
        (pool, buffer)
    }

    fn planes(buffer: &PixelBuffer) -> (Vec<u8>, Vec<u8>) {
        let lock = buffer.lock_read().unwrap();
        (
            lock.plane(0).unwrap().data.to_vec(),
            lock.plane(1).unwrap().data.to_vec(),
        )
    }

    #[test]
    fn clears_nv12_with_the_background() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let (_pool, buffer) = nv12(64, 36);
        let batch = renderer.begin().unwrap();
        renderer
            .draw(
                &batch,
                &[],
                &buffer,
                TargetFormat::Nv12 {
                    bt601: true,
                    video_range: false,
                },
                [0.5, 0.25, 0.75],
                false,
            )
            .unwrap();
        let pending = renderer.commit(batch, buffer, None);
        let (frame, preview) = renderer.complete(pending).unwrap();
        assert!(preview.is_none());
        let (y, c) = planes(&frame);
        assert!((i32::from(y[0]) - 128).abs() <= 1, "Y={}", y[0]);
        assert!((i32::from(c[0]) - 64).abs() <= 1, "Cb={}", c[0]);
        assert!((i32::from(c[1]) - 191).abs() <= 1, "Cr={}", c[1]);
    }

    #[test]
    fn composes_solid_color_in_bt709_video_range() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let (_pool, buffer) = nv12(64, 36);
        let quad = solid_quad(64, 36, [1.0, 0.0, 0.0, 1.0]);
        let batch = renderer.begin().unwrap();
        renderer
            .draw(
                &batch,
                &[quad],
                &buffer,
                TargetFormat::Nv12 {
                    bt601: false,
                    video_range: true,
                },
                [0.0, 0.0, 0.0],
                false,
            )
            .unwrap();
        let pending = renderer.commit(batch, buffer, None);
        let (frame, _) = renderer.complete(pending).unwrap();
        let (y, c) = planes(&frame);
        let center = (36 / 2) * 64 + 32;
        let chroma = (36 / 4) * 64 + 32;
        assert!((i32::from(y[center]) - 63).abs() <= 2, "Y={}", y[center]);
        assert!((i32::from(c[chroma]) - 102).abs() <= 3, "Cb={}", c[chroma]);
        assert!(
            (i32::from(c[chroma + 1]) - 240).abs() <= 3,
            "Cr={}",
            c[chroma + 1]
        );
    }

    #[test]
    fn samples_a_bgra_frame() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let pool = BufferPool::new(64, 36, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut source = pool.next_mut().unwrap();
        {
            let mut lock = source.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            for pixel in plane.data.chunks_mut(4) {
                pixel.copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let source = source.into_shared();
        let (_pool, buffer) = nv12(64, 36);
        let mut quad = solid_quad(64, 36, [1.0, 0.0, 0.0, 1.0]);
        quad.uniforms.modes[0] = 1;
        quad.source = QuadSource::Bgra(&source);
        let batch = renderer.begin().unwrap();
        renderer
            .draw(
                &batch,
                &[quad],
                &buffer,
                TargetFormat::Nv12 {
                    bt601: false,
                    video_range: true,
                },
                [0.0, 0.0, 0.0],
                false,
            )
            .unwrap();
        let pending = renderer.commit(batch, buffer, None);
        let (frame, _) = renderer.complete(pending).unwrap();
        let (y, c) = planes(&frame);
        let center = (36 / 2) * 64 + 32;
        let chroma = (36 / 4) * 64 + 32;
        assert!((i32::from(y[center]) - 63).abs() <= 2, "Y={}", y[center]);
        assert!(
            (i32::from(c[chroma + 1]) - 240).abs() <= 3,
            "Cr={}",
            c[chroma + 1]
        );
    }

    #[test]
    fn samples_planes_rendered_in_the_same_batch() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let (_first_pool, first) = nv12(64, 36);
        let (_second_pool, second) = nv12(64, 36);
        let batch = renderer.begin().unwrap();
        let source = renderer
            .draw(
                &batch,
                &[solid_quad(64, 36, [1.0, 0.0, 0.0, 1.0])],
                &first,
                TargetFormat::Nv12 {
                    bt601: false,
                    video_range: true,
                },
                [0.0, 0.0, 0.0],
                true,
            )
            .unwrap();
        let mut quad = solid_quad(64, 36, [0.0; 4]);
        quad.uniforms.set_nv12(false, true, false);
        quad.source = QuadSource::Rendered(&source);
        renderer
            .draw(
                &batch,
                &[quad],
                &second,
                TargetFormat::Nv12 {
                    bt601: false,
                    video_range: true,
                },
                [0.0, 0.0, 0.0],
                false,
            )
            .unwrap();
        let pending = renderer.commit(batch, second, None);
        let (frame, _) = renderer.complete(pending).unwrap();
        let (y, c) = planes(&frame);
        let center = (36 / 2) * 64 + 32;
        let chroma = (36 / 4) * 64 + 32;
        assert!((i32::from(y[center]) - 63).abs() <= 2, "Y={}", y[center]);
        assert!(
            (i32::from(c[chroma + 1]) - 240).abs() <= 3,
            "Cr={}",
            c[chroma + 1]
        );
    }

    #[test]
    fn reduces_strong_downscales_before_drawing() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let pool = BufferPool::new(256, 144, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut source = pool.next_mut().unwrap();
        {
            let mut lock = source.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            for pixel in plane.data.chunks_mut(4) {
                pixel.copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let source = source.into_shared();
        let (_pool, buffer) = nv12(32, 18);
        // Dos envíos: el segundo reutiliza la copia reducida del primero.
        for _ in 0..2 {
            let mut quad = solid_quad(32, 18, [1.0, 0.0, 0.0, 1.0]);
            quad.uniforms.modes[0] = 1;
            quad.source = QuadSource::Bgra(&source);
            let batch = renderer.begin().unwrap();
            renderer
                .draw(
                    &batch,
                    &[quad],
                    &buffer,
                    TargetFormat::Nv12 {
                        bt601: false,
                        video_range: true,
                    },
                    [0.0, 0.0, 0.0],
                    false,
                )
                .unwrap();
            let pending = renderer.commit(batch, buffer.clone(), None);
            let (frame, _) = renderer.complete(pending).unwrap();
            let (y, c) = planes(&frame);
            let center = (18 / 2) * 32 + 16;
            let chroma = (18 / 4) * 32 + 16;
            assert!((i32::from(y[center]) - 63).abs() <= 3, "Y={}", y[center]);
            assert!(
                (i32::from(c[chroma + 1]) - 240).abs() <= 4,
                "Cr={}",
                c[chroma + 1]
            );
        }
    }

    #[test]
    fn samples_an_nv12_frame() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let pool = BufferPool::new(64, 36, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let mut source = pool.next_mut().unwrap();
        {
            let mut lock = source.lock().unwrap();
            {
                let y = lock.plane_mut(0).unwrap();
                for row in 0..y.height {
                    y.data[row * y.stride..row * y.stride + y.width].fill(63);
                }
            }
            let c = lock.plane_mut(1).unwrap();
            for row in 0..c.height {
                for x in 0..c.width / 2 {
                    let at = row * c.stride + x * 2;
                    c.data[at] = 102;
                    c.data[at + 1] = 240;
                }
            }
        }
        let source = source.into_shared();
        let (_pool, buffer) = nv12(64, 36);
        let mut quad = solid_quad(64, 36, [0.0; 4]);
        quad.uniforms.set_nv12(false, true, false);
        quad.source = QuadSource::Nv12(&source);
        let batch = renderer.begin().unwrap();
        renderer
            .draw(
                &batch,
                &[quad],
                &buffer,
                TargetFormat::Nv12 {
                    bt601: false,
                    video_range: true,
                },
                [0.0, 0.0, 0.0],
                false,
            )
            .unwrap();
        let pending = renderer.commit(batch, buffer, None);
        let (frame, _) = renderer.complete(pending).unwrap();
        let (y, c) = planes(&frame);
        let center = (36 / 2) * 64 + 32;
        let chroma = (36 / 4) * 64 + 32;
        assert!((i32::from(y[center]) - 63).abs() <= 2, "Y={}", y[center]);
        assert!(
            (i32::from(c[chroma + 1]) - 240).abs() <= 3,
            "Cr={}",
            c[chroma + 1]
        );
    }

    #[test]
    fn reads_the_preview_too() {
        let Some(gpu) = Gpu::prepare() else { return };
        let mut renderer = Renderer::new(&gpu);
        let (_output_pool, output) = nv12(64, 36);
        let (_preview_pool, preview) = nv12(32, 18);
        let batch = renderer.begin().unwrap();
        renderer
            .draw(
                &batch,
                &[],
                &output,
                TargetFormat::Nv12 {
                    bt601: false,
                    video_range: true,
                },
                [0.0, 0.0, 0.0],
                false,
            )
            .unwrap();
        renderer
            .draw(
                &batch,
                &[],
                &preview,
                TargetFormat::Nv12 {
                    bt601: true,
                    video_range: false,
                },
                [0.5, 0.25, 0.75],
                false,
            )
            .unwrap();
        let pending = renderer.commit(batch, output, Some(preview));
        let (frame, preview) = renderer.complete(pending).unwrap();
        let preview = preview.expect("preview");
        let (y, _) = planes(&frame);
        assert!(y[0] <= 1, "Y={}", y[0]);
        let (y, c) = planes(&preview);
        assert!((i32::from(y[0]) - 128).abs() <= 1, "Y={}", y[0]);
        assert!((i32::from(c[0]) - 64).abs() <= 1, "Cb={}", c[0]);
        assert!((i32::from(c[1]) - 191).abs() <= 1, "Cr={}", c[1]);
    }

    #[test]
    fn gpu_image_wraps_real_frames() {
        let pool = BufferPool::new(8, 4, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let image = GpuImage::new(pool.next().unwrap());
        assert_eq!(image.buffer().pixel_format(), Some(PixelFormat::Bgra8));
        assert!(!image.uploaded());
        assert_eq!(image.bytes(), 8 * 4 * 4);
    }

    #[test]
    fn missing_files_have_no_image() {
        assert!(load_image("").is_none());
        assert!(image_size("/no/existe.png").is_none());
    }
}
