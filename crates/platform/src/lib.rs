// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Capa segura sobre los frameworks de macOS que usa Midulive.
//!
//! Todo el código `unsafe` del proyecto vive en este crate: llamadas FFI
//! (VideoToolbox, AudioToolbox, CoreMedia, IOKit, libc), métodos de
//! Objective-C que `objc2` todavía marca como `unsafe` (no auditados),
//! delegados (`define_class!`) y el acceso a la memoria de los `CVPixelBuffer`.
//!
//! Cada función pública es segura con cualquier argumento: los requisitos de
//! cada llamada se comprueban o se garantizan aquí, y cada bloque `unsafe`
//! explica por qué es correcto. La aplicación (`midulive`) declara
//! `#![forbid(unsafe_code)]` y sólo usa estas APIs.

#![deny(unsafe_op_in_unsafe_fn)]

mod types;
pub use types::{MediaError, Unsupported, VideoGeometry};
pub use backend::{capture, encode, exec, frame, media, segment, system, web};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(target_os = "macos"))]
mod stub;
#[cfg(not(target_os = "macos"))]
use stub as backend;

// Se compila también en macOS para que corran los tests del stub.
#[cfg(all(test, target_os = "macos"))]
#[allow(dead_code)]
#[path = "stub/mod.rs"]
mod stub_on_host;

// Rutas actuales que usa la app; las tareas siguientes las sustituyen por
// módulos neutrales.
#[cfg(target_os = "macos")]
pub use backend::{
    cf, cg, ci, consts, input, metal, text,
};
