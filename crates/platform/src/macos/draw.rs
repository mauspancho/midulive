//! Dibujo en CPU: fuentes del sistema, textos, imágenes y lienzos de mapa de
//! bits (AppKit, Core Text y CoreGraphics), y PNG de un frame.
//!
//! Dos clases de texto: el de AppKit (`TextFont` y `TextLayout::new`), con
//! varias líneas y la caja que le da CoreImage, que no vale en segundo plano y
//! se crea y dibuja de uno en uno; y el de Core Text (`LineFont` y
//! `TextLayout::line`), de una línea y desde cualquier hilo.

use crate::macos::cf::{as_cfdict, dict, nsdict};
use crate::macos::cg::{bitmap_context, extended_linear_srgb, srgb};
use crate::macos::ci::ImageExt;
use crate::macos::consts;
use crate::macos::frame::PixelBuffer;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{
    NSAttributedStringNSExtendedStringDrawing, NSBitmapImageRep, NSColor, NSFont, NSFontAttributeName, NSFontDescriptor,
    NSFontDescriptorSystemDesign, NSFontFeatureSelectorIdentifierKey, NSFontFeatureSettingsAttribute,
    NSFontFeatureTypeIdentifierKey, NSFontWeight, NSForegroundColorAttributeName, NSGraphicsContext, NSStringDrawingOptions,
};
use objc2_core_foundation::{CFAttributedString, CFRetained, CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreateImage, CGBitmapContextGetBytesPerRow, CGBitmapContextGetData, CGColor, CGColorSpace, CGContext,
    CGImage, CGInterpolationQuality, CGPath,
};
use objc2_core_image::{CIContext, CIImage, kCIFormatRGBA8};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontUIFontType, CTLine, kCTFontAttributeName, kCTForegroundColorAttributeName,
};
use objc2_foundation::{NSArray, NSAttributedString, NSData, NSDictionary, NSNumber, NSString, NSURL};

pub use crate::types::{CanvasFormat, Font, FontDesign, FontWeight, Interpolation, Rect};

fn cg_rect(rect: Rect) -> CGRect {
    CGRect::new(CGPoint::new(rect.x, rect.y), CGSize::new(rect.w, rect.h))
}

fn ns_weight(weight: FontWeight) -> NSFontWeight {
    match weight {
        FontWeight::Regular => consts::NSFontWeightRegular(),
        FontWeight::Medium => consts::NSFontWeightMedium(),
        FontWeight::Semibold => consts::NSFontWeightSemibold(),
        FontWeight::Bold | FontWeight::Emphasized => consts::NSFontWeightBold(),
        FontWeight::Black => consts::NSFontWeightBlack(),
    }
}

fn ns_design(design: FontDesign) -> Option<&'static NSFontDescriptorSystemDesign> {
    match design {
        FontDesign::Default => None,
        FontDesign::Serif => Some(consts::NSFontDescriptorSystemDesignSerif()),
        FontDesign::Rounded => Some(consts::NSFontDescriptorSystemDesignRounded()),
        FontDesign::Monospaced => Some(consts::NSFontDescriptorSystemDesignMonospaced()),
    }
}

/// `text` con la fuente `font` y el color sRGB `rgb` (0xRRGGBB).
fn attributed(text: &str, font: &NSFont, rgb: u32) -> Retained<NSAttributedString> {
    let channel = |shift: u32| ((rgb >> shift) & 0xFF) as f64 / 255.0;
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: claves constantes del framework con los tipos de valor que
        // documentan (NSFont y NSColor).
        unsafe {
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), 1.0);
            let attrs = nsdict(&[(NSFontAttributeName, font), (NSForegroundColorAttributeName, &color)]);
            NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(text), Some(&attrs))
        }
    })
}

/// El descriptor con cifras tabulares (kNumberSpacingType → kMonospacedNumbersSelector).
fn tabular_digits(descriptor: &NSFontDescriptor) -> Retained<NSFontDescriptor> {
    let (kind, selector) = (NSNumber::new_i64(6), NSNumber::new_i64(0));
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: claves constantes del framework con los tipos de valor que
        // documentan (NSNumber y NSArray de diccionarios).
        unsafe {
            let feature = nsdict(&[(NSFontFeatureTypeIdentifierKey, &kind), (NSFontFeatureSelectorIdentifierKey, &selector)]);
            let features = NSArray::from_retained_slice(&[feature]);
            let attrs = nsdict(&[(NSFontFeatureSettingsAttribute, &features)]);
            descriptor.fontDescriptorByAddingAttributes(&attrs)
        }
    })
}

/// Fuente cargada para los textos de `TextLayout::new`. Crearla, usarla y
/// soltarla, de uno en uno: si dos hilos sueltan una a la vez, el proceso
/// puede caer.
pub struct TextFont(Retained<NSFont>);

impl TextFont {
    pub fn new(font: &Font) -> Option<Self> {
        let (size, weight) = (font.size, ns_weight(font.weight));
        if font.tabular_digits {
            let design = match font.design {
                FontDesign::Default => return Some(Self(NSFont::monospacedDigitSystemFontOfSize_weight(size, weight))),
                FontDesign::Monospaced => return Some(Self(NSFont::monospacedSystemFontOfSize_weight(size, weight))),
                FontDesign::Rounded => consts::NSFontDescriptorSystemDesignRounded(),
                FontDesign::Serif => consts::NSFontDescriptorSystemDesignSerif(),
            };
            let base = NSFont::monospacedDigitSystemFontOfSize_weight(size, weight);
            let Some(descriptor) = base.fontDescriptor().fontDescriptorWithDesign(design) else { return Some(Self(base)) };
            // Cifras tabulares.
            let descriptor = tabular_digits(&descriptor);
            return Some(Self(NSFont::fontWithDescriptor_size(&descriptor, size).unwrap_or(base)));
        }
        let base = match font.weight {
            FontWeight::Emphasized => NSFont::boldSystemFontOfSize(size),
            _ => NSFont::systemFontOfSize_weight(size, weight),
        };
        let Some(design) = ns_design(font.design) else { return Some(Self(base)) };
        let Some(descriptor) = base.fontDescriptor().fontDescriptorWithDesign(design) else { return Some(Self(base)) };
        Some(Self(NSFont::fontWithDescriptor_size(&descriptor, size).unwrap_or(base)))
    }

    /// Nombre de la tipografía que ha elegido el sistema.
    pub fn name(&self) -> String {
        self.0.fontName().to_string()
    }
}

/// Fuente del sistema de Core Text, para `TextLayout::line`. `NSFont` no sirve
/// en segundo plano: al soltar una, AppKit toca una tabla global y el proceso
/// puede caer si otro hilo usa texto.
pub struct LineFont(CFRetained<CTFont>);

impl LineFont {
    /// Sólo distingue normal (`Regular`, `Medium`) y negrita (los demás pesos);
    /// no admite cifras tabulares.
    pub fn new(font: &Font) -> Option<Self> {
        let bold = !matches!(font.weight, FontWeight::Regular | FontWeight::Medium);
        let (size, design) = (font.size, ns_design(font.design));
        let kind = if bold { CTFontUIFontType::EmphasizedSystem } else { CTFontUIFontType::System };
        // SAFETY: sin idioma ni matriz (opcionales); CTFontDescriptor y
        // NSFontDescriptor son toll-free bridged: el mismo objeto.
        unsafe {
            let font = CTFont::new_ui_font_for_language(kind, size, None)?;
            let Some(design) = design else { return Some(Self(font)) };
            let base = font.font_descriptor();
            let base = &*(&*base as *const CTFontDescriptor as *const NSFontDescriptor);
            let Some(designed) = base.fontDescriptorWithDesign(design) else { return Some(Self(font)) };
            let designed = &*(&*designed as *const NSFontDescriptor as *const CTFontDescriptor);
            Some(Self(CTFont::with_font_descriptor(designed, size, std::ptr::null())))
        }
    }
}

/// Una línea de texto de Core Text, lista para dibujar desde cualquier hilo.
struct Line {
    line: CFRetained<CTLine>,
    width: f64,
    height: f64,
    /// De la base de la caja a la línea base.
    descent: f64,
}

impl Line {
    /// `text` en el color sRGB `rgb` (0xRRGGBB).
    fn new(text: &str, font: &LineFont, rgb: u32) -> Option<Self> {
        let channel = |shift: u32| ((rgb >> shift) & 0xFF) as f64 / 255.0;
        let color = CGColor::new_srgb(channel(16), channel(8), channel(0), 1.0);
        let attributes = dict();
        // SAFETY: claves constantes con los tipos de valor que documentan (CTFont y
        // CGColor); los punteros de salida apuntan a variables locales.
        unsafe {
            attributes.set(kCTFontAttributeName, &font.0);
            attributes.set(kCTForegroundColorAttributeName, &color);
            let string = CFAttributedString::new(None, Some(&CFString::from_str(text)), Some(as_cfdict(&attributes)))?;
            let line = CTLine::with_attributed_string(&string);
            let (mut ascent, mut descent, mut leading) = (0.0, 0.0, 0.0);
            let width = line.typographic_bounds(&mut ascent, &mut descent, &mut leading);
            let descent = descent.ceil();
            Some(Self { line, width, height: ascent.ceil() + descent + leading.ceil(), descent })
        }
    }

    /// Dibuja la línea con su caja empezando en `origin` (abajo a la izquierda).
    fn draw(&self, ctx: &CGContext, origin: CGPoint) {
        CGContext::set_text_position(Some(ctx), origin.x, origin.y + self.descent);
        // SAFETY: línea y contexto válidos.
        unsafe { self.line.draw(ctx) };
    }
}

enum Content {
    /// Con AppKit y la caja que le da CoreImage.
    AppKit(Retained<NSAttributedString>),
    /// Una línea de Core Text.
    Line(Line),
}

/// Texto listo para dibujar con su caja.
pub struct TextLayout {
    content: Content,
    extent: Rect,
}

impl TextLayout {
    /// `text` (puede tener varias líneas) en el color sRGB `rgb` (0xRRGGBB), con
    /// la caja que le daría `CIAttributedTextImageGenerator`.
    pub fn new(text: &str, font: &TextFont, rgb: u32) -> Option<Self> {
        let string = attributed(text, &font.0, rgb);
        let extent = crate::macos::ci::text_image(&string)?.bounds();
        let extent = Rect::new(extent.origin.x, extent.origin.y, extent.size.width, extent.size.height);
        Some(Self { content: Content::AppKit(string), extent })
    }

    /// Como `new`, en una línea y desde cualquier hilo. Su caja empieza en el origen.
    pub fn line(text: &str, font: &LineFont, rgb: u32) -> Option<Self> {
        let line = Line::new(text, font, rgb)?;
        let extent = Rect::new(0.0, 0.0, line.width, line.height);
        Some(Self { content: Content::Line(line), extent })
    }

    /// Caja del texto.
    pub fn extent(&self) -> Rect {
        self.extent
    }

    /// Es una línea de `TextLayout::line`.
    pub fn is_line(&self) -> bool {
        matches!(self.content, Content::Line(_))
    }

    /// La cadena de AppKit de un texto de `new`.
    pub(crate) fn attributed(&self) -> Option<&NSAttributedString> {
        match &self.content {
            Content::AppKit(string) => Some(string),
            Content::Line(_) => None,
        }
    }
}

/// Imagen de mapa de bits inmutable.
#[derive(Clone)]
pub struct Image(pub(crate) CFRetained<CGImage>);

impl Image {
    /// Imagen a partir de los bytes de un archivo (PNG, JPEG, WebP, GIF…).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        objc2::rc::autoreleasepool(|_| {
            NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(bytes))?.CGImage().map(|image| Self(image.into()))
        })
    }

    /// Ancho y alto en píxeles.
    pub fn size(&self) -> (usize, usize) {
        (CGImage::width(Some(&self.0)), CGImage::height(Some(&self.0)))
    }
}

/// Rectángulo con las esquinas redondeadas (el radio se limita a media caja).
fn rounded_rect(rect: CGRect, radius: f64) -> CFRetained<CGPath> {
    let finite = rect.origin.x.is_finite()
        && rect.origin.y.is_finite()
        && rect.size.width.is_finite()
        && rect.size.height.is_finite();
    let rect = if finite {
        CGRect::new(
            CGPoint::new(rect.origin.x + rect.size.width.min(0.0), rect.origin.y + rect.size.height.min(0.0)),
            CGSize::new(rect.size.width.abs(), rect.size.height.abs()),
        )
    } else {
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0))
    };
    let max = (rect.size.width.min(rect.size.height) / 2.0).max(0.0);
    let radius = if radius.is_finite() { radius.clamp(0.0, max) } else { 0.0 };
    // SAFETY: rectángulo normalizado y finito, radio dentro de lo que admite
    // CoreGraphics y sin transformación (puntero nulo permitido).
    unsafe { CGPath::with_rounded_rect(rect, radius, radius, std::ptr::null()) }
}

/// Lienzo de mapa de bits con memoria propia, transparente al crearlo, con el
/// origen abajo a la izquierda.
pub struct Painter {
    ctx: CFRetained<CGContext>,
}

impl Painter {
    pub fn new(width: usize, height: usize, format: CanvasFormat) -> Option<Self> {
        let ctx = match format {
            // kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little = BGRA premultiplicado.
            CanvasFormat::Bgra8 => bitmap_context(width, height, 8, &*srgb()?, 2 | (2 << 12))?,
            // kCGImageAlphaPremultipliedLast | kCGBitmapFloatComponents | kCGBitmapByteOrder16Little.
            CanvasFormat::LinearF16 => {
                bitmap_context(width, height, 16, &*extended_linear_srgb()?, 1 | (1 << 8) | (1 << 12))?
            }
        };
        Some(Self { ctx })
    }

    /// Rellena un rectángulo redondeado con un color sRGB (`[r, g, b, a]`, de 0 a 1).
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f64, [r, g, b, a]: [f64; 4]) {
        let ctx = &self.ctx;
        let color = CGColor::new_srgb(r, g, b, a);
        let path = rounded_rect(cg_rect(rect), radius);
        CGContext::set_fill_color_with_color(Some(ctx), Some(&color));
        CGContext::add_path(Some(ctx), Some(&path));
        CGContext::fill_path(Some(ctx));
    }

    /// Recorta lo que se dibuje después a un rectángulo redondeado.
    pub fn clip_rounded_rect(&mut self, rect: Rect, radius: f64) {
        CGContext::add_path(Some(&self.ctx), Some(&rounded_rect(cg_rect(rect), radius)));
        CGContext::clip(Some(&self.ctx));
    }

    /// Guarda el estado (recorte, sombra…) hasta el `restore` siguiente.
    pub fn save(&mut self) {
        CGContext::save_g_state(Some(&self.ctx));
    }

    pub fn restore(&mut self) {
        CGContext::restore_g_state(Some(&self.ctx));
    }

    pub fn set_interpolation(&mut self, quality: Interpolation) {
        let quality = match quality {
            Interpolation::Default => CGInterpolationQuality::Default,
            Interpolation::None => CGInterpolationQuality::None,
            Interpolation::Low => CGInterpolationQuality::Low,
            Interpolation::Medium => CGInterpolationQuality::Medium,
            Interpolation::High => CGInterpolationQuality::High,
        };
        CGContext::set_interpolation_quality(Some(&self.ctx), quality);
    }

    /// Sombra de lo que se dibuje después: desplazamiento, desenfoque y color sRGB.
    pub fn set_shadow(&mut self, (dx, dy): (f64, f64), blur: f64, [r, g, b, a]: [f64; 4]) {
        let color = CGColor::new_srgb(r, g, b, a);
        CGContext::set_shadow_with_color(Some(&self.ctx), CGSize::new(dx, dy), blur, Some(&color));
    }

    /// Dibuja `image` estirada a `rect`.
    pub fn draw_image(&mut self, image: &Image, rect: Rect) {
        CGContext::draw_image(Some(&self.ctx), cg_rect(rect), Some(&image.0));
    }

    /// Dibuja `text` con su caja empezando en `origin`, como CoreImage: sin
    /// suavizado de fuentes (que engorda los trazos sobre fondo transparente).
    pub fn draw_text(&mut self, text: &TextLayout, (x, y): (f64, f64)) {
        let ctx = &*self.ctx;
        CGContext::set_should_smooth_fonts(Some(ctx), false);
        CGContext::set_allows_font_smoothing(Some(ctx), false);
        let string = match &text.content {
            Content::AppKit(string) => string,
            Content::Line(line) => return line.draw(ctx, CGPoint::new(x, y)),
        };
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(ctx, false);
        let previous = NSGraphicsContext::currentContext();
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        let size = CGSize::new(text.extent.w.ceil(), text.extent.h.ceil());
        string.drawWithRect_options_context(
            CGRect::new(CGPoint::new(x, y), size),
            NSStringDrawingOptions::UsesLineFragmentOrigin,
            None,
        );
        NSGraphicsContext::setCurrentContext(previous.as_deref());
    }

    /// Lo dibujado, como imagen.
    pub fn into_image(self) -> Option<Image> {
        CGBitmapContextCreateImage(Some(&self.ctx)).map(Image)
    }
}

/// Imagen BGRA premultiplicada en sRGB, en memoria normal.
pub struct Bitmap {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Bitmap {
    /// La imagen que dibuje `paint`, sobre fondo transparente.
    pub fn draw(width: usize, height: usize, paint: impl FnOnce(&mut Painter)) -> Option<Self> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return None;
        }
        let mut painter = Painter::new(width, height, CanvasFormat::Bgra8)?;
        paint(&mut painter);
        let ctx = &painter.ctx;
        CGContext::flush(Some(ctx));
        let (base, stride) = (CGBitmapContextGetData(Some(ctx)).cast::<u8>(), CGBitmapContextGetBytesPerRow(Some(ctx)));
        let row = width * 4;
        if base.is_null() || stride < row {
            return None;
        }
        let mut data = Vec::with_capacity(row * height);
        for y in 0..height {
            // SAFETY: CoreGraphics reserva `stride` × alto bytes para el contexto, que
            // sigue vivo y en el que ya no dibuja nadie.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(base.add(y * stride), row) });
        }
        Some(Self { width, height, data })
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
    autoreleasepool(|_| {
        let space = CGColorSpace::new_device_rgb().ok_or("sin espacio de color")?;
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), false);
        // SAFETY: imagen, contexto, URL y espacio de color válidos; formato constante
        // del framework y opciones vacías.
        unsafe {
            let image = CIImage::imageWithCVPixelBuffer(&frame.0);
            let ctx = CIContext::new();
            ctx.writePNGRepresentationOfImage_toURL_format_colorSpace_options_error(
                &image,
                &url,
                kCIFormatRGBA8,
                &space,
                &NSDictionary::new(),
            )
            .map_err(|e| e.localizedDescription().to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{BufferPool, PixelFormat};
    use crate::types::ColorMatrix;

    #[test]
    fn every_design_resolves() {
        for design in [FontDesign::Default, FontDesign::Serif, FontDesign::Rounded, FontDesign::Monospaced] {
            for tabular_digits in [false, true] {
                let font = Font { design, weight: FontWeight::Bold, size: 24.0, tabular_digits };
                let text = autoreleasepool(|_| TextLayout::new("12:34", &TextFont::new(&font).unwrap(), 0xFFFFFF)).unwrap();
                assert!(text.extent().w > 0.0 && text.extent().h > 0.0, "{design:?}");
            }
            let font = Font::system(24.0, FontWeight::Regular).with_design(design);
            let line = TextLayout::line("12:34", &LineFont::new(&font).unwrap(), 0xFFFFFF).unwrap();
            assert!(line.is_line() && line.extent().w > 0.0, "{design:?}");
        }
    }

    #[test]
    fn text_card_rasterizes_to_its_size() {
        let font = TextFont::new(&Font::system(40.0, FontWeight::Emphasized)).unwrap();
        let text = TextLayout::new("Midulive", &font, 0xFFFFFF).unwrap();
        let (w, h) = (text.extent().w.ceil() as usize + 4, text.extent().h.ceil() as usize + 4);
        let mut painter = Painter::new(w, h, CanvasFormat::LinearF16).unwrap();
        painter.fill_rounded_rect(Rect::new(0.0, 0.0, w as f64, h as f64), 8.0, [0.0, 0.0, 0.0, 0.5]);
        painter.draw_text(&text, (2.0, 2.0));
        let image = painter.into_image().unwrap();
        assert_eq!(image.size(), (w, h));
        let pool = BufferPool::new(w as u32, h as u32, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        assert!(buffer.draw_image(&image));
        let buffer = buffer.into_shared();
        assert_eq!((buffer.width(), buffer.height(), buffer.pixel_format()), (w, h, Some(PixelFormat::Bgra8)));
        let bitmap = Bitmap::draw(w, h, |painter| painter.draw_text(&text, (0.0, 0.0))).unwrap();
        assert!(bitmap.row(0).is_some_and(|row| row.len() == w * 4) && bitmap.row(h).is_none());
    }
}
