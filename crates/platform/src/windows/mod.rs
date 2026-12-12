// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Backend de Windows: Win32, Direct3D 11 y Media Foundation detrás de las
//! mismas APIs seguras que el backend de macOS.
//!
//! Lo que todavía no tiene implementación propia reutiliza el stub neutral
//! (`#[path]` a `stub/`): el contrato es el mismo, así que la aplicación no
//! nota la diferencia salvo por la funcionalidad que falta.

pub mod capture;
pub mod encode;
pub mod frame;
pub mod media;
pub mod render;
pub mod system;

mod audio;
mod camera;
mod com;
mod imaging;
mod mf;

#[path = "../stub/draw.rs"]
pub mod draw;
#[path = "../stub/exec.rs"]
pub mod exec;
#[path = "../stub/input.rs"]
pub mod input;
#[path = "../stub/net.rs"]
pub mod net;
#[path = "../stub/segment.rs"]
pub mod segment;
#[path = "../stub/web.rs"]
pub mod web;
