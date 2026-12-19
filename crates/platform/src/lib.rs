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

#[cfg(target_os = "macos")]
pub mod aac;
#[cfg(target_os = "macos")]
pub mod av;
#[cfg(target_os = "macos")]
pub mod capture;
#[cfg(target_os = "macos")]
pub mod cf;
#[cfg(target_os = "macos")]
pub mod cg;
#[cfg(target_os = "macos")]
pub mod ci;
#[cfg(target_os = "macos")]
pub mod cm;
#[cfg(target_os = "macos")]
pub mod consts;
#[cfg(target_os = "macos")]
pub mod cv;
#[cfg(target_os = "macos")]
pub mod fs;
#[cfg(target_os = "macos")]
pub mod input;
#[cfg(target_os = "macos")]
pub mod iokit;
#[cfg(target_os = "macos")]
pub mod metal;
#[cfg(target_os = "macos")]
pub mod process;
#[cfg(target_os = "macos")]
pub mod text;
#[cfg(target_os = "macos")]
pub mod vision;
#[cfg(target_os = "macos")]
pub mod vt;
#[cfg(target_os = "macos")]
pub mod web;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(target_os = "macos")]
pub(crate) fn from_system_or<R>(default: R, f: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| objc2::rc::autoreleasepool(|_| f()))) {
        Ok(value) => value,
        Err(_) => default,
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn from_system(f: impl FnOnce()) {
    from_system_or((), f);
}

/// Ejecuta un callback del sistema (con `from_system`) marcando el hilo en
/// `depth` mientras dura. Quien suelte una sesión desde su propio callback lo
/// sabe así y no espera a la cola en la que está (ver `outside_callback`).
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn deliver(depth: &'static std::thread::LocalKey<std::cell::Cell<u32>>, f: impl FnOnce()) {
    /// Desmarca el hilo también si `f` entra en pánico.
    struct Guard(&'static std::thread::LocalKey<std::cell::Cell<u32>>);

    impl Drop for Guard {
        #[inline]
        fn drop(&mut self) {
            self.0.with(|n| n.set(n.get().saturating_sub(1)));
        }
    }

    depth.with(|n| n.set(n.get() + 1));
    let _guard = Guard(depth);
    from_system(f);
}

/// Ejecuta `teardown` aquí o, si el hilo está dentro de un callback marcado en
/// `depth`, en un hilo `name` aparte: esperar a la cola desde ella la bloquearía.
#[cfg(target_os = "macos")]
pub(crate) fn outside_callback(depth: &'static std::thread::LocalKey<std::cell::Cell<u32>>, name: &str, teardown: impl FnOnce() + Send + 'static) {
    if depth.with(std::cell::Cell::get) == 0 {
        teardown();
    } else {
        crate::process::spawn_detached(name, teardown);
    }
}
