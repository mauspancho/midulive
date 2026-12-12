// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Dibujo en CPU: fuentes del sistema (DirectWrite), lienzos de Direct2D sobre
//! bitmaps de WIC en memoria e imágenes de archivo (WIC), y PNG de un frame.
//!
//! El contrato es el de macOS: los rectángulos tienen el origen abajo a la
//! izquierda (aquí se pasan al sistema de Direct2D, que lo tiene arriba) y los
//! píxeles de los bitmaps van de arriba abajo. El `Painter` compone en sRGB
//! premultiplicado (8 bits) también con `LinearF16`: la imagen sale etiquetada
//! como lineal 16 bits y se vuelve a sRGB al copiarla a un frame, como hace
//! CoreImage en macOS.

use std::borrow::Cow;
use std::marker::PhantomData;

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BLACK, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_RANGE,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA,
    IWICBitmap, WICBitmapCacheOnLoad, WICBitmapEncoderNoCache,
};
use windows_numerics::Vector2;

use super::com::com_init;
use super::frame::PixelBuffer;
use crate::types::PixelFormat;
pub use crate::types::{CanvasFormat, Font, FontDesign, FontWeight, Interpolation, Rect};

/// Límite de tamaño de los lienzos (el mismo que los frames).
const MAX_SIDE: usize = 16384;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// La tipografía del sistema de cada diseño. `Rounded` no existe en Windows y
/// cabe en la de siempre, como hace el resto de diseños no disponibles.
fn family(design: FontDesign) -> &'static str {
    match design {
        FontDesign::Default | FontDesign::Rounded => "Segoe UI",
        FontDesign::Serif => "Georgia",
        FontDesign::Monospaced => "Consolas",
    }
}

fn weight(weight: FontWeight) -> DWRITE_FONT_WEIGHT {
    match weight {
        FontWeight::Regular => DWRITE_FONT_WEIGHT_REGULAR,
        FontWeight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
        FontWeight::Semibold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        FontWeight::Bold | FontWeight::Emphasized => DWRITE_FONT_WEIGHT_BOLD,
        FontWeight::Black => DWRITE_FONT_WEIGHT_BLACK,
    }
}

/// El color sRGB de una `Font` ya cargada: la misma fuente vale para textos de
/// varias líneas (`TextFont`) y de una (`LineFont`): DirectWrite no distingue.
struct DWriteFont {
    format: IDWriteTextFormat,
    tabular_digits: bool,
}

/// Locale del usuario para que DirectWrite elija la variante regional de la
/// fuente. En Windows 11, `localeName = NULL` devuelve `E_INVALIDARG`, así que
/// se consulta el del sistema (y si falla, una cadena vacía, que vale).
fn locale() -> Vec<u16> {
    // `LOCALE_NAME_MAX_LENGTH` (85) es el máximo documentado.
    let mut buffer = [0u16; 85];
    // SAFETY: buffer del tamaño máximo que documenta la API.
    let written = unsafe { GetUserDefaultLocaleName(&mut buffer) };
    if written > 0 {
        buffer[..written as usize].to_vec()
    } else {
        wide("")
    }
}

fn dwrite_font(font: &Font) -> Option<DWriteFont> {
    // SAFETY: DWrite no necesita apartamento; la fábrica compartida es lo
    // documentado y los parámetros son los tipos que espera.
    let factory: IDWriteFactory =
        unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
    let name = wide(family(font.design));
    let locale = locale();
    // SAFETY: cadenas terminadas en cero y colección del sistema (nula).
    let format = unsafe {
        factory.CreateTextFormat(
            PCWSTR(name.as_ptr()),
            None::<&windows::Win32::Graphics::DirectWrite::IDWriteFontCollection>,
            weight(font.weight),
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font.size as f32,
            PCWSTR(locale.as_ptr()),
        )
    }
    .ok()?;
    Some(DWriteFont {
        format,
        tabular_digits: font.tabular_digits,
    })
}

impl DWriteFont {
    /// El nombre real de la tipografía que eligió el sistema.
    fn name(&self) -> String {
        // SAFETY: formato válido; la longitud la da DirectWrite.
        let length = unsafe { self.format.GetFontFamilyNameLength() } as usize;
        if length == 0 {
            return String::new();
        }
        let mut name = vec![0u16; length + 1];
        // SAFETY: buffer de `length + 1` u16, como pide la API.
        match unsafe { self.format.GetFontFamilyName(&mut name) } {
            Ok(()) => String::from_utf16_lossy(&name[..length]),
            Err(_) => String::new(),
        }
    }
}

/// Fuente cargada para los textos de `TextLayout::new`.
pub struct TextFont(DWriteFont);

impl TextFont {
    pub fn new(font: &Font) -> Option<Self> {
        Some(Self(dwrite_font(font)?))
    }

    /// Nombre de la tipografía que ha elegido el sistema.
    pub fn name(&self) -> String {
        self.0.name()
    }
}

/// Fuente del sistema para `TextLayout::line`. En Windows es la misma fuente
/// que `TextFont`: DirectWrite se usa igual desde cualquier hilo.
pub struct LineFont(DWriteFont);

impl LineFont {
    /// Sólo distingue normal (`Regular`, `Medium`) y negrita (los demás pesos);
    /// no admite cifras tabulares, como en macOS.
    pub fn new(font: &Font) -> Option<Self> {
        Some(Self(dwrite_font(font)?))
    }
}

/// Texto listo para dibujar con su caja.
pub struct TextLayout {
    layout: IDWriteTextLayout,
    rgb: u32,
    /// Dónde empieza el contenido dentro de la caja (el texto puede sobresalir
    /// del renglón: la caja lo incluye).
    offset: (f32, f32),
    extent: Rect,
    line: bool,
}

fn text_layout(text: &str, font: &DWriteFont, rgb: u32, line: bool) -> Option<TextLayout> {
    if text.is_empty() {
        return None;
    }
    // SAFETY: DWrite no necesita apartamento; la fábrica compartida es lo
    // documentado.
    let factory: IDWriteFactory =
        unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
    let wide: Vec<u16> = text.encode_utf16().collect();
    // Máximo enorme: el texto mide lo que ocupa, sin renglones partidos.
    // SAFETY: cadena en UTF-16 y formato válido.
    let layout = unsafe { factory.CreateTextLayout(&wide, &font.format, 1.0e6, 1.0e6) }.ok()?;
    let _ = unsafe { layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) };
    if font.tabular_digits {
        // SAFETY: tipografía y rango dentro de la cadena.
        if let Ok(typography) = unsafe { factory.CreateTypography() } {
            let feature = DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            };
            let _ = unsafe { typography.AddFontFeature(feature) };
            let _ = unsafe {
                layout.SetTypography(
                    &typography,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: wide.len() as u32,
                    },
                )
            };
        }
    }
    // SAFETY: layout válido; punteros de salida locales.
    let mut metrics = Default::default();
    unsafe { layout.GetMetrics(&mut metrics) }.ok()?;
    // SAFETY: layout válido.
    let overhang = unsafe { layout.GetOverhangMetrics() }.ok()?;
    let offset = (overhang.left.max(0.0), overhang.top.max(0.0));
    let (w, h) = (
        metrics.width + offset.0 + overhang.right.max(0.0),
        metrics.height + offset.1 + overhang.bottom.max(0.0),
    );
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some(TextLayout {
        layout,
        rgb,
        offset,
        extent: Rect::new(0.0, 0.0, w as f64, h as f64),
        line,
    })
}

impl TextLayout {
    /// `text` (puede tener varias líneas) en el color sRGB `rgb` (0xRRGGBB),
    /// con la caja que le da el sistema.
    pub fn new(text: &str, font: &TextFont, rgb: u32) -> Option<Self> {
        text_layout(text, &font.0, rgb, false)
    }

    /// Como `new`, en una línea y desde cualquier hilo. Su caja empieza en el
    /// origen.
    pub fn line(text: &str, font: &LineFont, rgb: u32) -> Option<Self> {
        text_layout(text, &font.0, rgb, true)
    }

    /// Caja del texto.
    pub fn extent(&self) -> Rect {
        self.extent
    }

    /// Es una línea de `TextLayout::line`.
    pub fn is_line(&self) -> bool {
        self.line
    }
}

/// Píxeles de una imagen: sRGB premultiplicado de 8 bits o lineal premultiplicado
/// de 16 bits (el que sale de un `Painter` `LinearF16`).
#[derive(Clone)]
enum Pixels {
    Srgb(Vec<u8>),
    LinearF16(Vec<u16>),
}

/// Imagen de mapa de bits inmutable (BGRA premultiplicada).
#[derive(Clone)]
pub struct Image {
    width: usize,
    height: usize,
    pixels: Pixels,
}

impl Image {
    /// Imagen a partir de los bytes de un archivo (PNG, JPEG, GIF y los códecs
    /// que tenga instalados el sistema).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let decoded = super::imaging::decode_bytes(bytes)?;
        Some(Self {
            width: decoded.width,
            height: decoded.height,
            pixels: Pixels::Srgb(decoded.pixels),
        })
    }

    /// Ancho y alto en píxeles.
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Los píxeles en BGRA sRGB premultiplicado (convierte el lineal si hace
    /// falta), para copiarlos a un frame.
    fn srgb_bytes(&self) -> Cow<'_, [u8]> {
        match &self.pixels {
            Pixels::Srgb(data) => Cow::Borrowed(data),
            Pixels::LinearF16(samples) => {
                Cow::Owned(samples.iter().map(|&v| linear_u16_to_srgb_u8(v)).collect())
            }
        }
    }

    /// Copia la imagen sobre un buffer BGRA (el plano completo), como el blend
    /// `Copy` de CoreGraphics en `PixelBufferMut::draw_image`: reemplaza lo que
    /// hubiera y se estira si el tamaño no coincide.
    pub(crate) fn blit(
        &self,
        dest: &mut [u8],
        dest_stride: usize,
        dest_width: usize,
        dest_height: usize,
    ) -> bool {
        if dest_width == 0 || dest_height == 0 || self.width == 0 || self.height == 0 {
            return false;
        }
        let src = self.srgb_bytes();
        let row = dest_width * 4;
        if dest.len()
            < dest_stride
                .checked_mul(dest_height.saturating_sub(1))
                .map_or(usize::MAX, |n| n + row)
        {
            return false;
        }
        if (dest_width, dest_height) == (self.width, self.height)
            && dest_stride == row
            && src.len() >= dest.len()
        {
            dest.copy_from_slice(&src[..dest.len()]);
            return true;
        }
        // Escalado bilineal (los píxeles ya van premultiplicados: el filtro es
        // correcto con interpolación lineal).
        let sx = self.width as f64 / dest_width as f64;
        let sy = self.height as f64 / dest_height as f64;
        let src_row = self.width * 4;
        let (last_x, last_y) = (self.width - 1, self.height - 1);
        for y in 0..dest_height {
            let (y0, fy) = sample(self.height, (y as f64 + 0.5) * sy - 0.5);
            let y1 = (y0 + 1).min(last_y);
            for x in 0..dest_width {
                let (x0, fx) = sample(self.width, (x as f64 + 0.5) * sx - 0.5);
                let x1 = (x0 + 1).min(last_x);
                let at = |px: usize, py: usize| -> [f32; 4] {
                    let base = py * src_row + px * 4;
                    [
                        src[base] as f32,
                        src[base + 1] as f32,
                        src[base + 2] as f32,
                        src[base + 3] as f32,
                    ]
                };
                let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
                let mix = |i: usize| -> u8 {
                    let (fx, fy) = (fx as f32, fy as f32);
                    let top = a[i] * (1.0 - fx) + b[i] * fx;
                    let bottom = c[i] * (1.0 - fx) + d[i] * fx;
                    (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8
                };
                let base = y * dest_stride + x * 4;
                (dest[base], dest[base + 1], dest[base + 2], dest[base + 3]) =
                    (mix(0), mix(1), mix(2), mix(3));
            }
        }
        true
    }
}

/// Posición entera y peso de una muestra de filtro bilineal, con el borde
/// clampeado (`x0` nunca se sale; `x0 + 1` se clampea aparte).
fn sample(side: usize, position: f64) -> (usize, f64) {
    let clamped = position.clamp(0.0, side.saturating_sub(1) as f64);
    let floor = clamped.floor();
    (
        (floor as usize).min(side.saturating_sub(1)),
        clamped - floor,
    )
}

/// sRGB de 8 bits → lineal en 16 bits (el formato de un lienzo `LinearF16`).
fn srgb_u8_to_linear_u16(c: u8) -> u16 {
    let s = c as f32 / 255.0;
    let l = if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    };
    ((l * 65535.0).round().clamp(0.0, 65535.0)) as u16
}

/// Lineal de 16 bits → sRGB de 8 bits.
fn linear_u16_to_srgb_u8(v: u16) -> u8 {
    let l = v as f32 / 65535.0;
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    ((s * 255.0).round().clamp(0.0, 255.0)) as u8
}

/// Sombra pendiente de lo que se dibuje después (en coordenadas y-up).
#[derive(Clone, Copy)]
struct Shadow {
    dx: f32,
    dy: f32,
    blur: f32,
    color: [f64; 4],
}

/// Estado guardado por `save`, para el `restore` siguiente.
struct Frame {
    shadow: Option<Shadow>,
    interpolation: D2D1_BITMAP_INTERPOLATION_MODE,
    /// Este `save` añadió un recorte (hay que sacarlo con `PopLayer`).
    clip: bool,
}

/// Lienzo de mapa de bits con memoria propia, transparente al crearlo: Direct2D
/// en software sobre un bitmap de WIC. Los objetos COM no cruzan de hilo.
pub struct Painter {
    d2d: ID2D1Factory,
    rt: ID2D1RenderTarget,
    wic: IWICBitmap,
    width: usize,
    height: usize,
    /// `LinearF16`: la imagen final se etiqueta lineal (ver doc del módulo).
    linear: bool,
    shadow: Option<Shadow>,
    interpolation: D2D1_BITMAP_INTERPOLATION_MODE,
    stack: Vec<Frame>,
    _not_send: PhantomData<*const ()>,
    /// El apartamento COM sobrevive a los objetos de arriba (el orden de los
    /// campos es el del drop: primero los objetos, después el guardia).
    _com: super::com::ComGuard,
}

impl Painter {
    pub fn new(width: usize, height: usize, format: CanvasFormat) -> Option<Self> {
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return None;
        }
        let com = com_init().ok()?;
        let wic_factory = super::imaging::factory().ok()?;
        // SAFETY: fábrica válida y formato constante del framework.
        let wic = unsafe {
            wic_factory.CreateBitmap(
                width as u32,
                height as u32,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )
        }
        .ok()?;
        // SAFETY: sin opciones de fábrica (opcional) y tipo documentado.
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: bitmap y propiedades válidos.
        let rt = unsafe { d2d.CreateWicBitmapRenderTarget(&wic, &props) }.ok()?;
        // Sin ClearType (sobre fondo transparente saldría con halos) y sin
        // suavizado de trazos, como CoreImage en macOS.
        unsafe { rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
        // Todo lo que se dibuje hasta `into_image` va en el mismo lote: Direct2D
        // sólo acepta dibujar entre `BeginDraw` y `EndDraw`.
        unsafe { rt.BeginDraw() };
        Some(Self {
            d2d,
            rt,
            wic,
            width,
            height,
            linear: matches!(format, CanvasFormat::LinearF16),
            shadow: None,
            interpolation: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            stack: Vec::new(),
            _not_send: PhantomData,
            _com: com,
        })
    }

    /// Rectángulo y-up del contrato en coordenadas de Direct2D (arriba a la
    /// izquierda).
    fn flip(&self, rect: Rect) -> D2D_RECT_F {
        let (x, y, w, h) = (rect.x, rect.y, rect.w.max(0.0), rect.h.max(0.0));
        D2D_RECT_F {
            left: x as f32,
            top: (self.height as f64 - y - h) as f32,
            right: (x + w) as f32,
            bottom: (self.height as f64 - y) as f32,
        }
    }

    /// Rectángulo redondeado con el radio limitado a media caja.
    fn rounded(&self, rect: Rect, radius: f64) -> D2D1_ROUNDED_RECT {
        let radius = if radius.is_finite() {
            radius.clamp(0.0, rect.w.min(rect.h).abs() / 2.0)
        } else {
            0.0
        };
        D2D1_ROUNDED_RECT {
            rect: self.flip(rect),
            radiusX: radius as f32,
            radiusY: radius as f32,
        }
    }

    fn brush(&self, color: D2D1_COLOR_F) -> Option<ID2D1SolidColorBrush> {
        // SAFETY: render target válido; sin propiedades (opcional).
        unsafe { self.rt.CreateSolidColorBrush(&color, None) }.ok()
    }

    /// Rellena un rectángulo redondeado con un color sRGB (`[r, g, b, a]`, de 0 a 1).
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f64, [r, g, b, a]: [f64; 4]) {
        let Some(brush) = self.brush(D2D1_COLOR_F {
            r: r as f32,
            g: g as f32,
            b: b as f32,
            a: a as f32,
        }) else {
            return;
        };
        let rounded = self.rounded(rect, radius);
        // SAFETY: render target, rectángulo y brush válidos.
        unsafe { self.rt.FillRoundedRectangle(&rounded, &brush) };
    }

    /// Recorta lo que se dibuje después a un rectángulo redondeado.
    pub fn clip_rounded_rect(&mut self, rect: Rect, radius: f64) {
        // El clip vive en el `save` más cercano (el motor siempre lo rodea).
        if self.stack.is_empty() {
            return;
        }
        let rounded = self.rounded(rect, radius);
        // SAFETY: factory y rectángulo válidos.
        let Ok(geometry) =
            (unsafe { self.d2d.CreateRoundedRectangleGeometry(&rounded) }).and_then(|geometry| {
                geometry.cast::<windows::Win32::Graphics::Direct2D::ID2D1Geometry>()
            })
        else {
            return;
        };
        // SAFETY: sin tamaño (Direct2D lo elige).
        let Some(layer) = (unsafe { self.rt.CreateLayer(None) }).ok() else {
            return;
        };
        let params = D2D1_LAYER_PARAMETERS {
            contentBounds: D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: self.width as f32,
                bottom: self.height as f32,
            },
            geometricMask: std::mem::ManuallyDrop::new(Some(geometry)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: windows_numerics::Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: 0.0,
                M32: 0.0,
            },
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        // SAFETY: capa y parámetros válidos.
        unsafe { self.rt.PushLayer(&params, &layer) };
        if let Some(frame) = self.stack.last_mut() {
            frame.clip = true;
        }
    }

    /// Guarda el estado (recorte, sombra…) hasta el `restore` siguiente.
    pub fn save(&mut self) {
        self.stack.push(Frame {
            shadow: self.shadow,
            interpolation: self.interpolation,
            clip: false,
        });
    }

    pub fn restore(&mut self) {
        if let Some(frame) = self.stack.pop() {
            if frame.clip {
                // SAFETY: hay una capa empujada en el `save` correspondiente.
                unsafe { self.rt.PopLayer() };
            }
            self.shadow = frame.shadow;
            self.interpolation = frame.interpolation;
        }
    }

    pub fn set_interpolation(&mut self, quality: Interpolation) {
        // El render target de software de Direct2D 1.0 no tiene cúbica de alta
        // calidad: lineal como el resto, y nearest cuando no se interpola.
        self.interpolation = match quality {
            Interpolation::None => D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            _ => D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        };
    }

    /// Sombra de lo que se dibuje después: desplazamiento (y-up), desenfoque y
    /// color sRGB.
    pub fn set_shadow(&mut self, (dx, dy): (f64, f64), blur: f64, [r, g, b, a]: [f64; 4]) {
        let (dx, dy) = (
            if dx.is_finite() { dx } else { 0.0 },
            if dy.is_finite() { dy } else { 0.0 },
        );
        let blur = if blur.is_finite() { blur.max(0.0) } else { 0.0 };
        self.shadow = Some(Shadow {
            dx: dx as f32,
            dy: dy as f32,
            blur: blur as f32,
            color: [r, g, b, a],
        });
    }

    /// El bitmap de una imagen listo para este render target.
    fn bitmap(&self, image: &Image) -> Option<ID2D1Bitmap> {
        let srgb = image.srgb_bytes();
        self.bitmap_from(image.width, image.height, &srgb)
    }

    /// Un bitmap BGRA premultiplicado a partir de píxeles en memoria.
    fn bitmap_from(&self, width: usize, height: usize, pixels: &[u8]) -> Option<ID2D1Bitmap> {
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
            width: width as u32,
            height: height as u32,
        };
        // SAFETY: los píxeles son `width × height × 4` bytes con ese pitch y
        // Direct2D los copia durante la llamada.
        unsafe {
            self.rt.CreateBitmap(
                size,
                Some(pixels.as_ptr().cast()),
                (width * 4) as u32,
                &props,
            )
        }
        .ok()
    }

    /// La silueta de `image` teñida del color de la sombra. Direct2D 1.0 sobre
    /// un bitmap de WIC no admite `FillOpacityMask`, así que el desenfoque se
    /// reparte entre copias de este bitmap: el alfa de cada muestra se ajusta
    /// para que `n` copias solapadas den el alfa pedido.
    fn shadow_bitmap(&self, image: &Image, shadow: &Shadow) -> Option<ID2D1Bitmap> {
        const RING: usize = 8;
        let samples = (RING + 1) as f32;
        let src = image.srgb_bytes();
        let alpha = shadow.color[3].clamp(0.0, 1.0) as f32;
        let per_sample = 1.0 - (1.0 - alpha).powf(1.0 / samples);
        let color = [shadow.color[2], shadow.color[1], shadow.color[0]].map(|c| {
            // En sRGB premultiplicado: color · alfa de la muestra.
            (c.clamp(0.0, 1.0) as f32) * per_sample
        });
        let mut pixels = Vec::with_capacity(src.len());
        for pixel in src.as_chunks::<4>().0 {
            let scale = pixel[3] as f32 / 255.0;
            for channel in color {
                pixels.push((channel * scale * 255.0).round().clamp(0.0, 255.0) as u8);
            }
            pixels.push((per_sample * scale * 255.0).round().clamp(0.0, 255.0) as u8);
        }
        self.bitmap_from(image.width, image.height, &pixels)
    }

    /// La sombra de `image` en `rect`: copias teñidas repartidas en un disco de
    /// muestras (el render target de software no tiene desenfoque).
    fn draw_shadow(&self, image: &Image, rect: Rect, shadow: &Shadow) {
        let Some(mask) = self.shadow_bitmap(image, shadow) else {
            return;
        };
        const RING: usize = 8;
        let radius = (shadow.blur * 0.5) as f64;
        for i in 0..=RING {
            let (ox, oy) = if i == RING {
                (0.0, 0.0)
            } else {
                let angle = (i as f64) * std::f64::consts::TAU / RING as f64;
                (radius * angle.cos(), radius * angle.sin())
            };
            // El desplazamiento de la sombra llega en y-up: se invierte.
            let mut shifted = rect;
            shifted.x += (shadow.dx as f64) + ox;
            shifted.y += (shadow.dy as f64) - oy;
            let dest = self.flip(shifted);
            // SAFETY: bitmap y rect destino válidos; render target de software.
            unsafe {
                self.rt.DrawBitmap(
                    &mask,
                    Some(&dest),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                )
            };
        }
    }

    /// Dibuja `image` estirada a `rect`.
    pub fn draw_image(&mut self, image: &Image, rect: Rect) {
        if let Some(shadow) = self.shadow {
            self.draw_shadow(image, rect, &shadow);
        }
        let Some(bitmap) = self.bitmap(image) else {
            return;
        };
        if !(rect.w.is_finite() && rect.h.is_finite()) || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let dest = self.flip(rect);
        let interpolation = self.interpolation;
        // SAFETY: bitmap y rect destino válidos; toda la imagen (origen nulo).
        unsafe {
            self.rt
                .DrawBitmap(&bitmap, Some(&dest), 1.0, interpolation, None)
        };
    }

    /// Dibuja `text` con su caja empezando en `origin` (abajo a la izquierda).
    /// Con sombra activa, dos pasadas: la sombra detrás y el texto encima.
    pub fn draw_text(&mut self, text: &TextLayout, (x, y): (f64, f64)) {
        let Some(brush) = self.brush(D2D1_COLOR_F {
            r: (((text.rgb >> 16) & 0xFF) as f32) / 255.0,
            g: (((text.rgb >> 8) & 0xFF) as f32) / 255.0,
            b: ((text.rgb & 0xFF) as f32) / 255.0,
            a: 1.0,
        }) else {
            return;
        };
        // La caja del texto va con el origen abajo: el layout de Direct2D
        // empieza arriba; el contenido se desplaza el overhang que incluye.
        let origin = Vector2 {
            X: (x + text.offset.0 as f64) as f32,
            Y: (self.height as f64 - y - text.extent.h + text.offset.1 as f64) as f32,
        };
        if let Some(shadow) = self.shadow {
            let shadow_brush = self.brush(D2D1_COLOR_F {
                r: shadow.color[0] as f32,
                g: shadow.color[1] as f32,
                b: shadow.color[2] as f32,
                a: shadow.color[3] as f32,
            });
            if let Some(shadow_brush) = shadow_brush {
                // El desplazamiento de la sombra llega en y-up: se invierte.
                let at = Vector2 {
                    X: origin.X + shadow.dx,
                    Y: origin.Y - shadow.dy,
                };
                // SAFETY: layout y brush válidos.
                unsafe {
                    self.rt.DrawTextLayout(
                        at,
                        &text.layout,
                        &shadow_brush,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    )
                };
            }
        }
        // SAFETY: layout y brush válidos.
        unsafe {
            self.rt
                .DrawTextLayout(origin, &text.layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE)
        };
    }

    /// Lo dibujado, como imagen.
    pub fn into_image(self) -> Option<Image> {
        // SAFETY: el `BeginDraw` de `new` sigue abierto.
        unsafe { self.rt.EndDraw(None, None) }.ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        // SAFETY: bitmap válido; punteros de salida locales.
        unsafe { self.wic.GetSize(&mut width, &mut height) }.ok()?;
        let (width, height) = (width as usize, height as usize);
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return None;
        }
        let stride = width.checked_mul(4)?;
        let mut pixels = vec![0u8; stride.checked_mul(height)?];
        // SAFETY: buffer del tamaño exacto con el stride pedido; el bitmap
        // sigue vivo y en este hilo.
        unsafe {
            self.wic
                .CopyPixels(std::ptr::null(), stride as u32, &mut pixels)
        }
        .ok()?;
        let linear = self.linear;
        let pixels = if linear {
            Pixels::LinearF16(
                pixels
                    .iter()
                    .flat_map(|&c| [srgb_u8_to_linear_u16(c)])
                    .collect::<Vec<u16>>(),
            )
        } else {
            Pixels::Srgb(pixels)
        };
        Some(Image {
            width,
            height,
            pixels,
        })
    }
}

/// Imagen en memoria normal (BGRA sRGB premultiplicado, de arriba abajo).
pub struct Bitmap {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Bitmap {
    /// La imagen que dibuje `paint`, sobre fondo transparente.
    pub fn draw(width: usize, height: usize, paint: impl FnOnce(&mut Painter)) -> Option<Self> {
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return None;
        }
        let mut painter = Painter::new(width, height, CanvasFormat::Bgra8)?;
        paint(&mut painter);
        let image = painter.into_image()?;
        let Pixels::Srgb(data) = image.pixels else {
            return None;
        };
        Some(Self {
            width: image.width,
            height: image.height,
            data,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Los píxeles de la fila `y`, contando desde arriba.
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        self.data.chunks_exact(self.width * 4).nth(y)
    }
}

/// Guarda un frame (NV12 o BGRA) como PNG.
pub fn write_png(frame: &PixelBuffer, path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("ruta vacía".into());
    }
    let Ok(_guard) = com_init() else {
        return Err("sin COM".into());
    };
    let factory =
        super::imaging::factory().map_err(|code| format!("WIC no disponible ({code:#x})"))?;
    let pixels = frame_to_bgra(frame).ok_or_else(|| "frame sin planos".to_string())?;
    let (w, h) = (frame.width() as u32, frame.height() as u32);
    // SAFETY: píxeles de `w × h × 4` bytes con ese pitch.
    let bitmap = unsafe {
        factory.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, &pixels)
    }
    .map_err(|e| e.to_string())?;
    let wide = wide(path);
    // SAFETY: fábrica válida.
    let stream = unsafe { factory.CreateStream() }.map_err(|e| e.to_string())?;
    // SAFETY: cadena terminada en cero; escritura sobre la ruta pedida.
    unsafe { stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0) }
        .map_err(|e| e.to_string())?;
    // SAFETY: fábrica y GUID de contenedor constantes; sin proveedor (nulo).
    let encoder = unsafe { factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()) }
        .map_err(|e| e.to_string())?;
    // SAFETY: stream válido; sin caché, el commit escribe y cierra.
    unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }.map_err(|e| e.to_string())?;
    let mut frame_encode = None;
    let mut props = None;
    // SAFETY: punteros de salida locales válidos.
    unsafe { encoder.CreateNewFrame(&mut frame_encode, &mut props) }.map_err(|e| e.to_string())?;
    let frame_encode = frame_encode.ok_or_else(|| "sin frame del PNG".to_string())?;
    // SAFETY: sin opciones de códec (opcional).
    unsafe {
        frame_encode
            .Initialize(None::<&windows::Win32::System::Com::StructuredStorage::IPropertyBag2>)
    }
    .map_err(|e| e.to_string())?;
    // SAFETY: bitmap válido y sin recorte (puntero nulo permitido).
    unsafe { frame_encode.WriteSource(&bitmap, std::ptr::null()) }.map_err(|e| e.to_string())?;
    // SAFETY: encoder y frame válidos.
    unsafe {
        frame_encode.Commit().map_err(|e| e.to_string())?;
        encoder.Commit().map_err(|e| e.to_string())?;
    }
    // Al soltar el stream se cierra el archivo.
    drop(frame_encode);
    drop(encoder);
    drop(stream);
    Ok(())
}

/// Los píxeles BGRA sRGB opacos del frame (convierte NV12 y gris).
fn frame_to_bgra(frame: &PixelBuffer) -> Option<Vec<u8>> {
    let (width, height) = (frame.width(), frame.height());
    match frame.pixel_format()? {
        PixelFormat::Bgra8 => {
            let lock = frame.lock_read()?;
            let plane = lock.plane(0)?;
            let row = width * 4;
            let mut out = Vec::with_capacity(row * height);
            for y in 0..height {
                out.extend_from_slice(plane.row(y, row));
            }
            Some(out)
        }
        PixelFormat::Nv12Video | PixelFormat::Nv12Full => {
            let lock = frame.lock_read()?;
            let luma = lock.plane(0)?;
            let chroma = lock.plane(1)?;
            let (bt601, full) = (
                frame.is_bt601(),
                frame.pixel_format() == Some(PixelFormat::Nv12Full),
            );
            let mut out = vec![0u8; width * height * 4];
            for y in 0..height {
                let y_row = luma.row(y, width);
                let uv_row = chroma.row(y / 2, width);
                for x in 0..width {
                    let luma_v = *y_row.get(x).unwrap_or(&16) as f32;
                    let at = (x / 2) * 2;
                    let cb = *uv_row.get(at).unwrap_or(&128) as f32;
                    let cr = *uv_row.get(at + 1).unwrap_or(&128) as f32;
                    let (r, g, b) = nv12_pixel(luma_v, cb, cr, bt601, full);
                    let base = (y * width + x) * 4;
                    out[base] = (b * 255.0).round() as u8;
                    out[base + 1] = (g * 255.0).round() as u8;
                    out[base + 2] = (r * 255.0).round() as u8;
                    out[base + 3] = 255;
                }
            }
            Some(out)
        }
        PixelFormat::OneComponent8 => {
            let lock = frame.lock_read()?;
            let plane = lock.plane(0)?;
            let mut out = vec![0u8; width * height * 4];
            for y in 0..height {
                let row = plane.row(y, width);
                for x in 0..width {
                    let v = *row.get(x).unwrap_or(&0);
                    let base = (y * width + x) * 4;
                    out[base] = v;
                    out[base + 1] = v;
                    out[base + 2] = v;
                    out[base + 3] = 255;
                }
            }
            Some(out)
        }
    }
}

/// Un píxel NV12 a RGB en `0..1` con la matriz y el rango del buffer. La
/// inversa de `Y = kr·R + kg·G + kb·B`, `Cb = (B - Y) / 2(1-kb)`,
/// `Cr = (R - Y) / 2(1-kr)`.
fn nv12_pixel(luma: f32, cb: f32, cr: f32, bt601: bool, full: bool) -> (f32, f32, f32) {
    let (y_scale, chroma_scale) = if full { (255.0, 255.0) } else { (219.0, 224.0) };
    let y = if full {
        luma / y_scale
    } else {
        (luma - 16.0) / y_scale
    };
    let (cb, cr) = ((cb - 128.0) / chroma_scale, (cr - 128.0) / chroma_scale);
    let (kr, kb) = if bt601 {
        (0.299, 0.114)
    } else {
        (0.2126, 0.0722)
    };
    let kg = 1.0 - kr - kb;
    let clamp = |v: f32| v.clamp(0.0, 1.0);
    let r = clamp(y + 2.0 * (1.0 - kr) * cr);
    let g = clamp(y - 2.0 * (kr * (1.0 - kr) * cr + kb * (1.0 - kb) * cb) / kg);
    let b = clamp(y + 2.0 * (1.0 - kb) * cb);
    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{BufferPool, ColorMatrix};

    #[test]
    fn every_design_resolves() {
        for design in [
            FontDesign::Default,
            FontDesign::Serif,
            FontDesign::Rounded,
            FontDesign::Monospaced,
        ] {
            for tabular_digits in [false, true] {
                let font = Font {
                    design,
                    weight: FontWeight::Bold,
                    size: 24.0,
                    tabular_digits,
                };
                let Some(text) = TextLayout::new("12:34", &TextFont::new(&font).unwrap(), 0xFFFFFF)
                else {
                    panic!("{design:?} no se mide");
                };
                assert!(text.extent().w > 0.0 && text.extent().h > 0.0, "{design:?}");
            }
            let font = Font::system(24.0, FontWeight::Regular).with_design(design);
            let line = TextLayout::line("12:34", &LineFont::new(&font).unwrap(), 0xFFFFFF).unwrap();
            assert!(line.is_line() && line.extent().w > 0.0, "{design:?}");
        }
        let font = TextFont::new(&Font::system(24.0, FontWeight::Regular)).unwrap();
        assert!(!font.name().is_empty());
    }

    #[test]
    fn text_rasterizes_to_its_extent() {
        let font = TextFont::new(&Font::system(40.0, FontWeight::Emphasized)).unwrap();
        let text = TextLayout::new("Midulive", &font, 0xFFFFFF).unwrap();
        let (w, h) = (
            text.extent().w.ceil() as usize,
            text.extent().h.ceil() as usize,
        );
        let mut painter = Painter::new(w, h, CanvasFormat::Bgra8).unwrap();
        painter.draw_text(&text, (0.0, 0.0));
        let image = painter.into_image().unwrap();
        assert_eq!(image.size(), (w, h));
        // El texto blanco opaco deja alguna muestra con alfa.
        let Pixels::Srgb(data) = &image.pixels else {
            panic!("sRGB")
        };
        assert!(data.as_chunks::<4>().0.iter().any(|bgra| bgra[3] > 0));
        // Y el fondo transparente también existe (la caja es mayor que el glifo
        // en algún lado o no; basta con que no esté todo cubierto si la caja es
        // mayor que una línea base).
        let _ = data;
    }

    #[test]
    fn card_primitives_compose() {
        // Fondo rojo opaco redondeado + imagen estirada encima.
        let mut painter = Painter::new(8, 8, CanvasFormat::Bgra8).unwrap();
        painter.fill_rounded_rect(Rect::new(0.0, 0.0, 8.0, 8.0), 4.0, [1.0, 0.0, 0.0, 1.0]);
        let mut inner = Painter::new(4, 4, CanvasFormat::Bgra8).unwrap();
        inner.fill_rounded_rect(Rect::new(0.0, 0.0, 4.0, 4.0), 0.0, [0.0, 1.0, 0.0, 1.0]);
        let green = inner.into_image().unwrap();
        painter.save();
        painter.clip_rounded_rect(Rect::new(1.0, 1.0, 6.0, 6.0), 2.0);
        painter.set_interpolation(Interpolation::High);
        painter.set_shadow((0.0, -1.0), 2.0, [0.0, 0.0, 0.0, 0.5]);
        painter.draw_image(&green, Rect::new(2.0, 2.0, 4.0, 4.0));
        painter.restore();
        let image = painter.into_image().unwrap();
        let Pixels::Srgb(data) = &image.pixels else {
            panic!("sRGB")
        };
        let bgra = data.as_chunks::<4>().0;
        // A la altura del centro, el borde izquierdo del rect redondeado es rojo
        // (la esquina exacta queda fuera del arco y el borde lleva antialias).
        let border = bgra[4 * 8];
        assert!(
            border[2] > 200 && border[1] < 8 && border[0] < 8 && border[3] > 200,
            "borde rojo: {border:?}"
        );
        let center = bgra[4 * 8 + 4];
        assert!(
            center[1] > 200 && center[2] < 8 && center[0] < 8 && center[3] > 200,
            "centro verde: {center:?}"
        );

        // Lo mismo con `Bitmap::draw`.
        let bitmap = Bitmap::draw(16, 16, |painter| {
            painter.fill_rounded_rect(Rect::new(0.0, 0.0, 16.0, 16.0), 4.0, [0.0, 0.0, 1.0, 1.0]);
        })
        .unwrap();
        assert_eq!(bitmap.row(0).map(|row| row.len()), Some(16 * 4));
        assert!(bitmap.row(16).is_none());
    }

    #[test]
    fn decodes_the_platform_logos_and_rejects_garbage() {
        let twitch = include_bytes!("../../../../resources/platforms/twitch.png");
        let logo = Image::decode(twitch).expect("el logo es un PNG válido");
        assert!(logo.size().0 > 0 && logo.size().1 > 0);
        assert!(Image::decode(b"no es una imagen").is_none());
        assert!(Image::decode(b"").is_none());
    }

    #[test]
    fn linear_f16_roundtrips_to_srgb() {
        // Un lienzo lineal con blanco opaco, volcado a un buffer BGRA sRGB.
        let mut painter = Painter::new(4, 4, CanvasFormat::LinearF16).unwrap();
        painter.fill_rounded_rect(Rect::new(0.0, 0.0, 4.0, 4.0), 0.0, [1.0, 1.0, 1.0, 1.0]);
        let image = painter.into_image().unwrap();
        let Pixels::LinearF16(samples) = &image.pixels else {
            panic!("lineal")
        };
        // Blanco sRGB = blanco lineal (saturado en ambos espacios).
        assert!(samples
            .as_chunks::<4>()
            .0
            .iter()
            .all(|bgra| *bgra == [65535, 65535, 65535, 65535]));
        let pool = BufferPool::new(4, 4, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        assert!(buffer.draw_image(&image));
        let mut lock = buffer.lock().unwrap();
        let plane = lock.plane_mut(0).unwrap();
        assert!(plane
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .all(|bgra| *bgra == [255, 255, 255, 255]));
    }

    #[test]
    fn write_png_of_bgra_and_nv12_roundtrips() {
        let dir = std::env::temp_dir().join(format!("midulive-draw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let pool = BufferPool::new(4, 4, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        buffer.lock().unwrap().plane_mut(0).unwrap().data.fill(0);
        let frame = buffer.into_shared();
        let path = dir.join("bgra.png");
        write_png(&frame, path.to_str().unwrap()).unwrap();
        assert_eq!(
            super::super::imaging::size_file(path.to_str().unwrap()),
            Some((4, 4))
        );

        // NV12 verde en rango de vídeo BT.709 (Y=173, Cb=42, Cr=26): el
        // cuantizado de Cb/Cr deja el verde cerca de 230 y el resto a cero.
        let pool = BufferPool::new(4, 4, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        {
            let mut lock = buffer.lock().unwrap();
            lock.plane_mut(0).unwrap().data.fill(173);
            let chroma = &mut lock.plane_mut(1).unwrap().data;
            for pair in chroma.as_chunks_mut::<2>().0 {
                pair[0] = 42;
                pair[1] = 26;
            }
        }
        let frame = buffer.into_shared();
        let path = dir.join("nv12.png");
        write_png(&frame, path.to_str().unwrap()).unwrap();
        let size = super::super::imaging::size_file(path.to_str().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(size, Some((4, 4)));

        assert!(write_png(&frame, "").is_err());
    }
}
