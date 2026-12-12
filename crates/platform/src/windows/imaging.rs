// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Imágenes de archivo con WIC (Windows Imaging Component).
//!
//! Lo mismo que CoreImage hace en macOS: abrir el archivo con los códecs que
//! tenga el sistema (PNG, JPEG, GIF, BMP, TIFF y los instalados, p. ej. WebP)
//! y entregar píxeles BGRA premultiplicados en sRGB, el formato que sube
//! `GpuImage::new` tal cual. Toda la función es lenta (decenas de ms): se llama
//! fuera del hilo de composición.

use windows::core::{IUnknown, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};

use super::com::com_init;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Fábrica de WIC. El objeto es libre de hilos, pero COM se inicializa en el
/// hilo llamante, como en el resto de la capa.
pub(crate) fn factory() -> Result<IWICImagingFactory, i32> {
    // SAFETY: COM inicializado en este hilo; el CLSID es el documentado.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
        .map_err(|e| e.code().0)
}

/// Imagen ya convertida a BGRA premultiplicado.
pub(crate) struct Decoded {
    pub width: usize,
    pub height: usize,
    /// `width × height × 4` bytes, fila a fila.
    pub pixels: Vec<u8>,
}

/// Primer frame decodificable del archivo (si el códec existe).
fn open_frame(path: &str, factory: &IWICImagingFactory) -> Option<IWICBitmapFrameDecode> {
    if path.is_empty() || !std::path::Path::new(path).is_file() {
        return None;
    }
    let wide = wide(path);
    // SAFETY: cadena terminada en cero y fábrica válida; sólo lectura.
    let decoder =
        unsafe { factory.CreateDecoderFromFilename(PCWSTR(wide.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand) }
            .ok()?;
    // SAFETY: decodificador válido; el frame 0 es el que dibuja el sistema.
    let frame = unsafe { decoder.GetFrame(0) }.ok()?;
    Some(frame)
}

/// Tamaño en píxeles de una imagen en disco.
pub(crate) fn size_file(path: &str) -> Option<(usize, usize)> {
    let Ok(_guard) = com_init() else { return None };
    let factory = factory().ok()?;
    let frame = open_frame(path, &factory)?;
    let (mut width, mut height) = (0u32, 0u32);
    // SAFETY: frame válido; punteros de salida locales.
    unsafe { frame.GetSize(&mut width, &mut height) }.ok()?;
    let (width, height) = (width as usize, height as usize);
    (width > 0 && height > 0 && width <= 16384 && height <= 16384).then_some((width, height))
}

/// Convierte el frame del códec a BGRA premultiplicado, el formato del
/// compositor: con alfa opaca son los valores originales, con transparencia ya
/// escalados.
fn decode_frame(factory: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> Option<Decoded> {
    // SAFETY: fábrica válida.
    let converter = unsafe { factory.CreateFormatConverter() }.ok()?;
    // SAFETY: origen válido, GUID de formato constante y sin paleta (opcional).
    unsafe {
        converter.Initialize(frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
    }
    .ok()?;
    let (mut width, mut height) = (0u32, 0u32);
    // SAFETY: conversor válido; punteros de salida locales.
    unsafe { converter.GetSize(&mut width, &mut height) }.ok()?;
    let (width, height) = (width as usize, height as usize);
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    let stride = width.checked_mul(4)?;
    let mut pixels = vec![0u8; stride.checked_mul(height)?];
    // SAFETY: buffer del tamaño exacto para `width` píxeles con el stride
    // pedido; WIC escribe sólo ahí y el `Vec` sigue vivo hasta el final.
    unsafe { converter.CopyPixels(std::ptr::null(), stride as u32, &mut pixels) }.ok()?;
    Some(Decoded { width, height, pixels })
}

/// Píxeles BGRA premultiplicados de la imagen en disco.
pub(crate) fn decode_file(path: &str) -> Option<Decoded> {
    let Ok(_guard) = com_init() else { return None };
    let factory = factory().ok()?;
    let frame = open_frame(path, &factory)?;
    decode_frame(&factory, &frame)
}

/// Píxeles BGRA premultiplicados de la imagen en memoria (PNG, JPEG, WebP…).
pub(crate) fn decode_bytes(bytes: &[u8]) -> Option<Decoded> {
    if bytes.is_empty() {
        return None;
    }
    let Ok(_guard) = com_init() else { return None };
    let factory = factory().ok()?;
    // SAFETY: fábrica válida; el stream copia los bytes al crearlo.
    let stream = unsafe { factory.CreateStream() }.ok()?;
    // SAFETY: `bytes` vive durante la llamada.
    unsafe { stream.InitializeFromMemory(bytes) }.ok()?;
    // SAFETY: stream válido y sin proveedor (puntero nulo permitido).
    let decoder = unsafe { factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand) }.ok()?;
    // SAFETY: decodificador válido; el frame 0 es el que dibuja el sistema.
    let frame = unsafe { decoder.GetFrame(0) }.ok()?;
    decode_frame(&factory, &frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::Graphics::Imaging::{
        GUID_ContainerFormatJpeg, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICBitmapEncoder,
        IWICBitmapFrameEncode, IWICStream, WICBitmapEncoderNoCache,
    };

    /// Escribe un PNG o JPEG de 2×2 (rojo opaco) en `path` con el propio WIC:
    /// prueba real de los códecs que el sistema trae de fábrica.
    fn write_test_image(path: &str, jpeg: bool) {
        let factory = factory().expect("fábrica WIC");
        let stream: IWICStream = unsafe { factory.CreateStream() }.expect("stream WIC");
        let wide = wide(path);
        // SAFETY: cadena terminada en cero; escritura sobre el archivo del test.
        unsafe { stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0) }.expect("abrir stream");
        // SAFETY: fábrica y GUID de contenedor constantes; sin proveedor (nulo).
        let encoder: IWICBitmapEncoder = unsafe {
            factory.CreateEncoder(if jpeg { &GUID_ContainerFormatJpeg } else { &GUID_ContainerFormatPng }, std::ptr::null())
        }
        .expect("encoder");
        // SAFETY: stream válido; sin caché, el commit escribe y cierra.
        unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }.expect("inicializar encoder");
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut props = None;
        // SAFETY: punteros de salida locales válidos.
        unsafe { encoder.CreateNewFrame(&mut frame, &mut props) }.expect("nuevo frame");
        let frame = frame.expect("frame");
        // SAFETY: sin opciones de códec (opcional).
        unsafe { frame.Initialize(None::<&windows::Win32::System::Com::StructuredStorage::IPropertyBag2>) }
            .expect("inicializar frame");
        // BGRA opaco: 2 filas de 2 píxeles rojos.
        let pixels: Vec<u8> = (0..4).flat_map(|_| [0u8, 0, 255, 255]).collect();
        let bitmap: IWICBitmap =
            unsafe { factory.CreateBitmapFromMemory(2, 2, &GUID_WICPixelFormat32bppBGRA, 8, &pixels) }.expect("bitmap");
        // SAFETY: bitmap válido y sin recorte (puntero nulo permitido).
        unsafe { frame.WriteSource(&bitmap, std::ptr::null()) }.expect("escribir píxeles");
        // SAFETY: encoder y frame válidos.
        unsafe {
            let _ = frame.Commit();
            let _ = encoder.Commit();
        }
        // Al soltar el stream se cierra el archivo.
        drop(frame);
        drop(encoder);
        drop(stream);
    }

    fn temp_path(name: &str) -> String {
        let path = std::env::temp_dir().join(format!("midulive-wic-{}-{name}", std::process::id()));
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn decodes_png_roundtrip() {
        let path = temp_path("test.png");
        write_test_image(&path, false);
        assert_eq!(size_file(&path), Some((2, 2)));
        let decoded = decode_file(&path).expect("PNG decodificado");
        let _ = std::fs::remove_file(&path);
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.pixels.len(), 2 * 2 * 4);
        // Rojo opaco: BGRA premultiplicado = [0, 0, 255, 255].
        assert!(decoded.pixels.as_chunks::<4>().0.iter().all(|bgra| *bgra == [0, 0, 255, 255]));
    }

    #[test]
    fn decodes_jpeg_roundtrip() {
        let path = temp_path("test.jpg");
        write_test_image(&path, true);
        assert_eq!(size_file(&path), Some((2, 2)));
        let decoded = decode_file(&path).expect("JPEG decodificado");
        let _ = std::fs::remove_file(&path);
        assert_eq!((decoded.width, decoded.height), (2, 2));
        // JPEG con DCT: rojo con pequeña pérdida. El canal azul y el verde
        // quedan cerca de cero y el rojo cerca de 255.
        for bgra in decoded.pixels.as_chunks::<4>().0 {
            assert!(bgra[2] > 200, "canal rojo {}", bgra[2]);
            assert!(bgra[0] < 60 && bgra[1] < 60, "canales B {} G {}", bgra[0], bgra[1]);
            assert_eq!(bgra[3], 255, "alfa opaco");
        }
    }

    #[test]
    fn rejects_missing_and_garbage() {
        assert!(size_file("").is_none());
        assert!(decode_file("").is_none());
        assert!(size_file("C:\\no-existe-midulive.png").is_none());
        assert!(decode_file("C:\\no-existe-midulive.png").is_none());
        let path = temp_path("garbage.png");
        std::fs::write(&path, b"no es una imagen").unwrap();
        assert!(size_file(&path).is_none());
        assert!(decode_file(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }
}
