//! Frames sin implementación: no hay buffers (los tipos no tienen valores) y
//! el pool nunca se crea, así que nada puede entrar en pánico.

pub use crate::types::{ColorMatrix, PixelFormat};

/// Buffer compartible entre hilos. Sin valores: este sistema no los produce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PixelBuffer {}

impl PixelBuffer {
    pub fn width(&self) -> usize {
        match *self {}
    }

    pub fn height(&self) -> usize {
        match *self {}
    }

    pub fn pixel_format(&self) -> Option<PixelFormat> {
        match *self {}
    }

    /// Código de formato del sistema, solo para diagnóstico.
    pub fn raw_format(&self) -> u32 {
        match *self {}
    }

    pub fn is_planar(&self) -> bool {
        match *self {}
    }

    pub fn is_bt601(&self) -> bool {
        match *self {}
    }

    pub fn is_p3(&self) -> bool {
        match *self {}
    }

    pub fn lock_read(&self) -> Option<ReadLock<'_>> {
        match *self {}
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

/// Memoria bloqueada para lectura. Sin valores.
pub enum ReadLock<'a> {
    #[doc(hidden)]
    _Never(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

impl ReadLock<'_> {
    pub fn plane(&self, _index: usize) -> Option<Plane<'_>> {
        match *self {
            ReadLock::_Never(never, _) => match never {},
        }
    }
}

/// Buffer único y escribible. Sin valores.
#[derive(Debug, PartialEq, Eq)]
pub enum PixelBufferMut {}

impl PixelBufferMut {
    pub fn width(&self) -> usize {
        match *self {}
    }

    pub fn height(&self) -> usize {
        match *self {}
    }

    pub fn lock(&mut self) -> Option<WriteLock<'_>> {
        match *self {}
    }

    pub fn draw_image(&mut self, _image: &super::draw::Image) -> bool {
        match *self {}
    }

    pub fn into_shared(self) -> PixelBuffer {
        match self {}
    }
}

/// Memoria bloqueada para escritura. Sin valores.
pub enum WriteLock<'a> {
    #[doc(hidden)]
    _Never(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

impl WriteLock<'_> {
    pub fn plane_mut(&mut self, _index: usize) -> Option<PlaneMut<'_>> {
        match *self {
            WriteLock::_Never(never, _) => match never {},
        }
    }
}

/// Pool de buffers: en este sistema nunca se crea.
pub struct BufferPool {
    pub width: u32,
    pub height: u32,
}

impl BufferPool {
    pub fn new(_width: u32, _height: u32, _format: PixelFormat, _matrix: ColorMatrix) -> Option<Self> {
        None
    }

    pub fn release_unused(&self) {}

    pub fn next(&self) -> Option<PixelBuffer> {
        None
    }

    pub fn next_mut(&self) -> Option<PixelBufferMut> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_is_never_created() {
        assert!(BufferPool::new(16, 16, PixelFormat::Bgra8, ColorMatrix::Bt709).is_none());
        assert!(BufferPool::new(0, 0, PixelFormat::Nv12Video, ColorMatrix::Bt601).is_none());
    }
}
