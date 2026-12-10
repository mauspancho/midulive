// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Tipos neutrales compartidos por todos los backends.

use crate::frame::PixelBuffer;
use std::fmt;
use std::time::Instant;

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

// ---------- Captura ----------

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    /// Vacío si el sistema no lo da.
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

/// Pantalla capturable.
#[derive(Clone, Debug, PartialEq)]
pub struct ShareDisplay {
    pub id: u32,
    pub width: u32,
    pub height: u32,
}

/// Ventana capturable, con lo necesario para filtrarla.
#[derive(Clone, Debug, PartialEq)]
pub struct ShareWindow {
    pub id: u32,
    pub title: String,
    /// Nombre y PID de la aplicación (si se conoce).
    pub app: Option<(String, i32)>,
    pub layer: isize,
    pub width: f64,
    pub height: f64,
}

/// Qué capturar.
#[derive(Clone, Debug)]
pub enum StreamTarget {
    Display { id: u32, cursor: bool },
    Window(u32),
    /// Sólo audio del sistema (vídeo mínimo descartado).
    SystemAudio,
}

/// Intervalo entre frames como fracción exacta: `value / timescale` segundos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInterval {
    pub value: i64,
    pub timescale: i32,
}

/// Ajustes de una captura de pantalla.
#[derive(Clone, Copy, Debug)]
pub struct StreamOptions {
    /// Tamaño del lienzo: la captura nunca es mayor.
    pub canvas: (f64, f64),
    /// Intervalo mínimo entre frames.
    pub interval: FrameInterval,
    /// Frames por segundo cuando se usan los frames (el intervalo puede ser
    /// más lento al crearla y acelerarse después con `set_frame_interval`).
    pub max_fps: u32,
    pub pixel_format: PixelFormat,
    /// Con audio: frecuencia de muestreo (estéreo).
    pub audio_rate: Option<u32>,
    /// Sólo la pantalla pedida: sin ella no se captura otra (al reabrir una
    /// captura en directo, cambiar de pantalla podría enseñar otra cosa).
    pub exact_display: bool,
    /// En capturas de pantalla y del audio del sistema, sin los avisos de macOS.
    /// El contenido tiene que incluir las apps sin ventanas visibles:
    /// `fetch_shareable(false, …)`.
    pub hide_notifications: bool,
}

/// Por qué se detuvo una captura de pantalla sin que la app lo pidiera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// El usuario la paró desde el sistema (p. ej. la barra de menús).
    User,
    /// Otra causa, con el código del sistema.
    System(i64),
}

/// Permiso de cámara o micrófono.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Authorized,
    NotDetermined,
    Denied,
}

/// Muestras de audio PCM, prestadas mientras dura la llamada.
pub enum AudioSamples<'a> {
    /// Float32 en dos planos (izquierda, derecha).
    F32Planar { left: &'a [f32], right: &'a [f32] },
    /// Float32 intercalado con `channels` canales.
    F32Interleaved { data: &'a [f32], channels: usize },
    /// Int16 intercalado con `channels` canales.
    I16Interleaved { data: &'a [i16], channels: usize },
    /// Llegó un bloque pero sin nada que leer (sin formato, vacío o no admitido).
    Empty,
    /// No se pudo leer el bloque (código del sistema, tamaño pedido).
    Unreadable { status: i32, needed: usize },
}

/// Bloque de audio capturado.
pub struct AudioBlock<'a> {
    pub samples: AudioSamples<'a>,
    /// Muestras por canal.
    pub frames: usize,
    /// Frecuencia de muestreo (0 si no la declara).
    pub rate: u32,
    /// Instante en que debe sonar.
    pub at: Instant,
}

/// Recibe las muestras de una captura (en la cola de la captura). Lo
/// implementa la app; el backend se lo entrega sin dejar escapar pánicos.
pub trait SampleHandler: Send + Sync + 'static {
    /// Un frame con imagen y el instante en que debe presentarse.
    fn video(&self, frame: PixelBuffer, at: Instant);
    /// Llamada de vídeo sin imagen (con la pantalla quieta, ScreenCaptureKit
    /// sigue llamando a cada intervalo): sólo indica que la captura vive.
    fn video_idle(&self);
    fn audio(&self, block: AudioBlock<'_>);
}

/// Tamaño mostrado (ya girado) y giro en grados (0, 90, 180 o 270) de un vídeo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoGeometry {
    pub width: f64,
    pub height: f64,
    pub rotation_degrees: i32,
}

/// Fallo al abrir o leer un archivo de vídeo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// Este sistema no lee archivos de vídeo.
    Unsupported,
    /// El sistema no pudo abrirlo; explica el motivo.
    Open(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => fmt::Display::fmt(&Unsupported, f),
            Self::Open(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for MediaError {}

// ---------- Dibujo ----------

/// Rectángulo en puntos, con el origen abajo a la izquierda.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// Diseño de la fuente del sistema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontDesign {
    #[default]
    Default,
    Serif,
    Rounded,
    Monospaced,
}

/// Peso de la fuente del sistema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontWeight {
    #[default]
    Regular,
    Medium,
    Semibold,
    Bold,
    Black,
    /// La negrita propia del sistema (la de los textos destacados), que no
    /// tiene por qué coincidir con `Bold`.
    Emphasized,
}

/// Fuente del sistema: lo que se pide, sin cargarla.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Font {
    pub design: FontDesign,
    pub weight: FontWeight,
    /// Tamaño en puntos.
    pub size: f64,
    /// Cifras de ancho fijo (para números que cambian, como una cuenta atrás).
    pub tabular_digits: bool,
}

impl Font {
    /// Fuente del sistema de diseño normal y cifras proporcionales.
    pub const fn system(size: f64, weight: FontWeight) -> Self {
        Self { design: FontDesign::Default, weight, size, tabular_digits: false }
    }

    /// La misma fuente con otro diseño.
    pub const fn with_design(self, design: FontDesign) -> Self {
        Self { design, ..self }
    }
}

/// Formato del lienzo de un `Painter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasFormat {
    /// BGRA premultiplicado de 8 bits en sRGB (el formato de los textos).
    Bgra8,
    /// RGBA premultiplicado de 16 bits en coma flotante y luz lineal (sRGB
    /// extendido): compone como CoreImage.
    LinearF16,
}

/// Calidad al escalar imágenes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Interpolation {
    /// La que elija el sistema.
    #[default]
    Default,
    None,
    Low,
    Medium,
    High,
}

/// Uniformes de un quad del compositor. El layout es contrato con el shader
/// (`struct Uniforms` en MSL): nueve vectores de 4 componentes de 4 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct QuadUniforms {
    pub rect: [f32; 4],
    pub color: [f32; 4],
    pub decode: [f32; 4],
    pub region: [f32; 4],
    pub modes: [i32; 4],
    pub shape: [f32; 4],
    pub quad: [f32; 4],
    pub border: [f32; 4],
    pub fx: [i32; 4],
}

impl QuadUniforms {
    pub fn set_nv12(&mut self, bt601: bool, video_range: bool, p3: bool) {
        self.modes[0] = 2;
        self.modes[1] = i32::from(!bt601) | (i32::from(p3) << 1);
        if video_range {
            self.decode[0] = 16.0 / 255.0;
            self.decode[1] = 255.0 / 219.0;
            self.decode[2] = 255.0 / 224.0;
        }
    }
}

/// Formato de color del buffer de destino de un render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetFormat {
    /// NV12 con matriz BT.601 o BT.709, en rango de vídeo o completo.
    Nv12 { bt601: bool, video_range: bool },
}
