// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Frames de vídeo en memoria de la CPU.
//!
//! En Windows el motor compone y codifica sobre planos accesibles desde la CPU
//! (captura GDI, composición y Media Foundation por software en el primer
//! corte de la fase 1). El contrato es el mismo que el de macOS: un
//! [`PixelBuffer`] compartible entre hilos, bloqueable para leer o escribir y
//! con planos que se pueden recorrer por filas.

use std::fmt;
use std::sync::{Arc, Mutex};

pub use crate::types::{ColorMatrix, PixelFormat};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// Tamaño máximo de un frame (igual que el límite de textura habitual).
const MAX_SIDE: usize = 16384;

/// Buffer compartible entre hilos: memoria normal con un plano por componente.
#[derive(Clone)]
pub struct PixelBuffer(Arc<Storage>);

struct Storage {
    width: usize,
    height: usize,
    format: PixelFormat,
    matrix: ColorMatrix,
    /// Un `Vec` por plano: BGRA (1), NV12 (2: luma y croma intercalado) o gris (1).
    planes: Vec<Vec<u8>>,
    /// Bytes por fila de cada plano.
    strides: Vec<usize>,
    /// Textura GPU compartida (WGC): si hay una, la composición la usa directamente
    /// en lugar de subir los píxeles de la CPU. `None` para capturas GDI/DXGI y
    /// para frames que vienen de archivos o imágenes estáticas.
    gpu_texture: Option<ID3D11Texture2D>,
}

impl Storage {
    fn new(width: usize, height: usize, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
            return None;
        }
        let (strides, lengths): (Vec<usize>, Vec<usize>) = match format {
            PixelFormat::Bgra8 => {
                let stride = width.checked_mul(4)?;
                (vec![stride], vec![stride.checked_mul(height)?])
            }
            PixelFormat::Nv12Video | PixelFormat::Nv12Full => {
                // 4:2:0: la luma a resolución completa y el croma intercalado a
                // media altura; por eso el alto tiene que ser par.
                if !height.is_multiple_of(2) {
                    return None;
                }
                let chroma = height / 2;
                (vec![width, width], vec![width.checked_mul(height)?, width.checked_mul(chroma)?])
            }
            PixelFormat::OneComponent8 => (vec![width], vec![width.checked_mul(height)?]),
        };
        let planes = lengths.iter().map(|&len| vec![0u8; len]).collect();
        Some(Self { width, height, format, matrix, planes, strides, gpu_texture: None })
    }

}

/// `true` si el formato tiene luma y croma en planos separados.
fn is_planar_format(format: PixelFormat) -> bool {
    matches!(format, PixelFormat::Nv12Video | PixelFormat::Nv12Full)
}

/// Info de un plano: bytes por fila y altura.
fn plane_geometry(storage: &Storage, index: usize) -> Option<(&[u8], usize, usize, usize)> {
    let data = storage.planes.get(index)?;
    let stride = *storage.strides.get(index)?;
    let (width, height) = match (index, storage.format) {
        (0, _) => (storage.width, storage.height),
        (1, PixelFormat::Nv12Video | PixelFormat::Nv12Full) => (storage.width, storage.height / 2),
        _ => return None,
    };
    Some((data, stride, width, height))
}

impl fmt::Debug for PixelBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PixelBuffer")
            .field("width", &self.0.width)
            .field("height", &self.0.height)
            .field("format", &self.0.format)
            .field("matrix", &self.0.matrix)
            .finish_non_exhaustive()
    }
}

/// Dos `PixelBuffer` son iguales sólo si son el mismo buffer (`Arc`).
impl PartialEq for PixelBuffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PixelBuffer {}

fn fourcc(code: [u8; 4]) -> u32 {
    u32::from_le_bytes(code)
}

impl PixelBuffer {
    fn alloc(width: usize, height: usize, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        Some(Self(Arc::new(Storage::new(width, height, format, matrix)?)))
    }

    /// Buffer BGRA premultiplicado ya rasterizado (de WIC), tomando posesión de
    /// los píxeles: exactamente `width × height × 4` bytes, fila a fila.
    pub(crate) fn from_bgra(width: usize, height: usize, data: Vec<u8>, matrix: ColorMatrix) -> Option<Self> {
        let stride = width.checked_mul(4)?;
        let len = stride.checked_mul(height)?;
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) || data.len() != len {
            return None;
        }
        Some(Self(Arc::new(Storage {
            width,
            height,
            format: PixelFormat::Bgra8,
            matrix,
            planes: vec![data],
            strides: vec![stride],
            gpu_texture: None,
        })))
    }

    pub fn width(&self) -> usize {
        self.0.width
    }

    pub fn height(&self) -> usize {
        self.0.height
    }

    pub fn pixel_format(&self) -> Option<PixelFormat> {
        Some(self.0.format)
    }

    /// Código del formato con la misma convención que el resto de backends
    /// (cuatro caracteres, `420v`/`420f`/`BGRA`/`L008`), sólo para diagnóstico.
    pub fn raw_format(&self) -> u32 {
        match self.0.format {
            PixelFormat::Bgra8 => fourcc(*b"BGRA"),
            PixelFormat::Nv12Video => fourcc(*b"420v"),
            PixelFormat::Nv12Full => fourcc(*b"420f"),
            PixelFormat::OneComponent8 => fourcc(*b"L008"),
        }
    }

    pub fn is_planar(&self) -> bool {
        is_planar_format(self.0.format)
    }

    pub fn is_bt601(&self) -> bool {
        is_planar_format(self.0.format) && self.0.matrix == ColorMatrix::Bt601
    }

    /// Windows no marca Display P3 en sus frames: sRGB / Rec. 709 siempre.
    pub fn is_p3(&self) -> bool {
        false
    }

    /// Identidad del buffer (dirección del `Arc`). La composición la usa para
    /// reutilizar la textura de GPU de cada frame del pool.
    pub(crate) fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    /// Escribe un plano de un frame cedido en exclusiva por el pool. La
    /// composición lo publica justo después y el pool no entrega el mismo
    /// buffer dos veces, así que no hay otra lectura ni escritura a la vez;
    /// el `Arc` que conserva el pool no toca los planos.
    pub(crate) fn write_plane<R>(
        &self,
        index: usize,
        f: impl FnOnce(&mut [u8], usize) -> R,
    ) -> Option<R> {
        // SAFETY: ver el comentario anterior; `index` se valida antes de crear
        // la referencia y no se conserva más allá de la llamada.
        let storage = unsafe { &mut *(Arc::as_ptr(&self.0) as *mut Storage) };
        let stride = *storage.strides.get(index)?;
        let data = storage.planes.get_mut(index)?;
        Some(f(data, stride))
    }

    pub fn lock_read(&self) -> Option<ReadLock<'_>> {
        Some(ReadLock { buf: &self.0 })
    }

    /// El frame como BGRA de arriba abajo, si lo es.
    #[allow(dead_code)] // Lo usará la composición por GPU (siguiente paso de la fase 1).
    pub(crate) fn as_bgra(&self) -> Option<(&[u8], usize)> {
        match self.0.format {
            PixelFormat::Bgra8 => Some((&self.0.planes[0], self.0.strides[0])),
            _ => None,
        }
    }

    /// Textura GPU compartida (WGC), si hay una. La composición la usa
    /// directamente en lugar de subir los píxeles de la CPU.
    pub(crate) fn gpu_texture(&self) -> Option<&ID3D11Texture2D> {
        self.0.gpu_texture.as_ref()
    }

    /// Asigna una textura GPU compartida al frame. Los datos de CPU pueden
    /// quedarse vacíos: la composición usará la textura GPU directamente.
    pub(crate) fn set_gpu_texture(&mut self, texture: ID3D11Texture2D) {
        if let Some(storage) = Arc::get_mut(&mut self.0) {
            storage.gpu_texture = Some(texture);
        }
    }
}

/// Plano de un buffer bloqueado: `data` cubre `stride * height` bytes.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane<'_> {
    /// Los primeros `len` bytes de la fila `y` (menos si no caben).
    pub fn row(&self, y: usize, len: usize) -> &[u8] {
        let start = y.saturating_mul(self.stride).min(self.data.len());
        let end = start.saturating_add(len.min(self.stride)).min(self.data.len());
        &self.data[start..end]
    }
}

/// Plano de un buffer bloqueado para escribir.
pub struct PlaneMut<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

/// Memoria bloqueada para lectura.
pub struct ReadLock<'a> {
    buf: &'a Storage,
}

impl ReadLock<'_> {
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let (data, stride, width, height) = plane_geometry(self.buf, index)?;
        Some(Plane { data, stride, width, height })
    }
}

/// Buffer único y escribible.
pub struct PixelBufferMut(Arc<Storage>);

impl fmt::Debug for PixelBufferMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PixelBufferMut")
            .field("width", &self.0.width)
            .field("height", &self.0.height)
            .field("format", &self.0.format)
            .finish_non_exhaustive()
    }
}

impl PixelBufferMut {
    pub fn width(&self) -> usize {
        self.0.width
    }

    pub fn height(&self) -> usize {
        self.0.height
    }

    pub fn lock(&mut self) -> Option<WriteLock<'_>> {
        Some(WriteLock { storage: Arc::get_mut(&mut self.0)? })
    }

    /// Dibuja `image` cubriendo todo el buffer (BGRA premultiplicado en sRGB),
    /// copiando sus píxeles tal cual (sin mezclar con lo que hubiera, como el
    /// blend `Copy` de CoreGraphics). Sólo con buffers `Bgra8`.
    pub fn draw_image(&mut self, image: &super::draw::Image) -> bool {
        if self.0.format != PixelFormat::Bgra8 {
            return false;
        }
        let Some(mut lock) = self.lock() else { return false };
        let Some(plane) = lock.plane_mut(0) else { return false };
        image.blit(plane.data, plane.stride, plane.width, plane.height)
    }

    /// El buffer, ya escrito, para publicarlo.
    pub fn into_shared(self) -> PixelBuffer {
        PixelBuffer(self.0)
    }
}

/// Memoria bloqueada para escritura.
pub struct WriteLock<'a> {
    storage: &'a mut Storage,
}

impl WriteLock<'_> {
    pub fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
        let stride = *self.storage.strides.get(index)?;
        let (width, height) = match (index, self.storage.format) {
            (0, _) => (self.storage.width, self.storage.height),
            (1, PixelFormat::Nv12Video | PixelFormat::Nv12Full) => {
                (self.storage.width, self.storage.height / 2)
            }
            _ => return None,
        };
        let data = self.storage.planes.get_mut(index)?;
        Some(PlaneMut { data, stride, width, height })
    }
}

/// Reduce por media de área (caja) un plano BGRA de `src_w`×`src_h` (con
/// `src_stride` bytes por fila) a `dst_w`×`dst_h` dentro de `dst`, que tiene
/// `dst_stride` bytes por fila. Si los tamaños coinciden, copia tal cual.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scale_bgra(
    source: &[u8],
    src_stride: usize,
    src_w: usize,
    src_h: usize,
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    dst_stride: usize,
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    for y in 0..dst_h {
        let y0 = y * src_h / dst_h;
        let y1 = ((y + 1) * src_h / dst_h).max(y0 + 1).min(src_h);
        for x in 0..dst_w {
            let x0 = x * src_w / dst_w;
            let x1 = ((x + 1) * src_w / dst_w).max(x0 + 1).min(src_w);
            let mut sums = [0u32; 4];
            for sy in y0..y1 {
                let row = sy * src_stride;
                for sx in x0..x1 {
                    let px = row + sx * 4;
                    for (c, sum) in sums.iter_mut().enumerate() {
                        *sum += u32::from(source[px + c]);
                    }
                }
            }
            let count = ((x1 - x0) * (y1 - y0)).max(1) as u32;
            let out = y * dst_stride + x * 4;
            for (c, sum) in sums.iter().enumerate() {
                dst[out + c] = (sum / count) as u8;
            }
        }
    }
}

/// Pool de buffers: reutiliza los que la aplicación ya soltó. Mantiene una
/// referencia a cada buffer creado y entrega clones, así que mientras la app
/// tenga un frame en uso el pool no lo reescribe (crea otro si hace falta).
pub struct BufferPool {
    pub width: u32,
    pub height: u32,
    format: PixelFormat,
    matrix: ColorMatrix,
    free: Mutex<Vec<Arc<Storage>>>,
}

/// Tope de buffers ociosos que el pool conserva para reutilizar.
const MAX_POOLED: usize = 8;

impl BufferPool {
    pub fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        // Valida el tamaño una vez, con el mismo criterio que `Storage::new`.
        Storage::new(width as usize, height as usize, format, matrix)?;
        Some(Self { width, height, format, matrix, free: Mutex::new(Vec::new()) })
    }

    /// Devuelve la memoria de los buffers que nadie usa ya.
    pub fn release_unused(&self) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        // `strong_count == 1` significa que sólo los tiene el pool: se sueltan.
        free.retain(|buffer| Arc::strong_count(buffer) > 1);
    }

    pub fn next(&self) -> Option<PixelBuffer> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        // Un buffer con una sola referencia (la del pool) está libre.
        if let Some(buffer) = free.iter().find(|buffer| Arc::strong_count(buffer) == 1) {
            return Some(PixelBuffer(buffer.clone()));
        }
        let buffer = PixelBuffer::alloc(
            self.width as usize,
            self.height as usize,
            self.format,
            self.matrix,
        )?;
        if free.len() < MAX_POOLED {
            free.push(buffer.0.clone());
        }
        Some(buffer)
    }

    pub fn next_mut(&self) -> Option<PixelBufferMut> {
        Some(PixelBufferMut(PixelBuffer::alloc(
            self.width as usize,
            self.height as usize,
            self.format,
            self.matrix,
        )?
        .0))
    }
}

/// `ID3D11Texture2D` no es `Send` ni `Sync` en `windows-rs`, pero la textura
/// compartida de WGC se usa con sincronización externa: el hilo de captura la
/// llena con `CopyResource` y el hilo de composición la lee en el shader. El
/// dispositivo se creó en MTA (free-threaded), así que no hay affinidad de
/// hilo.
unsafe impl Send for Storage {}
unsafe impl Sync for Storage {}
unsafe impl Send for PixelBuffer {}
unsafe impl Sync for PixelBuffer {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_planes_and_rows() {
        let pool = BufferPool::new(4, 2, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        {
            let mut lock = buffer.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            assert_eq!((plane.stride, plane.width, plane.height), (16, 4, 2));
            for y in 0..2 {
                for x in 0..16 {
                    plane.data[y * 16 + x] = (y * 16 + x) as u8;
                }
            }
        }
        let buffer = buffer.into_shared();
        assert_eq!((buffer.width(), buffer.height()), (4, 2));
        assert_eq!(buffer.pixel_format(), Some(PixelFormat::Bgra8));
        assert!(!buffer.is_planar() && !buffer.is_bt601() && !buffer.is_p3());
        let lock = buffer.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        assert_eq!(plane.row(1, 4), &[16, 17, 18, 19]);
        assert_eq!(plane.row(9, 4), &[] as &[u8], "fuera del plano");
        assert!(lock.plane(1).is_none());
    }

    #[test]
    fn nv12_has_luma_and_interleaved_chroma() {
        let pool = BufferPool::new(6, 4, PixelFormat::Nv12Video, ColorMatrix::Bt601).unwrap();
        let buffer = pool.next().unwrap();
        assert!(buffer.is_planar() && buffer.is_bt601());
        assert_eq!(buffer.raw_format(), fourcc(*b"420v"));
        let lock = buffer.lock_read().unwrap();
        let y = lock.plane(0).unwrap();
        let uv = lock.plane(1).unwrap();
        assert_eq!((y.stride, y.height), (6, 4));
        assert_eq!((uv.stride, uv.height), (6, 2));
        assert_eq!(y.data.len(), 24);
        assert_eq!(uv.data.len(), 12);
    }

    #[test]
    fn odd_size_is_rejected_for_nv12() {
        assert!(BufferPool::new(3, 3, PixelFormat::Nv12Full, ColorMatrix::Bt709).is_none());
        assert!(BufferPool::new(3, 4, PixelFormat::Nv12Full, ColorMatrix::Bt709).is_some());
        assert!(BufferPool::new(0, 4, PixelFormat::Bgra8, ColorMatrix::Bt709).is_none());
        assert!(BufferPool::new(MAX_SIDE as u32 + 1, 4, PixelFormat::Bgra8, ColorMatrix::Bt709).is_none());
    }

    #[test]
    fn pool_reuses_released_buffers() {
        let pool = BufferPool::new(2, 2, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let first = pool.next().unwrap();
        let same = pool.next().unwrap();
        // El primero sigue en uso: el pool no lo entrega otra vez.
        assert_ne!(first, same);
        let address = Arc::as_ptr(&first.0) as usize;
        drop(first);
        let reused = pool.next().unwrap();
        assert_eq!(Arc::as_ptr(&reused.0) as usize, address, "el buffer que quedó libre se reutiliza");
        drop(same);
        drop(reused);
        pool.release_unused();
    }

    #[test]
    fn release_unused_frees_idle_memory() {
        let pool = BufferPool::new(2, 2, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let buffer = pool.next().unwrap();
        let weak = Arc::downgrade(&buffer.0);
        drop(buffer);
        pool.release_unused();
        assert!(weak.upgrade().is_none(), "la memoria ociosa se devuelve");
    }

    #[test]
    fn buffers_compare_by_identity() {
        let pool = BufferPool::new(2, 2, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let a = pool.next().unwrap();
        assert_eq!(a.clone(), a);
        assert_ne!(a, pool.next().unwrap());
    }
}
