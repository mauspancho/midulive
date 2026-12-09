// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Página web (reserva): no se puede abrir, así que no hay valores.

use super::exec::MainThread;
use super::frame::{BufferPool, PixelBuffer};
use crate::Unsupported;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Instantánea de la página. Sin valores: este sistema no las produce.
pub enum Snapshot {}

impl Snapshot {
    pub fn render_into(&self, _pool: &BufferPool) -> Option<PixelBuffer> {
        match *self {}
    }
}

/// Página web. Sin valores: `open` siempre falla.
pub enum WebPage {}

impl WebPage {
    pub fn open(
        _main: MainThread,
        _size: (f64, f64),
        _user_script: Option<&str>,
        _on_snapshot: impl Fn(Option<Snapshot>) + 'static,
    ) -> Result<Self, Unsupported> {
        Err(Unsupported)
    }

    pub fn terminated_flag(&self) -> Arc<AtomicBool> {
        match *self {}
    }

    pub fn load(&self, _url: &str) -> bool {
        match *self {}
    }

    pub fn set_awake(&self, _awake: bool) {
        match *self {}
    }

    pub fn snapshot(&self) {
        match *self {}
    }

    pub fn close(self) {
        match self {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_is_unsupported() {
        let main = MainThread(std::marker::PhantomData);
        assert!(matches!(
            WebPage::open(main, (16.0, 16.0), None, |_| {}),
            Err(Unsupported)
        ));
    }
}
