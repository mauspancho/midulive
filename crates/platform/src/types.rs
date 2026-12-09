// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Tipos neutrales compartidos por todos los backends.

use std::fmt;

/// La operación no está disponible en este sistema operativo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsupported;

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not supported on this platform")
    }
}

impl std::error::Error for Unsupported {}

/// Formato de píxeles de un frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// BGRA de 8 bits por canal.
    Bgra8,
    /// NV12 (4:2:0 biplanar) de rango de vídeo.
    Nv12Video,
    /// NV12 (4:2:0 biplanar) de rango completo.
    Nv12Full,
    /// Un solo canal de 8 bits (máscara de segmentación).
    OneComponent8,
}

/// Matriz de color que declara un buffer YCbCr.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
}

/// Clase de calidad de servicio (QoS) de un hilo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadQos {
    /// Plazos de cada frame o bloque de audio: núcleos de rendimiento y
    /// temporizadores sin holgura (un `sleep` despierta a su hora).
    UserInteractive,
    /// Trabajo que alguien espera (decodificar vídeo, enviar a la red).
    UserInitiated,
    /// Trabajo de fondo sin plazo estricto.
    Utility,
    /// Trabajo que puede esperar sin que nadie lo note.
    Background,
}

/// Estado térmico del sistema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    #[default]
    Nominal,
    Fair,
    Serious,
    Critical,
}

/// Datos del equipo que la app comunica al servicio de Twitch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HardwareInfo {
    /// Nombre del procesador (vacío si no se conoce).
    pub model: String,
    /// Núcleos físicos.
    pub cpu_cores: u32,
    /// Núcleos lógicos.
    pub logical_cores: u32,
    /// Memoria física total, en bytes.
    pub memory_bytes: u64,
    /// Memoria libre, en bytes.
    pub memory_free_bytes: u64,
}

/// Pantalla conectada.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub id: u32,
    /// UUID estable entre reconexiones (vacío si no lo tiene).
    pub uuid: String,
    /// Tamaño en píxeles del modo actual.
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
}
