// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Capa de plataforma de Midulive: una API neutral con el backend de macOS
//! (`macos/`, sobre sus frameworks) y un stub (`stub/`) para el resto de sistemas.
//! `cfg(target_os)` elige el backend; la aplicación sólo ve la API neutral.
//!
//! Todo el código `unsafe` del proyecto vive en el backend de macOS: llamadas FFI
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
pub use backend::{capture, draw, encode, exec, frame, input, media, net, render, segment, system, web};

/// Nombre del codificador del sistema, para mensajes de la interfaz y registros.
pub fn encoder_api() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "VideoToolbox"
    }
    #[cfg(target_os = "windows")]
    {
        "Media Foundation"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "el codificador"
    }
}

/// Nombre de la API de audio del sistema, para mensajes y registros.
pub fn audio_api() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "AudioToolbox"
    }
    #[cfg(target_os = "windows")]
    {
        "Media Foundation"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "el sistema"
    }
}

/// ¿Hay codificador AAC en esta fase? En macOS lo aporta AudioToolbox; en
/// Windows y Linux Media Foundation todavía no lo implementa, así que se emite
/// y se graba sin audio mientras llega la fase 2.
pub fn audio_available() -> bool {
    cfg!(target_os = "macos")
}

/// Nombre de la API de composición del sistema, para diagnósticos.
pub fn render_api() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Metal"
    }
    #[cfg(target_os = "windows")]
    {
        "Direct3D 11"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "sin GPU"
    }
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as backend;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod stub;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use stub as backend;

// Se compila también en macOS para que corran los tests del stub.
#[cfg(all(test, target_os = "macos"))]
#[allow(dead_code, unused_imports)]
#[path = "stub/mod.rs"]
mod stub_on_host;

/// Los tipos del stub no pueden ser más permisivos que los de macOS en `Send`/`Sync`:
/// si no, código que compila en Windows no compilaría en macOS.
#[cfg(all(test, target_os = "macos"))]
mod auto_traits {
    use std::marker::PhantomData;

    trait Fallback {
        const SEND: bool = false;
        const SYNC: bool = false;
    }
    impl<T> Fallback for T {}
    struct Probe<T>(PhantomData<T>);
    // Las constantes inherentes ganan a las del trait cuando se cumple el límite
    // (si ningún tipo lo cumple, parecen sin uso).
    #[allow(dead_code)]
    impl<T: Send> Probe<T> {
        const SEND: bool = true;
    }
    #[allow(dead_code)]
    impl<T: Sync> Probe<T> {
        const SYNC: bool = true;
    }

    macro_rules! same_auto_traits {
        ($($name:ident: $real:ty, $stub:ty;)*) => {$(
            #[test]
            fn $name() {
                assert_eq!(Probe::<$real>::SEND, Probe::<$stub>::SEND, "Send");
                assert_eq!(Probe::<$real>::SYNC, Probe::<$stub>::SYNC, "Sync");
            }
        )*};
    }

    same_auto_traits! {
        main_thread: crate::macos::exec::MainThread, crate::stub_on_host::exec::MainThread;
        pending_render: crate::macos::render::PendingRender, crate::stub_on_host::render::PendingRender;
        gpu_image: crate::macos::render::GpuImage, crate::stub_on_host::render::GpuImage;
    }
}
