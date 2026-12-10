// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Render en la GPU: todavía sin compositor.
//!
//! `Gpu::prepare` devuelve `None` (la interfaz muestra «vista previa no
//! disponible») y `Renderer` no tiene valores. `GpuImage`, en cambio, sí puede
//! envolver un frame real: la app lo construye a partir de una captura y el
//! tipo neutral no puede ser vacío como el del stub.

use super::frame::PixelBuffer;
use std::marker::PhantomData;

pub use crate::types::{QuadUniforms, TargetFormat};

/// Dispositivo de la composición. Sin valores: la composición por GPU llega en
/// el siguiente paso de la fase 1 (Direct3D 11).
#[derive(Clone)]
pub enum Gpu {}

impl Gpu {
    pub fn prepare() -> Option<Self> {
        None
    }

    pub fn name(&self) -> String {
        match *self {}
    }

    pub fn registry_id(&self) -> u64 {
        match *self {}
    }
}

/// Imagen estática en la GPU. Como en macOS, no es `Send` ni `Sync`.
pub struct GpuImage {
    buffer: PixelBuffer,
    _not_send: PhantomData<*const ()>,
}

impl GpuImage {
    pub fn new(buffer: PixelBuffer) -> Self {
        Self { buffer, _not_send: PhantomData }
    }

    pub fn buffer(&self) -> &PixelBuffer {
        &self.buffer
    }

    pub fn bytes(&self) -> u64 {
        let (width, height) = (self.buffer.width() as u64, self.buffer.height() as u64);
        width.saturating_mul(height).saturating_mul(4)
    }

    /// Sin GPU todavía: la imagen vive en memoria y se subiría al dibujar.
    pub fn uploaded(&self) -> bool {
        false
    }
}

/// Planos de un destino ya dibujado. Sin valores.
#[derive(Clone)]
pub enum TargetPlanes {}

/// De dónde sale el color de un quad.
pub enum QuadSource<'a> {
    None,
    Bgra(&'a PixelBuffer),
    Nv12(&'a PixelBuffer),
    Image(&'a GpuImage),
    Rendered(&'a TargetPlanes),
}

/// Un quad listo para dibujar.
pub struct DrawQuad<'a> {
    pub uniforms: QuadUniforms,
    pub source: QuadSource<'a>,
    pub mask: Option<&'a PixelBuffer>,
}

/// Envío a la GPU en preparación. Sin valores.
pub enum Batch {}

/// Envío pendiente. Sin valores.
/// Como en macOS, no es `Send` ni `Sync`.
pub enum PendingRender {
    #[allow(dead_code)]
    Never(std::convert::Infallible, PhantomData<*const ()>),
}

/// Estado de render de un lienzo. Sin valores.
pub enum Renderer {}

impl Renderer {
    pub fn new(gpu: &Gpu) -> Self {
        match *gpu {}
    }

    pub fn gpu(&self) -> &Gpu {
        match *self {}
    }

    pub fn begin(&self) -> Option<Batch> {
        match *self {}
    }

    pub fn draw(
        &mut self,
        _batch: &Batch,
        _quads: &[DrawQuad],
        _target: &PixelBuffer,
        _format: TargetFormat,
        _clear: [f64; 3],
        _sampled: bool,
    ) -> Option<TargetPlanes> {
        match *self {}
    }

    pub fn commit(&mut self, batch: Batch, _output: PixelBuffer, _preview: Option<PixelBuffer>) -> PendingRender {
        match batch {}
    }

    pub fn cancel(&mut self, batch: Batch) {
        match batch {}
    }

    pub fn complete(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let PendingRender::Never(never, _) = pending;
        match never {}
    }

    pub fn release_unused(&mut self) {
        match *self {}
    }
}

pub fn load_image(_path: &str) -> Option<PixelBuffer> {
    None
}

pub fn image_size(_path: &str) -> Option<(f32, f32)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::frame::{BufferPool, ColorMatrix, PixelFormat};

    #[test]
    fn nothing_renders_yet() {
        assert!(Gpu::prepare().is_none());
        assert!(load_image("logo.png").is_none());
        assert!(image_size("logo.png").is_none());
    }

    #[test]
    fn gpu_image_wraps_real_frames() {
        let pool = BufferPool::new(8, 4, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let image = GpuImage::new(pool.next().unwrap());
        assert_eq!(image.buffer().pixel_format(), Some(PixelFormat::Bgra8));
        assert!(!image.uploaded());
        assert_eq!(image.bytes(), 8 * 4 * 4);
    }
}
