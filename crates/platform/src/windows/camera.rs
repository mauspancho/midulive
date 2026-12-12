// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Cámara con Media Foundation.
//!
//! La enumeración (`MFEnumDeviceSources`) y el `IMFSourceReader` necesitan COM
//! y Media Foundation inicializados en el hilo que los usa. Como las interfaces
//! COM de la crate `windows` no son `Send`, el lector vive en su propio hilo
//! (`midulive-camera`): `build` lo arranca, espera a que abra la cámara y deja
//! el objeto listo para `start`. La app sólo ve métodos seguros y puede mover
//! la sesión entre hilos.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources,
    MFMediaType_Video, MFVideoFormat_NV12, MFVideoFormat_RGB32, MFVideoInterlace_Progressive,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
};
use windows::Win32::System::Com::CoTaskMemFree;

use super::com::com_init;
use super::frame::{BufferPool, ColorMatrix, PixelBuffer};
use super::mf::mf_init;
use crate::types::{DeviceInfo, PixelFormat, SampleHandler};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// Un dispositivo con más de esto tipos de medios declara algo raro.
const MAX_MEDIA_TYPES: u32 = 512;
/// Tope de los frames que se piden al lector (para no reservar de más).
const MAX_WIDTH: u32 = 8192;
const MAX_HEIGHT: u32 = 8192;

fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn string_error(error: windows::core::Error) -> String {
    error.to_string()
}

/// Atributo de texto de una activación de dispositivo.
fn activate_text(activate: &IMFActivate, key: &GUID) -> Option<String> {
    // SAFETY: `IMFActivate` hereda `IMFAttributes`; sólo se lee el atributo.
    let length = unsafe { activate.GetStringLength(key) }.ok()?;
    if length == 0 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize + 1];
    // SAFETY: el búfer declarado cabe `length + 1` unidades UTF-16.
    unsafe { activate.GetString(key, &mut buffer, None) }.ok()?;
    Some(from_wide(&buffer))
}

fn device_link(activate: &IMFActivate) -> Option<String> {
    activate_text(activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
}

fn device_name(activate: &IMFActivate) -> Option<String> {
    activate_text(activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
}

/// Cámaras conectadas, con la referencia COM de cada una. La lista debe
/// liberarse en el mismo hilo que la creó.
fn device_activates() -> Result<Vec<IMFActivate>, String> {
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: se crea un almacén de atributos vacío con capacidad para uno.
    unsafe { MFCreateAttributes(&mut attributes, 1) }.map_err(string_error)?;
    let attributes = attributes.ok_or("Media Foundation no devolvió los atributos")?;
    // SAFETY: atributo documentado para pedir las fuentes de vídeo.
    unsafe { attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID) }
        .map_err(string_error)?;
    let mut begin: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: los punteros de salida son locales y Media Foundation rellena la
    // matriz con `count` interfaces propias.
    unsafe { MFEnumDeviceSources(&attributes, &mut begin, &mut count) }.map_err(string_error)?;
    if begin.is_null() {
        return Ok(Vec::new());
    }
    if count == 0 {
        // SAFETY: matriz vacía reservada por Media Foundation.
        unsafe { CoTaskMemFree(Some(begin as *const c_void)) };
        return Ok(Vec::new());
    }
    let mut devices = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        // SAFETY: `begin` tiene `count` elementos; `read` toma la propiedad de
        // cada interfaz para liberarla cuando caiga `devices`.
        if let Some(activate) = unsafe { begin.add(index).read() } {
            devices.push(activate);
        }
    }
    // SAFETY: la matriz la reservó Media Foundation con `CoTaskMemAlloc`; las
    // interfaces ya se movieron a `devices`.
    unsafe { CoTaskMemFree(Some(begin as *const c_void)) };
    Ok(devices)
}

fn with_media_foundation<T>(work: impl FnOnce() -> T) -> Option<T> {
    let _com = com_init().ok()?;
    let _mf = mf_init().ok()?;
    Some(work())
}

/// Cámaras conectadas, en el orden del sistema.
pub(crate) fn list() -> Vec<DeviceInfo> {
    with_media_foundation(|| {
        let Ok(devices) = device_activates() else { return Vec::new() };
        devices
            .iter()
            .filter_map(|activate| {
                let id = device_link(activate)?;
                let name = device_name(activate).unwrap_or_else(|| id.clone());
                Some(DeviceInfo { id, name })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Primera cámara del sistema (la que Windows enumera primero).
pub(crate) fn default() -> Option<DeviceInfo> {
    list().into_iter().next()
}

/// Identificador de la cámara `id`, o de la predeterminada, si sigue conectada.
pub(crate) fn connected_device_id(id: Option<&str>) -> Option<String> {
    let devices = list();
    match id {
        Some(id) => devices.into_iter().find(|device| device.id == id).map(|device| device.id),
        None => devices.into_iter().next().map(|device| device.id),
    }
}

/// Estado compartido con el hilo del lector.
struct Control {
    running: AtomicBool,
    stop: AtomicBool,
    /// El hilo abrió la cámara y sigue vivo.
    alive: AtomicBool,
    gate: Mutex<()>,
    wake: Condvar,
}

impl Control {
    fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            alive: AtomicBool::new(false),
            gate: Mutex::new(()),
            wake: Condvar::new(),
        }
    }

    fn notify(&self) {
        let _guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.wake.wait_timeout(guard, timeout);
    }
}

/// Cámara abierta en su hilo. Es `Send`/`Sync`: las interfaces COM se quedan
/// dentro del hilo y aquí sólo viven el control y el handle.
pub(crate) struct Camera {
    device_id: String,
    control: Arc<Control>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Camera {
    /// Abre `device_id` (o la primera cámara). Una cámara pedida que no está
    /// conectada no se sustituye por otra: se espera a que vuelva, como en
    /// macOS. `canvas`: alto y fps del lienzo.
    pub(crate) fn build(
        device_id: Option<&str>,
        canvas: Option<(u32, u32)>,
        pixel_format: PixelFormat,
        handler: Arc<dyn SampleHandler>,
        debug: bool,
    ) -> Option<Self> {
        let wanted = device_id.map(str::to_string).filter(|id| !id.is_empty());
        let control = Arc::new(Control::new());
        let (init, ready) = mpsc::channel();
        let worker_control = control.clone();
        let spawned = std::thread::Builder::new().name("midulive-camera".into()).spawn(move || {
            run(worker_control, wanted, canvas, pixel_format, handler, init, debug);
        });
        let thread = match spawned {
            Ok(thread) => thread,
            Err(error) => {
                log::error!("No se pudo crear el hilo de la cámara: {error}");
                return None;
            }
        };
        match ready.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok((id, name, width, height))) => {
                control.alive.store(true, Ordering::Release);
                if debug {
                    log::info!("Cámara Media Foundation: {name} ({id}) a {width}×{height}");
                }
                Some(Self { device_id: id, control, thread: Mutex::new(Some(thread)) })
            }
            Ok(Err(error)) => {
                log::warn!("No se pudo abrir la cámara: {error}");
                let _ = thread.join();
                None
            }
            Err(_) => {
                log::warn!("La cámara no respondió al abrirse");
                control.stop.store(true, Ordering::Release);
                control.notify();
                let _ = thread.join();
                None
            }
        }
    }

    pub(crate) fn start(&self) {
        self.control.running.store(true, Ordering::Release);
        self.control.notify();
    }

    pub(crate) fn stop(&self) {
        self.control.running.store(false, Ordering::Release);
        self.control.notify();
    }

    pub(crate) fn is_running(&self) -> bool {
        self.control.alive.load(Ordering::Acquire) && self.control.running.load(Ordering::Acquire)
    }

    pub(crate) fn device_id(&self) -> String {
        self.device_id.clone()
    }

    pub(crate) fn device_connected(&self) -> bool {
        connected_device_id(Some(&self.device_id)).is_some()
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Release);
        self.control.running.store(false, Ordering::Release);
        self.control.notify();
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

/// Formato nativo ofrecido por la cámara.
#[derive(Clone, Copy)]
struct NativeFormat {
    width: u32,
    height: u32,
    rate: Option<(u32, u32)>,
}

fn size_attr(media: &IMFMediaType) -> Option<(u32, u32)> {
    // SAFETY: tipo de medios válido; el atributo va empaquetado (alto << 32).
    let packed = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    let width = (packed & 0xFFFF_FFFF) as u32;
    let height = (packed >> 32) as u32;
    (width > 0 && height > 0).then_some((width, height))
}

fn rate_attr(media: &IMFMediaType) -> Option<(u32, u32)> {
    // SAFETY: tipo de medios válido; numerador en la parte baja.
    let packed = unsafe { media.GetUINT64(&MF_MT_FRAME_RATE) }.ok()?;
    let numerator = (packed & 0xFFFF_FFFF) as u32;
    let denominator = (packed >> 32) as u32;
    (numerator > 0 && denominator > 0).then_some((numerator, denominator))
}

fn native_formats(reader: &IMFSourceReader) -> Vec<NativeFormat> {
    let mut out = Vec::new();
    for index in 0..MAX_MEDIA_TYPES {
        // SAFETY: el lector devuelve un error cuando se acaban los tipos.
        let Ok(media) = (unsafe { reader.GetNativeMediaType(VIDEO, index) }) else { break };
        let Some((width, height)) = size_attr(&media) else { continue };
        if width > MAX_WIDTH || height > MAX_HEIGHT {
            continue;
        }
        // Un tipo nativo puede no declarar fps: se deja que Media Foundation
        // elija el suyo al configurar la salida.
        out.push(NativeFormat { width, height, rate: rate_attr(&media) });
    }
    out
}

/// Orden de preferencia: el menor tamaño que llega al lienzo; si ninguno
/// llega, el mayor. Igual que `lock_camera_format` en macOS.
fn rank(height: u32, canvas_height: u32) -> (u8, u32) {
    if height >= canvas_height { (0, height - canvas_height) } else { (1, canvas_height - height) }
}

/// Configura la salida del lector al formato más cercano al lienzo. Prueba
/// NV12 (o BGRA si se pide) y cae al otro formato si el dispositivo no lo da.
fn configure(
    reader: &IMFSourceReader,
    canvas: Option<(u32, u32)>,
    pixel_format: PixelFormat,
) -> Result<VideoState, String> {
    let mut formats = native_formats(reader);
    if formats.is_empty() {
        return Err(String::from("La cámara no declara ningún formato de vídeo"));
    }
    let canvas_height = canvas.map_or(1080, |(height, _)| height);
    formats.sort_by_key(|format| rank(format.height, canvas_height));
    formats.dedup_by_key(|format| (format.width, format.height));

    let wanted_bgra = matches!(pixel_format, PixelFormat::Bgra8);
    let subtypes: [GUID; 2] =
        if wanted_bgra { [MFVideoFormat_RGB32, MFVideoFormat_NV12] } else { [MFVideoFormat_NV12, MFVideoFormat_RGB32] };
    let mut last_error = String::from("La cámara no acepta ningún formato conocido");
    for format in formats {
        for subtype in subtypes {
            match set_current_format(reader, format, &subtype) {
                Ok(state) => return Ok(state),
                Err(error) => last_error = error,
            }
        }
    }
    Err(last_error)
}

fn set_current_format(
    reader: &IMFSourceReader,
    native: NativeFormat,
    subtype: &GUID,
) -> Result<VideoState, String> {
    // SAFETY: lector válido y tipo de medios recién creado; todo vive en este hilo.
    unsafe {
        let media = MFCreateMediaType().map_err(string_error)?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(string_error)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(string_error)?;
        media
            .SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(native.height) << 32) | u64::from(native.width))
            .map_err(string_error)?;
        if let Some((numerator, denominator)) = native.rate {
            media
                .SetUINT64(&MF_MT_FRAME_RATE, (u64::from(denominator) << 32) | u64::from(numerator))
                .map_err(string_error)?;
        }
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(string_error)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).map_err(string_error)?;
        reader.SetCurrentMediaType(VIDEO, None, &media).map_err(string_error)?;
        reader.SetStreamSelection(VIDEO, true).map_err(string_error)?;
        let current = reader.GetCurrentMediaType(VIDEO).map_err(string_error)?;
        let (width, height) = size_attr(&current).ok_or("Tamaño de vídeo desconocido")?;
        let subtype = current.GetGUID(&MF_MT_SUBTYPE).map_err(string_error)?;
        let format = if subtype == MFVideoFormat_NV12 {
            PixelFormat::Nv12Video
        } else if subtype == MFVideoFormat_RGB32 {
            PixelFormat::Bgra8
        } else {
            return Err(format!("Formato de salida de cámara no soportado: {subtype:?}"));
        };
        // `MF_MT_DEFAULT_STRIDE` puede ser negativo (filas de abajo arriba).
        let raw_stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width) as i32;
        let stride = raw_stride.unsigned_abs().max(width) as usize;
        let matrix = if height >= 720 { ColorMatrix::Bt709 } else { ColorMatrix::Bt601 };
        let pool = BufferPool::new(width, height, format, matrix).ok_or("Tamaño de cámara no válido")?;
        Ok(VideoState {
            width: width as usize,
            height: height as usize,
            stride,
            bottom_up: raw_stride < 0,
            format,
            pool,
        })
    }
}

struct VideoState {
    width: usize,
    height: usize,
    stride: usize,
    bottom_up: bool,
    format: PixelFormat,
    pool: BufferPool,
}

fn open(
    wanted: Option<&str>,
    canvas: Option<(u32, u32)>,
    pixel_format: PixelFormat,
) -> Result<(IMFSourceReader, VideoState, String, String), String> {
    let devices = device_activates()?;
    if devices.is_empty() {
        return Err(String::from("No hay ninguna cámara conectada"));
    }
    // Cámara concreta: nunca otra en su lugar (se espera a que se conecte).
    let activate = match wanted {
        Some(id) => devices
            .iter()
            .find(|activate| device_link(activate).as_deref() == Some(id))
            .ok_or_else(|| format!("La cámara pedida no está conectada ({id})"))?,
        None => devices.first().ok_or("No hay ninguna cámara conectada")?,
    };
    let id = device_link(activate).unwrap_or_default();
    let name = device_name(activate).unwrap_or_else(|| id.clone());
    // SAFETY: activación válida; el objeto de medios se crea en este hilo.
    let source: IMFMediaSource = unsafe { activate.ActivateObject() }.map_err(string_error)?;
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: almacén de atributos del lector con capacidad para dos.
    unsafe { MFCreateAttributes(&mut attributes, 2) }.map_err(string_error)?;
    let attributes = attributes.ok_or("Media Foundation no devolvió los atributos")?;
    // SAFETY: atributos documentados del lector: conversión a NV12/RGB32.
    unsafe {
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).map_err(string_error)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attributes).map_err(string_error)?;
        let state = configure(&reader, canvas, pixel_format)?;
        Ok((reader, state, id, name))
    }
}

fn run(
    control: Arc<Control>,
    wanted: Option<String>,
    canvas: Option<(u32, u32)>,
    pixel_format: PixelFormat,
    handler: Arc<dyn SampleHandler>,
    init: mpsc::Sender<Result<(String, String, u32, u32), String>>,
    debug: bool,
) {
    let Some(_com) = com_init().ok() else {
        let _ = init.send(Err(String::from("COM no disponible en el hilo de la cámara")));
        return;
    };
    let Some(_mf) = mf_init().ok() else {
        let _ = init.send(Err(String::from("Media Foundation no disponible")));
        return;
    };
    let (reader, state, id, name) = match open(wanted.as_deref(), canvas, pixel_format) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = init.send(Err(error));
            return;
        }
    };
    let (width, height) = (state.width as u32, state.height as u32);
    if init.send(Ok((id, name, width, height))).is_err() {
        return;
    }
    if debug {
        log::info!("Cámara abierta: {width}×{height} stride={} ({:?})", state.stride, state.format);
    }
    let interval = canvas
        .map(|(_, fps)| Duration::from_secs_f64(1.0 / f64::from(fps.max(1))))
        .unwrap_or(Duration::ZERO);
    let mut last_sent: Option<Instant> = None;
    let mut paused = false;
    while !control.stop.load(Ordering::Acquire) {
        if !control.running.load(Ordering::Acquire) {
            if !paused {
                paused = true;
                last_sent = None;
                // Las muestras que quedaron en el lector ya no valen: al
                // reanudar se empieza por el frame más reciente.
                // SAFETY: lector válido en este hilo.
                unsafe {
                    let _ = reader.Flush(VIDEO);
                }
            }
            control.wait(Duration::from_millis(25));
            continue;
        }
        paused = false;
        match read_sample(&reader) {
            Ok(Some(sample)) => {
                let now = Instant::now();
                let due = interval.is_zero()
                    || last_sent.is_none_or(|last| now.duration_since(last) >= interval);
                if !due {
                    continue;
                }
                if let Some(frame) = frame_from_sample(&sample, &state) {
                    handler.video(frame, now);
                    last_sent = Some(now);
                }
            }
            Ok(None) => {
                // La cámara no debería terminar; si lo hace, se reintenta al
                // volver a arrancar en vez de girar en vacío.
                control.wait(Duration::from_millis(50));
            }
            Err(error) => {
                log::warn!("Lectura de cámara: {error}");
                break;
            }
        }
    }
    control.alive.store(false, Ordering::Release);
    // Si la app pidió parar del todo, se libera el dispositivo explícitamente.
    // SAFETY: lector válido en este hilo.
    unsafe {
        let _ = reader.Flush(VIDEO);
    }
}

fn read_sample(reader: &IMFSourceReader) -> Result<Option<IMFSample>, String> {
    let mut flags = 0u32;
    let mut sample = None;
    // SAFETY: lector válido y punteros de salida locales.
    unsafe {
        reader
            .ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))
            .map_err(|error| format!("No se pudo leer de la cámara: {error}"))?;
    }
    if flags & (MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
        return Err(String::from("La cámara informó de un error de lectura"));
    }
    if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
        return Ok(None);
    }
    if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
        // Cambio de formato en caliente: se descarta la muestra; el siguiente
        // frame vuelve con el tamaño nuevo y el compositor lo escala igual.
        log::debug!("La cámara cambió de formato a mitad de la captura");
    }
    Ok(sample)
}

fn frame_from_sample(sample: &IMFSample, state: &VideoState) -> Option<PixelBuffer> {
    let frame = state.pool.next()?;
    // SAFETY: muestra válida; el búfer contiguo se desbloquea al final.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
        let copied = if data.is_null() || length == 0 {
            false
        } else {
            copy_planes(std::slice::from_raw_parts(data, length as usize), state, &frame)
        };
        let _ = buffer.Unlock();
        copied.then_some(frame)
    }
}

fn copy_planes(source: &[u8], state: &VideoState, frame: &PixelBuffer) -> bool {
    let (width, height, stride) = (state.width, state.height, state.stride);
    match state.format {
        PixelFormat::Nv12Video | PixelFormat::Nv12Full => {
            let half = height / 2;
            if source.len() < stride * (height + half) {
                return false;
            }
            let y_ok = frame
                .write_plane(0, |destination, destination_stride| {
                    for row in 0..height {
                        let from_row = if state.bottom_up { height - 1 - row } else { row };
                        let from = from_row * stride;
                        let to = row * destination_stride;
                        destination[to..to + width].copy_from_slice(&source[from..from + width]);
                    }
                })
                .is_some();
            if !y_ok {
                return false;
            }
            frame
                .write_plane(1, |destination, destination_stride| {
                    for row in 0..half {
                        let from_row = if state.bottom_up { half - 1 - row } else { row };
                        let from = (height + from_row) * stride;
                        let to = row * destination_stride;
                        destination[to..to + width].copy_from_slice(&source[from..from + width]);
                    }
                })
                .is_some()
        }
        PixelFormat::Bgra8 => {
            let bytes = width * 4;
            if source.len() < stride * height {
                return false;
            }
            frame
                .write_plane(0, |destination, destination_stride| {
                    for row in 0..height {
                        let from_row = if state.bottom_up { height - 1 - row } else { row };
                        let from = from_row * stride;
                        let to = row * destination_stride;
                        destination[to..to + bytes].copy_from_slice(&source[from..from + bytes]);
                    }
                })
                .is_some()
        }
        PixelFormat::OneComponent8 => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Collect(Mutex<Option<std::sync::mpsc::Sender<PixelBuffer>>>);

    impl SampleHandler for Collect {
        fn video(&self, frame: PixelBuffer, _at: Instant) {
            if let Some(tx) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = tx.send(frame);
            }
        }

        fn video_idle(&self) {}

        fn audio(&self, _block: crate::types::AudioBlock<'_>) {}
    }

    #[test]
    fn enumerates_without_panicking() {
        let devices = list();
        for device in &devices {
            assert!(!device.id.is_empty());
            assert!(!device.name.is_empty());
        }
        // Un id inventado nunca se sustituye por otra cámara.
        assert!(connected_device_id(Some("no-existe")).is_none() || devices.is_empty());
    }

    #[test]
    fn opens_the_first_camera_if_there_is_one() {
        let Some(device) = default() else { return };
        let handler = Arc::new(Collect(Mutex::new(None)));
        let camera = match Camera::build(Some(&device.id), Some((720, 30)), PixelFormat::Nv12Video, handler, true) {
            Some(camera) => camera,
            None => {
                let error = with_media_foundation(|| {
                    open(Some(&device.id), Some((720, 30)), PixelFormat::Nv12Video).err()
                });
                panic!("la cámara enumerada debe abrirse: {error:?}");
            }
        };
        assert_eq!(camera.device_id(), device.id);
        assert!(camera.device_connected());
        assert!(!camera.is_running());
    }

    #[test]
    fn captures_a_camera_frame_if_there_is_one() {
        let Some(device) = default() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let handler = Arc::new(Collect(Mutex::new(Some(tx))));
        let Some(camera) =
            Camera::build(Some(&device.id), Some((720, 30)), PixelFormat::Nv12Video, handler, true)
        else {
            return;
        };
        camera.start();
        let frame = rx.recv_timeout(Duration::from_secs(10)).expect("un frame de la cámara");
        assert!(matches!(frame.pixel_format(), Some(PixelFormat::Nv12Video | PixelFormat::Bgra8)));
        assert!(frame.width() > 0 && frame.height() > 0);
        assert!(frame.lock_read().is_some());
        camera.stop();
        assert!(!camera.is_running());
    }
}
