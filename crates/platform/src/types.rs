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

/// Códec de vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

/// Perfil de H.264 (HEVC siempre usa Main).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum H264Profile {
    Baseline,
    Main,
    High,
}

/// Control de bitrate del codificador de vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    /// Bitrate constante.
    Cbr,
    /// Bitrate medio con un límite duro por ventana de 1 s.
    Abr,
}

/// Qué codificador se exige.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwarePreference {
    /// Sólo el chip: si no puede, la sesión no se crea.
    Require,
    /// Sólo software.
    Software,
}

/// Lo que se pide a una sesión de codificación de vídeo.
#[derive(Clone, Debug)]
pub struct VideoSessionConfig {
    pub codec: Codec,
    /// Tamaño del vídeo codificado.
    pub width: u32,
    pub height: u32,
    /// Tamaño y formato de los frames que se enviarán (se escalan al de la sesión).
    pub input_size: (u32, u32),
    pub input_format: PixelFormat,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_interval_secs: u32,
    pub hardware: HardwarePreference,
    /// Sólo se usa con H.264.
    pub h264_profile: H264Profile,
    pub rate_control: RateControl,
    /// `true` en directo (baja latencia); `false` en grabación local.
    pub real_time: bool,
    /// Calidad constante (0.0..=1.0): sustituye al control de bitrate.
    pub quality: Option<f32>,
}

/// Una muestra de vídeo codificada.
#[derive(Clone, Debug)]
pub struct EncodedFrame {
    /// Datos en formato AVCC (longitudes de 4 bytes). Vacío si no hay datos.
    pub data: bytes::Bytes,
    pub keyframe: bool,
    pub pts_ms: i64,
    /// `None` si la muestra no trae tiempo de decodificación.
    pub dts_ms: Option<i64>,
    /// Registro de configuración del decodificador (avcC / hvcC), sólo en
    /// keyframes y si la muestra lo trae.
    pub config: Option<bytes::Bytes>,
}

/// Fallo de una sesión de codificación.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// No hay codificador en este sistema.
    Unsupported,
    /// La sesión ya no sirve (p. ej. el sistema reinició el Media Engine).
    SessionInvalid,
    /// El codificador por hardware falló.
    Malfunction,
    /// Otro código del sistema. `Os(0)` en la salida: el frame se descartó sin
    /// que la sesión falle.
    Os(i32),
}

impl EncodeError {
    /// Código del sistema (0 si no hay).
    pub fn code(self) -> i32 {
        match self {
            EncodeError::Unsupported => 0,
            EncodeError::SessionInvalid => -12903,
            EncodeError::Malfunction => -12911,
            EncodeError::Os(code) => code,
        }
    }
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::Unsupported => f.write_str("not supported on this platform"),
            other => write!(f, "{}", other.code()),
        }
    }
}

impl std::error::Error for EncodeError {}
