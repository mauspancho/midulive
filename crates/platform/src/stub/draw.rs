// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Dibujo (reserva): no hay fuentes, textos, imágenes ni lienzos (los tipos no
//! tienen valores), así que nada se dibuja ni puede entrar en pánico.

use super::frame::PixelBuffer;
use crate::Unsupported;

pub use crate::types::{CanvasFormat, Font, FontDesign, FontWeight, Interpolation, Rect};

/// Fuente para `TextLayout::new`. Sin valores.
pub enum TextFont {}

impl TextFont {
    pub fn new(_font: &Font) -> Option<Self> {
        None
    }

    pub fn name(&self) -> String {
        match *self {}
    }
}

/// Fuente para `TextLayout::line`. Sin valores.
pub enum LineFont {}

impl LineFont {
    pub fn new(_font: &Font) -> Option<Self> {
        None
    }
}

/// Texto con su caja. Sin valores.
pub enum TextLayout {}

impl TextLayout {
    pub fn new(_text: &str, font: &TextFont, _rgb: u32) -> Option<Self> {
        match *font {}
    }

    pub fn line(_text: &str, font: &LineFont, _rgb: u32) -> Option<Self> {
        match *font {}
    }

    pub fn extent(&self) -> Rect {
        match *self {}
    }

    pub fn is_line(&self) -> bool {
        match *self {}
    }
}

/// Imagen. Sin valores: este sistema no las descodifica.
#[derive(Clone)]
pub enum Image {}

impl Image {
    pub fn decode(_bytes: &[u8]) -> Option<Self> {
        None
    }

    pub fn size(&self) -> (usize, usize) {
        match *self {}
    }
}

/// Lienzo. Sin valores: `new` siempre falla.
pub enum Painter {}

impl Painter {
    pub fn new(_width: usize, _height: usize, _format: CanvasFormat) -> Option<Self> {
        None
    }

    pub fn fill_rounded_rect(&mut self, _rect: Rect, _radius: f64, _rgba: [f64; 4]) {
        match *self {}
    }

    pub fn clip_rounded_rect(&mut self, _rect: Rect, _radius: f64) {
        match *self {}
    }

    pub fn save(&mut self) {
        match *self {}
    }

    pub fn restore(&mut self) {
        match *self {}
    }

    pub fn set_interpolation(&mut self, _quality: Interpolation) {
        match *self {}
    }

    pub fn set_shadow(&mut self, _offset: (f64, f64), _blur: f64, _rgba: [f64; 4]) {
        match *self {}
    }

    pub fn draw_image(&mut self, image: &Image, _rect: Rect) {
        match *image {}
    }

    pub fn draw_text(&mut self, text: &TextLayout, _origin: (f64, f64)) {
        match *text {}
    }

    pub fn into_image(self) -> Option<Image> {
        match self {}
    }
}

/// Imagen en memoria normal. Sin valores: `draw` siempre falla.
pub enum Bitmap {}

impl Bitmap {
    pub fn draw(_width: usize, _height: usize, _paint: impl FnOnce(&mut Painter)) -> Option<Self> {
        None
    }

    pub fn width(&self) -> usize {
        match *self {}
    }

    pub fn height(&self) -> usize {
        match *self {}
    }

    pub fn row(&self, _y: usize) -> Option<&[u8]> {
        match *self {}
    }
}

pub fn write_png(_frame: &PixelBuffer, _path: &str) -> Result<(), String> {
    Err(Unsupported.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_drawn() {
        let font = Font::system(24.0, FontWeight::Bold);
        assert!(TextFont::new(&font).is_none() && LineFont::new(&font).is_none());
        assert!(Image::decode(b"\x89PNG").is_none());
        assert!(Painter::new(16, 16, CanvasFormat::Bgra8).is_none());
        assert!(Bitmap::draw(16, 16, |_| {}).is_none());
    }
}
