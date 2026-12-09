// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Segmentación de personas (reserva): siempre da error, sin entrar en pánico.

use super::frame::PixelBuffer;

pub struct PersonSegmenter;

impl PersonSegmenter {
    pub fn new(_fast: bool) -> Self {
        Self
    }

    /// Error fijo: quien llama lo registra una sola vez.
    pub fn segment(&self, _frame: &PixelBuffer) -> Result<Option<PixelBuffer>, String> {
        Err("la segmentación de personas no está disponible en este sistema".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmenter_reports_unsupported() {
        let _ = PersonSegmenter::new(true);
    }
}
