// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Backend de Windows: Win32 y, más adelante en la fase 1, Direct3D y Media
//! Foundation detrás de las mismas APIs seguras que el backend de macOS.
//!
//! Lo que todavía no tiene implementación propia reutiliza el stub neutral
//! (`#[path]` a `stub/`): el contrato es el mismo, así que la aplicación no
//! nota la diferencia salvo por la funcionalidad que falta.

pub mod capture;
pub mod frame;
pub mod render;
pub mod system;

#[path = "../stub/draw.rs"]
pub mod draw;
#[path = "../stub/encode.rs"]
pub mod encode;
#[path = "../stub/exec.rs"]
pub mod exec;
#[path = "../stub/input.rs"]
pub mod input;
#[path = "../stub/media.rs"]
pub mod media;
#[path = "../stub/net.rs"]
pub mod net;
#[path = "../stub/segment.rs"]
pub mod segment;
#[path = "../stub/web.rs"]
pub mod web;
