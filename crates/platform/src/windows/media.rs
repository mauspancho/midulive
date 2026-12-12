// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Lectura de archivos de vídeo con Media Foundation.
//!
//! Se usan dos `IMFSourceReader` independientes, uno para la imagen y otro para
//! el sonido, igual que `AVAssetReader` en macOS entrega dos salidas: así
//! `next_video` y `next_audio` no compiten por una única cola de muestras. Los
//! dos lectores se crean y se usan en el mismo hilo (el de reproducción) y
//! conservan sus guardias de COM y Media Foundation hasta que se sueltan.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Duration;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSourceReader, MFAudioFormat_PCM, MFMediaType_Audio, MFMediaType_Video,
    MFVideoFormat_NV12, MFVideoFormat_RGB32, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToUInt64};
use windows::Win32::System::Variant::VT_I8;

use super::com::{ComGuard, com_init};
use super::frame::{BufferPool, PixelBuffer};
use super::mf::{MfGuard, mf_init};
use crate::types::{ColorMatrix, MediaError, PixelFormat, VideoGeometry};

/// Más que esto (unos 115 días) sólo lo declara un archivo dañado.
const MAX_DURATION_SECS: f64 = 1.0e7;
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn size_attr(media: &IMFMediaType) -> Option<(u32, u32)> {
    // SAFETY: tipo de medios válido; el atributo es un u64 empaquetado.
    let packed = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    let width = (packed & 0xFFFF_FFFF) as u32;
    let height = (packed >> 32) as u32;
    (width > 0 && height > 0).then_some((width, height))
}

fn rate_attr(media: &IMFMediaType) -> Option<(u32, u32)> {
    // SAFETY: tipo de medios válido; numerador en la parte baja y denominador
    // en la alta, como `MFSetAttributeRatio`.
    let packed = unsafe { media.GetUINT64(&MF_MT_FRAME_RATE) }.ok()?;
    let numerator = (packed & 0xFFFF_FFFF) as u32;
    let denominator = (packed >> 32) as u32;
    (numerator > 0 && denominator > 0).then_some((numerator, denominator))
}

/// Metadatos que no cambian mientras el archivo está abierto.
#[derive(Clone, Copy, Default)]
struct Probe {
    duration: f64,
    has_audio: bool,
    geometry: Option<VideoGeometry>,
}

/// Archivo audiovisual abierto. Nunca falla al abrir: una ruta inválida sólo se
/// nota al pedir el lector (o deja los metadatos a cero), como en macOS.
pub struct VideoFile {
    path: String,
    probe: OnceLock<Probe>,
}

impl VideoFile {
    pub fn open(path: &str) -> Result<Self, MediaError> {
        Ok(Self { path: path.to_string(), probe: OnceLock::new() })
    }

    fn probe(&self) -> Probe {
        *self.probe.get_or_init(|| probe_path(&self.path))
    }

    /// Duración en segundos (0 si no se conoce).
    pub fn duration_secs(&self) -> f64 {
        self.probe().duration
    }

    pub fn has_audio(&self) -> bool {
        self.probe().has_audio
    }

    /// Tamaño codificado y giro declarado por el contenedor. El decodificador
    /// de Windows no aplica el giro: los frames salen en el tamaño codificado.
    pub fn geometry(&self) -> Option<VideoGeometry> {
        self.probe().geometry
    }

    /// Lector desde `start`, con imagen sólo si `with_video` y con el audio en
    /// PCM float32 intercalado a `audio_rate` con `channels` canales.
    pub fn reader(
        &self,
        start: Duration,
        with_video: bool,
        audio_rate: u32,
        channels: u32,
    ) -> Result<VideoReader, MediaError> {
        if !(8_000..=384_000).contains(&audio_rate) || !(1..=32).contains(&channels) {
            return Err(MediaError::Open("Formato PCM fuera de rango".into()));
        }
        if self.path.trim().is_empty() {
            return Err(MediaError::Open("Ruta de vídeo vacía".into()));
        }
        let com = com_init().map_err(|code| MediaError::Open(format!("COM no disponible (código {code:#x})")))?;
        let mf = mf_init().map_err(|code| MediaError::Open(format!("Media Foundation no disponible (código {code:#x})")))?;
        let probe = self.probe();
        let video = if with_video {
            open_video(&self.path, start).map_err(MediaError::Open)?
        } else {
            None
        };
        let audio = if probe.has_audio {
            match open_audio(&self.path, start, audio_rate, channels) {
                Ok(state) => Some(state),
                Err(error) => {
                    // Sin sonido se puede seguir reproduciendo la imagen.
                    log::warn!("Audio del vídeo: {error}");
                    None
                }
            }
        } else {
            None
        };
        if video.is_none() && audio.is_none() {
            return Err(MediaError::Open("El archivo no tiene pistas de vídeo ni de audio".into()));
        }
        Ok(VideoReader { video, audio, _com: com, _mf: mf })
    }
}

fn open_url(path: &str) -> Result<IMFSourceReader, String> {
    let url = wide(path);
    // SAFETY: cadena terminada en cero; sin atributos adicionales.
    unsafe { MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), None::<&IMFAttributes>) }
        .map_err(|error| format!("No se pudo abrir el archivo: {error}"))
}

fn probe_path(path: &str) -> Probe {
    let Ok(_com) = com_init() else { return Probe::default() };
    let Ok(_mf) = mf_init() else { return Probe::default() };
    let Ok(reader) = open_url(path) else { return Probe::default() };
    let duration = presentation_duration(&reader).unwrap_or(0.0);
    // SAFETY: lector válido; el tipo nativo se lee sin decodificar.
    let has_audio = unsafe { reader.GetNativeMediaType(AUDIO, 0) }.is_ok();
    // SAFETY: ídem para la primera pista de vídeo.
    let geometry = unsafe { reader.GetNativeMediaType(VIDEO, 0) }.ok().and_then(|media| geometry_of(&media));
    Probe { duration, has_audio, geometry }
}

fn presentation_duration(reader: &IMFSourceReader) -> Option<f64> {
    // SAFETY: lector válido; la duración de la presentación va en 100 ns.
    let mut value = unsafe {
        reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
    }
    .ok()?;
    // SAFETY: PROPVARIANT devuelto por Media Foundation; se libera después.
    let ticks = unsafe { PropVariantToUInt64(&value) }.ok();
    let _ = unsafe { PropVariantClear(&mut value) };
    let seconds = ticks? as f64 / 1.0e7;
    (seconds.is_finite() && seconds > 0.0 && seconds < MAX_DURATION_SECS).then_some(seconds)
}

fn geometry_of(media: &IMFMediaType) -> Option<VideoGeometry> {
    let (width, height) = size_attr(media)?;
    // SAFETY: tipo de medios válido; el giro es opcional.
    let rotation = unsafe { media.GetUINT32(&windows::Win32::Media::MediaFoundation::MF_MT_VIDEO_ROTATION) }.unwrap_or(0);
    Some(VideoGeometry {
        width: f64::from(width),
        height: f64::from(height),
        rotation_degrees: (rotation % 360) as i32,
    })
}

fn seek(reader: &IMFSourceReader, start: Duration) -> Result<(), String> {
    if start.is_zero() {
        return Ok(());
    }
    let ticks = i64::try_from(start.as_nanos() / 100).map_err(|_| String::from("Posición fuera de rango"))?;
    let mut position = PROPVARIANT::default();
    // SAFETY: se rellena el PROPVARIANT como VT_I8 (tiempo en 100 ns) antes de
    // pasarlo al lector; no contiene memoria que liberar.
    unsafe {
        let inner = &mut *position.Anonymous.Anonymous;
        inner.vt = VT_I8;
        inner.Anonymous.hVal = ticks;
        reader
            .SetCurrentPosition(&GUID::zeroed(), &position)
            .map_err(|error| format!("No se pudo buscar en el archivo: {error}"))
    }
}

fn string_error(error: windows::core::Error) -> String {
    error.to_string()
}

fn open_video(path: &str, start: Duration) -> Result<Option<VideoState>, String> {
    let reader = open_url(path)?;
    let native = match unsafe { reader.GetNativeMediaType(VIDEO, 0) } {
        Ok(native) => native,
        Err(_) => return Ok(None), // archivo sólo de audio
    };
    let (width, height) = size_attr(&native).ok_or("Tamaño de vídeo desconocido")?;
    let (numerator, denominator) = rate_attr(&native).unwrap_or((30, 1));
    // SAFETY: lectura y configuración de la pista de vídeo en este hilo.
    unsafe {
        let media = MFCreateMediaType().map_err(|error| format!("Tipo de medios: {error}"))?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(string_error)?;
        media.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(string_error)?;
        media
            .SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(height) << 32) | u64::from(width))
            .map_err(string_error)?;
        media
            .SetUINT64(&MF_MT_FRAME_RATE, (u64::from(denominator) << 32) | u64::from(numerator))
            .map_err(string_error)?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(string_error)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).map_err(string_error)?;
        reader.SetCurrentMediaType(VIDEO, None, &media).map_err(string_error)?;
        reader.SetStreamSelection(VIDEO, true).map_err(string_error)?;
        seek(&reader, start)?;
        let current = reader.GetCurrentMediaType(VIDEO).map_err(string_error)?;
        let (width, height) = size_attr(&current).ok_or("Tamaño de vídeo desconocido")?;
        let subtype = current.GetGUID(&MF_MT_SUBTYPE).map_err(string_error)?;
        let format = if subtype == MFVideoFormat_NV12 {
            PixelFormat::Nv12Video
        } else if subtype == MFVideoFormat_RGB32 {
            PixelFormat::Bgra8
        } else {
            return Err(format!("Formato de vídeo no soportado: {subtype:?}"));
        };
        let matrix = if height >= 720 { ColorMatrix::Bt709 } else { ColorMatrix::Bt601 };
        let pool = BufferPool::new(width, height, format, matrix).ok_or("Tamaño de vídeo no válido")?;
        // `MF_MT_DEFAULT_STRIDE` puede ser negativo (filas de abajo arriba) y
        // no tiene por qué coincidir con el ancho (búferes alineados).
        let default_stride = if format == PixelFormat::Bgra8 { width.saturating_mul(4) } else { width };
        let raw_stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(default_stride) as i32;
        let stride = raw_stride.unsigned_abs().max(default_stride) as usize;
        Ok(Some(VideoState {
            stream: StreamReader { reader, error: RefCell::new(None) },
            width: width as usize,
            height: height as usize,
            stride,
            bottom_up: raw_stride < 0,
            format,
            pool,
        }))
    }
}

fn open_audio(path: &str, start: Duration, rate: u32, channels: u32) -> Result<AudioState, String> {
    let reader = open_url(path)?;
    // El tipo se pide con la frecuencia y los canales del mezclador.
    let block_align = channels.saturating_mul(2);
    // SAFETY: lectura y configuración de la pista de audio en este hilo.
    unsafe {
        let media = MFCreateMediaType().map_err(|error| format!("Tipo de medios: {error}"))?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(string_error)?;
        media.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(string_error)?;
        media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(string_error)?;
        media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(string_error)?;
        media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(string_error)?;
        media.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align).map_err(string_error)?;
        media
            .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate.saturating_mul(block_align))
            .map_err(string_error)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).map_err(string_error)?;
        reader.SetCurrentMediaType(AUDIO, None, &media).map_err(string_error)?;
        reader.SetStreamSelection(AUDIO, true).map_err(string_error)?;
        seek(&reader, start)?;
    }
    Ok(AudioState { stream: StreamReader { reader, error: RefCell::new(None) }, channels: channels as usize })
}

/// Una pista del lector, con el primer error para `finish`.
struct StreamReader {
    reader: IMFSourceReader,
    error: RefCell<Option<String>>,
}

struct VideoState {
    stream: StreamReader,
    width: usize,
    height: usize,
    stride: usize,
    bottom_up: bool,
    format: PixelFormat,
    pool: BufferPool,
}

struct AudioState {
    stream: StreamReader,
    channels: usize,
}

/// Una pasada de lectura por el archivo.
pub struct VideoReader {
    video: Option<VideoState>,
    audio: Option<AudioState>,
    /// Mantienen COM y Media Foundation vivos mientras exista el lector.
    _com: ComGuard,
    _mf: MfGuard,
}

/// Un bloque de audio leído del archivo.
pub struct AudioChunk {
    pts: Duration,
    frames: usize,
    pcm: Vec<f32>,
}

impl AudioChunk {
    /// Hora de presentación en el tiempo del archivo.
    pub fn pts(&self) -> Duration {
        self.pts
    }

    /// Número de fotogramas de audio (muestras por canal).
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// PCM float32 intercalado, en `into` (se reutiliza su memoria).
    pub fn copy_into(&self, into: &mut Vec<f32>) {
        into.clear();
        into.extend_from_slice(&self.pcm);
    }
}

impl VideoReader {
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    /// Siguiente fotograma con su hora de presentación (`None` al acabar o sin
    /// vídeo).
    pub fn next_video(&self) -> Option<(Option<PixelBuffer>, Duration)> {
        let video = self.video.as_ref()?;
        loop {
            match read_sample(&video.stream.reader, VIDEO) {
                Ok(Some((sample, timestamp))) => {
                    let Some(image) = frame_from_sample(&sample, video) else { continue };
                    return Some((Some(image), time_from_100ns(timestamp)));
                }
                Ok(None) => return None,
                Err(error) => {
                    *video.stream.error.borrow_mut() = Some(error);
                    return None;
                }
            }
        }
    }

    /// Siguiente bloque de audio (`None` al acabar o sin audio).
    pub fn next_audio(&self) -> Option<AudioChunk> {
        let audio = self.audio.as_ref()?;
        loop {
            match read_sample(&audio.stream.reader, AUDIO) {
                Ok(Some((sample, timestamp))) => {
                    if let Some(chunk) = audio_chunk(&sample, timestamp, audio.channels) {
                        return Some(chunk);
                    }
                }
                Ok(None) => return None,
                Err(error) => {
                    *audio.stream.error.borrow_mut() = Some(error);
                    return None;
                }
            }
        }
    }

    /// Termina la pasada y devuelve el primer error de lectura, si lo hubo.
    pub fn finish(&self) -> Option<String> {
        self.video
            .as_ref()
            .and_then(|video| video.stream.error.borrow_mut().take())
            .or_else(|| self.audio.as_ref().and_then(|audio| audio.stream.error.borrow_mut().take()))
    }
}

fn read_sample(reader: &IMFSourceReader, stream: u32) -> Result<Option<(windows::Win32::Media::MediaFoundation::IMFSample, i64)>, String> {
    let mut actual = 0u32;
    let mut flags = 0u32;
    let mut timestamp = 0i64;
    let mut sample = None;
    // SAFETY: lector y punteros de salida locales válidos.
    unsafe {
        reader
            .ReadSample(stream, 0, Some(&mut actual), Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
            .map_err(|error| format!("No se pudo leer la pista: {error}"))?;
    }
    if flags & (MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
        return Err(String::from("La pista informó de un error de lectura"));
    }
    if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
        return Ok(None);
    }
    if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
        // Cambio de resolución a mitad del archivo: se sigue con el tamaño
        // actual; el compositor escala cada frame igual.
        log::debug!("El vídeo cambió de formato a mitad del archivo");
    }
    Ok(sample.map(|sample| (sample, timestamp)))
}

fn time_from_100ns(ticks: i64) -> Duration {
    Duration::from_nanos(ticks.max(0) as u64 * 100)
}

fn frame_from_sample(sample: &windows::Win32::Media::MediaFoundation::IMFSample, video: &VideoState) -> Option<PixelBuffer> {
    // SAFETY: muestra válida; el búfer contiguo se desbloquea al final.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
        let frame = if data.is_null() || length == 0 {
            None
        } else {
            copy_planes(video, std::slice::from_raw_parts(data, length as usize))
        };
        let _ = buffer.Unlock();
        frame
    }
}

fn copy_planes(video: &VideoState, source: &[u8]) -> Option<PixelBuffer> {
    let (width, height, stride) = (video.width, video.height, video.stride);
    let frame = video.pool.next()?;
    match video.format {
        PixelFormat::Nv12Video | PixelFormat::Nv12Full => {
            let half = height / 2;
            if source.len() < stride * (height + half) {
                return None;
            }
            frame.write_plane(0, |destination, destination_stride| {
                for row in 0..height {
                    let from_row = if video.bottom_up { height - 1 - row } else { row };
                    let from = from_row * stride;
                    let to = row * destination_stride;
                    destination[to..to + width].copy_from_slice(&source[from..from + width]);
                }
            })?;
            frame.write_plane(1, |destination, destination_stride| {
                for row in 0..half {
                    let from_row = if video.bottom_up { half - 1 - row } else { row };
                    let from = (height + from_row) * stride;
                    let to = row * destination_stride;
                    destination[to..to + width].copy_from_slice(&source[from..from + width]);
                }
            })?;
        }
        PixelFormat::Bgra8 => {
            let bytes = width * 4;
            if source.len() < stride * height {
                return None;
            }
            frame.write_plane(0, |destination, destination_stride| {
                for row in 0..height {
                    let from_row = if video.bottom_up { height - 1 - row } else { row };
                    let from = from_row * stride;
                    let to = row * destination_stride;
                    destination[to..to + bytes].copy_from_slice(&source[from..from + bytes]);
                }
            })?;
        }
        PixelFormat::OneComponent8 => return None,
    }
    Some(frame)
}

fn audio_chunk(sample: &windows::Win32::Media::MediaFoundation::IMFSample, timestamp: i64, channels: usize) -> Option<AudioChunk> {
    // SAFETY: muestra válida; el búfer contiguo se desbloquea al final.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
        let pcm = if data.is_null() || length == 0 {
            Vec::new()
        } else {
            let bytes = std::slice::from_raw_parts(data, length as usize);
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair) as f32 / 32_768.0)
                .collect::<Vec<f32>>()
        };
        let _ = buffer.Unlock();
        let channels = channels.max(1);
        let frames = pcm.len() / channels;
        if frames == 0 {
            return None;
        }
        Some(AudioChunk { pts: time_from_100ns(timestamp), frames, pcm })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn newest_recording() -> Option<std::path::PathBuf> {
        let directory = std::env::temp_dir().join("midulive-selftest");
        std::fs::read_dir(directory)
            .ok()?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("mp4")))
            .max_by_key(|path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok())
    }

    #[test]
    fn bad_path_opens_and_fails_at_reader() {
        let file = VideoFile::open("").expect("abrir");
        assert!(file.reader(Duration::ZERO, true, 48_000, 2).is_err());
        assert!(file.geometry().is_none());
    }

    #[test]
    fn reads_a_real_recording() {
        // Sin una grabación del `--selftest` no hay nada que comprobar; las
        // máquinas de integración no tienen por qué generar una.
        let Some(path) = newest_recording() else { return };
        let file = VideoFile::open(&path.to_string_lossy()).expect("abrir");
        let duration = file.duration_secs();
        assert!(duration > 0.2, "duración {duration}");
        let geometry = file.geometry().expect("geometría del vídeo");
        assert!(geometry.width > 0.0 && geometry.height > 0.0);
        assert!(file.has_audio(), "la grabación del selftest lleva AAC");

        let reader = file.reader(Duration::ZERO, true, 48_000, 2).expect("lector");
        assert!(reader.has_video() && reader.has_audio());
        let (frame, at) = reader.next_video().expect("primer frame");
        assert!(at < Duration::from_secs(5), "pts {at:?}");
        let frame = frame.expect("imagen");
        assert!(matches!(frame.pixel_format(), Some(PixelFormat::Nv12Video | PixelFormat::Bgra8)));
        assert!(frame.width() > 0 && frame.height() > 0);
        let chunk = reader.next_audio().expect("primer bloque de audio");
        assert!(chunk.frames() > 0);
        let mut pcm = Vec::new();
        chunk.copy_into(&mut pcm);
        assert_eq!(pcm.len(), chunk.frames() * 2);
        assert!(reader.finish().is_none());

        // Un segundo lector sin imagen y con salto: el PTS sigue en el tiempo
        // absoluto del archivo, que es lo que espera el motor.
        let seeked = file.reader(Duration::from_millis(500), false, 48_000, 2).expect("lector con salto");
        assert!(!seeked.has_video() && seeked.has_audio());
        let chunk = seeked.next_audio().expect("audio tras el salto");
        assert!(chunk.pts() >= Duration::from_millis(300), "pts tras el salto: {:?}", chunk.pts());
    }
}
