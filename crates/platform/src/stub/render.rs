// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Render en la GPU (reserva): `Gpu::prepare` devuelve `None` y los demás tipos
//! no tienen valores, así que nada se dibuja ni puede entrar en pánico.

use super::frame::PixelBuffer;

pub use crate::types::{QuadUniforms, TargetFormat};

/// Dispositivo de la composición. Sin valores.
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

/// Imagen estática en la GPU. Sin valores.
pub enum GpuImage {}

impl GpuImage {
    pub fn new(buffer: PixelBuffer) -> Self {
        match buffer {}
    }

    pub fn buffer(&self) -> &PixelBuffer {
        match *self {}
    }

    pub fn bytes(&self) -> u64 {
        match *self {}
    }

    pub fn uploaded(&self) -> bool {
        match *self {}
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
pub enum PendingRender {}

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
        match pending {}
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

    #[test]
    fn nothing_renders() {
        assert!(Gpu::prepare().is_none());
        assert!(load_image("logo.png").is_none());
        assert!(image_size("logo.png").is_none());
    }
}
