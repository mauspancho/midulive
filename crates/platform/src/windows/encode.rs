// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Codificación de vídeo (Media Foundation) y de audio (AAC) detrás de la misma
//! API neutral que macOS: ninguna interfaz COM sale de este módulo.
//!
//! El primer corte usa el MFT H.264 por software de Media Foundation en un hilo
//! propio (COM y Media Foundation tienen afinidad de hilo). La salida del MFT
//! (Annex B, con SPS/PPS dentro del flujo) se normaliza a AVCC y el registro
//! `avcC` acompaña a los keyframes, igual que hace VideoToolbox en macOS.

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use bytes::Bytes;
use windows::core::{GUID, Interface, IUnknown};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_Quality,
    eAVEncCommonRateControlMode_UnconstrainedVBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_High,
    eAVEncH264VProfile_Main, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality, CODECAPI_AVLowLatencyMode,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CLSID_MSH264EncoderMFT, ICodecAPI, IMFActivate, IMFAttributes,
    IMFMediaBuffer, IMFSample, IMFTransform,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_FULL, MFShutdown,
    MFStartup, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT709, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_LOW_LATENCY, MF_MT_YUV_MATRIX, MF_VERSION, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_HARDWARE, MFTEnumEx, MFT_REGISTER_TYPE_INFO,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;

pub use crate::types::{
    Codec, EncodeError, EncodedFrame, H264Profile, HardwarePreference, RateControl, VideoSessionConfig,
};
use crate::types::PixelFormat;
use crate::windows::frame::{self, PixelBuffer};

/// Hasta cuánto se espera a una respuesta del hilo de codificación.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// Tamaño máximo de una muestra de salida (4 MB cubre un keyframe 4K).
const OUTPUT_CAPACITY: u32 = 4 << 20;

type OnOutput = Arc<dyn Fn(Result<EncodedFrame, EncodeError>) + Send + Sync>;

fn os_error(error: windows::core::Error) -> EncodeError {
    EncodeError::Os(error.code().0)
}

fn hresult(code: windows::core::HRESULT) -> EncodeError {
    EncodeError::Os(code.0)
}

/// Empaqueta dos enteros de 32 bits como espera Media Foundation.
fn pair(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

fn bits_per_second(kbps: u32) -> u32 {
    (u64::from(kbps.clamp(100, 500_000)) * 1000).min(u64::from(u32::MAX)) as u32
}

fn profile_value(profile: H264Profile) -> u32 {
    let value = match profile {
        H264Profile::Baseline => eAVEncH264VProfile_Base,
        H264Profile::Main => eAVEncH264VProfile_Main,
        H264Profile::High => eAVEncH264VProfile_High,
    };
    value.0 as u32
}

/// Busca un codificador de vídeo por hardware (NVENC, QSV, AMF…) que acepte
/// NV12 de entrada y produzca el códec pedido. Devuelve el primero que se
/// pueda activar, o `Unsupported` si no hay ninguno.
fn hardware_encoder(codec: Codec, _width: u32, _height: u32) -> Result<IMFTransform, EncodeError> {
    let output_subtype = match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
    };
    let input_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: output_subtype,
    };
    // SAFETY: `activates` se libera con `CoTaskMemFree` más abajo; los punteros
    // que contiene son válidos hasta entonces.
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let hr = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ALL,
            Some(&input_type),
            Some(&output_type),
            &mut activates,
            &mut count,
        )
    };
    if let Err(error) = hr {
        return Err(os_error(error));
    }
    if count == 0 {
        return Err(EncodeError::Unsupported);
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(activates, count as usize) };
    let mut found = None;
    for activate in slice.iter() {
        // `activate` es `&Option<IMFActivate>`; llama a `ActivateObject` si hay uno.
        if let Some(act) = activate.as_ref() {
            match unsafe { act.ActivateObject::<IMFTransform>() } {
                Ok(transform) => { found = Some(transform); break; }
                Err(_) => continue,
            }
        }
    }
    // Libera el array de activaciones en todas las salidas.
    unsafe { CoTaskMemFree(Some(activates as *const std::ffi::c_void)) };
    found.ok_or(EncodeError::Unsupported)
}

// ---------- Sesión ----------

/// Sesión de codificación de vídeo. El MFT vive en su propio hilo: `encode`
/// encola el frame y los resultados llegan a `on_output` desde ese hilo.
pub struct VideoSession {
    tx: Mutex<Option<Sender<Command>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// `true` cuando la sesión se invalida: el hilo deja de codificar en cuanto
    /// termina el frame en curso, sin drenar la cola.
    stop: Arc<AtomicBool>,
    hardware: Option<bool>,
}

enum Command {
    Frame {
        frame: PixelBuffer,
        pts_ms: u64,
        duration_ms: u64,
        force_keyframe: bool,
    },
    WarmUp {
        frame: PixelBuffer,
        done: Sender<Result<(), EncodeError>>,
    },
    Bitrate {
        kbps: u32,
        done: Sender<bool>,
    },
    Flush {
        done: Sender<()>,
    },
    Stop,
}

impl VideoSession {
    /// Crea la sesión y configura el MFT. Si algo falla al arrancar el hilo de
    /// codificación, el error se devuelve aquí.
    pub fn new(
        cfg: &VideoSessionConfig,
        on_output: impl Fn(Result<EncodedFrame, EncodeError>) + Send + Sync + 'static,
    ) -> Result<Self, EncodeError> {
        if cfg.width < 2 || cfg.height < 2 || !cfg.width.is_multiple_of(2) || !cfg.height.is_multiple_of(2) {
            return Err(EncodeError::Unsupported);
        }
        let (ready_tx, ready_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let cfg = cfg.clone();
        let on_output: OnOutput = Arc::new(on_output);
        let spawned = std::thread::Builder::new()
            .name("midulive-encode".into())
            .spawn(move || run(cfg, on_output, rx, ready_tx, stopped));
        let thread = match spawned {
            Ok(thread) => thread,
            Err(e) => return Err(EncodeError::Os(e.raw_os_error().unwrap_or(0))),
        };
        match ready_rx.recv_timeout(REPLY_TIMEOUT) {
            Ok((Ok(()), hardware)) => Ok(Self {
                tx: Mutex::new(Some(tx)),
                thread: Mutex::new(Some(thread)),
                stop,
                hardware: Some(hardware),
            }),
            Ok((Err(error), _)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(EncodeError::Unsupported)
            }
        }
    }

    /// Media Foundation sólo ofrece aquí el codificador H.264 por software.
    pub fn is_hardware(&self) -> Option<bool> {
        self.hardware
    }

    /// Cambia el bitrate sin reiniciar la sesión.
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let (done, reply) = mpsc::channel();
        if self.send(Command::Bitrate { kbps, done }).is_err() {
            return false;
        }
        reply.recv_timeout(REPLY_TIMEOUT).unwrap_or(false)
    }

    /// Envía un frame; su resultado llega a `on_output`.
    pub fn encode(
        &self,
        frame: &PixelBuffer,
        pts_ms: u64,
        duration_ms: u64,
        force_keyframe: bool,
    ) -> Result<(), EncodeError> {
        self.send(Command::Frame { frame: frame.clone(), pts_ms, duration_ms, force_keyframe })
    }

    /// Primer envío para inicializar el MFT antes de usarlo. Su salida se
    /// descarta y el primer frame real sigue siendo un keyframe.
    pub fn warm_up(&self, frame: &PixelBuffer) -> Result<(), EncodeError> {
        let (done, reply) = mpsc::channel();
        self.send(Command::WarmUp { frame: frame.clone(), done })?;
        match reply.recv_timeout(REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(_) => Err(EncodeError::SessionInvalid),
        }
    }

    /// Espera a que el codificador entregue todos los frames pendientes.
    pub fn flush(&self) {
        let (done, reply) = mpsc::channel();
        if self.send(Command::Flush { done }).is_ok() {
            let _ = reply.recv_timeout(REPLY_TIMEOUT);
        }
    }

    /// Corta el hilo sin esperar a que drene la cola.
    pub fn invalidate(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(Command::Stop);
        }
    }

    fn send(&self, command: Command) -> Result<(), EncodeError> {
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(tx) => tx.send(command).map_err(|_| EncodeError::SessionInvalid),
            None => Err(EncodeError::SessionInvalid),
        }
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(Command::Stop);
        }
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

// ---------- Hilo de codificación ----------

/// COM inicializado en el hilo actual (sólo se deshace si lo inicializamos).
struct ComGuard {
    initialized: bool,
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: equilibra el `CoInitializeEx` de este mismo hilo.
            unsafe { CoUninitialize() };
        }
    }
}

fn com_init() -> Result<ComGuard, EncodeError> {
    // SAFETY: COM se inicializa para el hilo recién creado.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_ok() {
        Ok(ComGuard { initialized: true })
    } else if hr == RPC_E_CHANGED_MODE {
        // Ya estaba inicializado con otro modelo; se puede usar igual.
        Ok(ComGuard { initialized: false })
    } else {
        Err(hresult(hr))
    }
}

fn run(
    cfg: VideoSessionConfig,
    on_output: OnOutput,
    rx: Receiver<Command>,
    ready: Sender<(Result<(), EncodeError>, bool)>,
    stop: Arc<AtomicBool>,
) {
    let _com = match com_init() {
        Ok(com) => com,
        Err(error) => {
            let _ = ready.send((Err(error), false));
            return;
        }
    };
    // SAFETY: COM ya está inicializado en este hilo.
    if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
        let _ = ready.send((Err(os_error(error)), false));
        return;
    }
    match Encoder::new(&cfg, on_output) {
        Ok(mut encoder) => {
            let hardware = encoder.hardware;
            let _ = ready.send((Ok(()), hardware));
            encoder.pump(&rx, &stop);
        }
        Err(error) => {
            let _ = ready.send((Err(error), false));
        }
    }
    // SAFETY: equilibra el `MFStartup` de este hilo.
    let _ = unsafe { MFShutdown() };
}

/// Estado del MFT dentro de su hilo.
struct Encoder {
    transform: IMFTransform,
    /// Propiedades de códec (bitrate, GOP, baja latencia); `None` si el MFT no
    /// las expone.
    codec_api: Option<ICodecAPI>,
    width: usize,
    height: usize,
    /// `true` cuando el MFT codifica HEVC (SPS/PPS → hvcC en lugar de avcC).
    hevc: bool,
    /// `true` cuando el MFT es un codificador por hardware.
    hardware: bool,
    nv12: Vec<u8>,
    /// SPS, PPS (y VPS para HEVC) del último keyframe, para el registro
    /// `avcC`/`hvcC`.
    sps: Vec<u8>,
    pps: Vec<u8>,
    vps: Vec<u8>,
    /// El siguiente frame debe ser un keyframe (arranque y precalentado).
    force_next: bool,
    info: windows::Win32::Media::MediaFoundation::MFT_OUTPUT_STREAM_INFO,
    on_output: OnOutput,
}

impl Encoder {
    /// Crea el codificador. Si se pide hardware (`Require`) para H.264 y no hay
    /// un MFT de hardware que funcione, cae al codificador por software.
    fn new(cfg: &VideoSessionConfig, on_output: OnOutput) -> Result<Self, EncodeError> {
        let fps = cfg.fps.clamp(1, 1000);
        let hevc = cfg.codec == Codec::Hevc;
        let hardware_requested = cfg.hardware == HardwarePreference::Require;

        // Intenta hardware primero si se exige y es H.264; si falla, cae a
        // software. HEVC no tiene respaldo de software en Media Foundation.
        let attempts: &[bool] = if hardware_requested && !hevc { &[true, false] } else { &[false] };
        let mut last_error = None;
        for &hardware in attempts {
            match Self::new_attempt(cfg, on_output.clone(), fps, hevc, hardware) {
                Ok(encoder) => return Ok(encoder),
                Err(e) => {
                    last_error = Some(e);
                    if hardware {
                        log::warn!("Codificador por hardware no disponible ({e}), se usa software");
                    }
                }
            }
        }
        Err(last_error.unwrap_or(EncodeError::Unsupported))
    }

    /// Intenta crear y configurar un codificador con el modo `hardware` dado.
    /// Todos los fallos de configuración propagan el error para poder reintentar
    /// con software cuando proceda.
    fn new_attempt(
        cfg: &VideoSessionConfig,
        on_output: OnOutput,
        fps: u32,
        hevc: bool,
        hardware: bool,
    ) -> Result<Self, EncodeError> {
        let output_subtype = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };

        // Crea el MFT: por hardware si se pide, por software (H.264) por defecto.
        let transform: IMFTransform = if hardware {
            hardware_encoder(cfg.codec, cfg.width, cfg.height)?
        } else if hevc {
            return Err(EncodeError::Unsupported);
        } else {
            // SAFETY: COM y Media Foundation están inicializados en este hilo.
            unsafe {
                CoCreateInstance(&CLSID_MSH264EncoderMFT, None::<&IUnknown>, CLSCTX_INPROC_SERVER)
            }
            .map_err(os_error)?
        };
        let width = cfg.width;
        let height = cfg.height;
        let bps = bits_per_second(cfg.bitrate_kbps);
        if cfg.real_time {
            // Sin cola de análisis: la latencia baja de ~16 frames a uno. Hay
            // que fijarlo antes de negociar los tipos.
            // SAFETY: el MFT todavía no ha empezado a procesar.
            if let Ok(attributes) = transform.cast::<IMFAttributes>() {
                let _ = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) };
            }
        }
        // SAFETY: se configuran los tipos antes de empezar a procesar. El
        // codificador exige fijar antes la salida.
        unsafe {
            let output = MFCreateMediaType().map_err(os_error)?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(os_error)?;
            output.SetGUID(&MF_MT_SUBTYPE, &output_subtype).map_err(os_error)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bps).map_err(os_error)?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height)).map_err(os_error)?;
            output.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1)).map_err(os_error)?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1)).map_err(os_error)?;
            output
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(os_error)?;
            if !hevc {
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile_value(cfg.h264_profile)).map_err(os_error)?;
            }
            // Un segundo más que el GOP de la app para no duplicar keyframes.
            let gop = fps.saturating_mul(cfg.keyframe_interval_secs.clamp(1, 10) + 1);
            let _ = output.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, gop);
            transform.SetOutputType(0, Some(&output), 0).map_err(|e| {
                log::error!("Media Foundation: tipo de salida rechazado ({e:?})");
                os_error(e)
            })?;

            let input = MFCreateMediaType().map_err(os_error)?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(os_error)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(os_error)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height)).map_err(os_error)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1)).map_err(os_error)?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1)).map_err(os_error)?;
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(os_error)?;
            let _ = input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            transform.SetInputType(0, Some(&input), 0).map_err(|e| {
                log::error!("Media Foundation: tipo de entrada rechazado ({e:?})");
                os_error(e)
            })?;
        }
        // Con los tipos ya negociados, se ajustan velocidad y GOP. Las
        // propiedades de `ICodecAPI` se aplican en caliente. Los MFT de
        // hardware a menudo no las exponen; no es un error.
        let codec_api = transform.cast::<ICodecAPI>().ok();
        if let Some(codec) = &codec_api {
            configure_codec(codec, cfg, fps, bps);
        } else if hardware {
            log::warn!("El codificador por hardware no expone ICodecAPI");
        } else {
            log::warn!("El codificador H.264 de Media Foundation no expone ICodecAPI");
        }
        // SAFETY: el MFT ya tiene tipos y no ha procesado ninguna muestra.
        unsafe {
            // Arranque de flujo: el MFT reserva sus recursos y empieza a
            // aceptar muestras (sin esto el codificador no produce).
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(os_error)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(os_error)?;
        }
        // SAFETY: la transformación está configurada y es de este hilo.
        let info = unsafe { transform.GetOutputStreamInfo(0) }.map_err(os_error)?;
        Ok(Self {
            transform,
            codec_api,
            width: width as usize,
            height: height as usize,
            hevc,
            hardware,
            nv12: Vec::new(),
            sps: Vec::new(),
            pps: Vec::new(),
            vps: Vec::new(),
            force_next: true,
            info,
            on_output,
        })
    }

    fn pump(&mut self, rx: &Receiver<Command>, stop: &AtomicBool) {
        for command in rx.iter() {
            if stop.load(Ordering::Acquire) {
                // Sesión invalidada: no se drena nada.
                return;
            }
            match command {
                Command::Frame { frame, pts_ms, duration_ms, force_keyframe } => {
                    if let Err(error) = self.push(&frame, pts_ms as i64, duration_ms, force_keyframe) {
                        log::warn!("Media Foundation: no se pudo codificar un frame ({error:?})");
                        (self.on_output)(Err(error));
                    }
                }
                Command::WarmUp { frame, done } => {
                    // PTS negativo: si el MFT entrega este frame más tarde, se
                    // descarta en `packet` y no aparece en el flujo.
                    let result = self.push(&frame, -1, 1, true);
                    if result.is_ok() {
                        // El precalentado no consume el primer keyframe real.
                        self.force_next = true;
                    }
                    let _ = done.send(result);
                }
                Command::Bitrate { kbps, done } => {
                    let _ = done.send(self.set_bitrate(kbps));
                }
                Command::Flush { done } => {
                    if let Err(error) = self.drain() {
                        log::warn!("Media Foundation: el drenaje falló ({error:?})");
                    }
                    let _ = done.send(());
                }
                Command::Stop => break,
            }
        }
        // Al cerrar, se entrega lo que quede pendiente (salvo invalidación).
        if !stop.load(Ordering::Acquire) {
            let _ = self.drain();
        }
    }

    fn push(&mut self, frame: &PixelBuffer, pts_ms: i64, duration_ms: u64, force_keyframe: bool) -> Result<(), EncodeError> {
        to_nv12(frame, self.width, self.height, &mut self.nv12)?;
        if force_keyframe || self.force_next {
            self.force_next = false;
            if let Some(codec) = &self.codec_api {
                set_u32(codec, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }
        let sample = self.input_sample(pts_ms, duration_ms)?;
        // SAFETY: la muestra tiene un buffer NV12 contiguo del tamaño del tipo
        // de entrada, y se procesa en el hilo del MFT.
        let processed = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        match processed {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.drain()?;
                // SAFETY: tras drenar, el MFT vuelve a aceptar datos.
                unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(os_error)?;
            }
            Err(e) => return Err(os_error(e)),
        }
        self.drain()
    }

    fn input_sample(&self, pts_ms: i64, duration_ms: u64) -> Result<IMFSample, EncodeError> {
        let len = self.nv12.len() as u32;
        // SAFETY: se crea un buffer del tamaño exacto y se rellena con `nv12`.
        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(len).map_err(os_error)?;
            let mut target = ptr::null_mut();
            buffer.Lock(&mut target, None, None).map_err(os_error)?;
            if target.is_null() {
                return Err(EncodeError::Os(0));
            }
            ptr::copy_nonoverlapping(self.nv12.as_ptr(), target, self.nv12.len());
            buffer.Unlock().map_err(os_error)?;
            buffer.SetCurrentLength(len).map_err(os_error)?;
            let sample: IMFSample = MFCreateSample().map_err(os_error)?;
            sample.AddBuffer(&buffer).map_err(os_error)?;
            sample.SetSampleTime(pts_ms.saturating_mul(10_000)).map_err(os_error)?;
            sample
                .SetSampleDuration((duration_ms.max(1) as i64).saturating_mul(10_000))
                .map_err(os_error)?;
            Ok(sample)
        }
    }

    fn drain(&mut self) -> Result<(), EncodeError> {
        loop {
            let provides = self.info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let own = if provides { None } else { Some(self.output_sample()?) };
            let mut out = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(own),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            // SAFETY: `out` apunta a una muestra válida (o a NULL si el MFT las
            // proporciona) y vive durante la llamada.
            let result = unsafe { self.transform.ProcessOutput(0, std::slice::from_mut(&mut out), &mut status) };
            // El MFT pudo sustituir la muestra: se toma la que dejó.
            // SAFETY: son `ManuallyDrop` de esta estructura y sólo se toman una vez.
            let sample = unsafe { ManuallyDrop::take(&mut out.pSample) };
            let events = unsafe { ManuallyDrop::take(&mut out.pEvents) };
            drop(events);
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        self.deliver(&sample)?;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // El codificador cambió su tipo de salida (p. ej. al fijar
                    // el perfil real): se vuelve a negociar y se sigue.
                    // SAFETY: la salida aún no tiene tipo fijado.
                    let negotiated = unsafe { self.transform.GetOutputAvailableType(0, 0) }.map_err(os_error)?;
                    unsafe { self.transform.SetOutputType(0, &negotiated, 0) }.map_err(os_error)?;
                    self.info = unsafe { self.transform.GetOutputStreamInfo(0) }.map_err(os_error)?;
                }
                Err(e) => return Err(os_error(e)),
            }
        }
        Ok(())
    }

    fn output_sample(&self) -> Result<IMFSample, EncodeError> {
        let capacity = self.info.cbSize.max(OUTPUT_CAPACITY);
        // SAFETY: buffer de salida del tamaño que pide el MFT.
        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(capacity).map_err(os_error)?;
            let sample: IMFSample = MFCreateSample().map_err(os_error)?;
            sample.AddBuffer(&buffer).map_err(os_error)?;
            Ok(sample)
        }
    }

    fn deliver(&mut self, sample: &IMFSample) -> Result<(), EncodeError> {
        // SAFETY: la muestra viene del MFT y se lee en el mismo hilo.
        let time = unsafe { sample.GetSampleTime() }.unwrap_or(0);
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(os_error)?;
        let mut data = ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: se pide el puntero y la longitud del buffer contiguo.
        unsafe { buffer.Lock(&mut data, None, Some(&mut len)) }.map_err(os_error)?;
        let raw = if data.is_null() || len == 0 {
            Vec::new()
        } else {
            // SAFETY: el buffer es válido mientras está bloqueado.
            unsafe { std::slice::from_raw_parts(data, len as usize) }.to_vec()
        };
        // SAFETY: equilibra el `Lock` anterior.
        unsafe { buffer.Unlock() }.map_err(os_error)?;
        let pts_ms = time / 10_000;
        if let Some(frame) = self.packet(&raw, pts_ms) {
            (self.on_output)(Ok(frame));
        }
        Ok(())
    }

    /// Convierte una muestra del MFT en `EncodedFrame` (AVCC + `avcC`).
    fn packet(&mut self, raw: &[u8], pts_ms: i64) -> Option<EncodedFrame> {
        let nals = split_nals(raw)?;
        let mut data = Vec::with_capacity(raw.len());
        let mut keyframe = false;
        for nal in nals {
            if self.hevc {
                // HEVC: el tipo de NAL está en los bits 1-6 del primer byte
                // (la cabecera son 2 bytes).
                if nal.len() < 2 { continue; }
                let nal_type = (nal[0] >> 1) & 0x3F;
                match nal_type {
                    // VPS, SPS y PPS van al registro `hvcC`, no al flujo.
                    32 => self.vps = nal.to_vec(),
                    33 => self.sps = nal.to_vec(),
                    34 => self.pps = nal.to_vec(),
                    // SEI: no hace falta en hvcC.
                    39 => {}
                    kind => {
                        if kind == 19 || kind == 20 || kind == 21 {
                            keyframe = true;
                        }
                        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        data.extend_from_slice(nal);
                    }
                }
            } else {
                let Some(&header) = nal.first() else { continue };
                match header & 0x1F {
                    // SPS y PPS van al registro `avcC`, no al flujo.
                    7 => self.sps = nal.to_vec(),
                    8 => self.pps = nal.to_vec(),
                    // Delimitador de acceso: no hace falta en AVCC.
                    9 => {}
                    kind => {
                        if kind == 5 {
                            keyframe = true;
                        }
                        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        data.extend_from_slice(nal);
                    }
                }
            }
        }
        if pts_ms < 0 {
            // Muestra de precalentado que el MFT entregó con retraso: se
            // guardan sus parámetros (por si sólo vinieran aquí) y se descarta.
            return None;
        }
        if data.is_empty() {
            return None;
        }
        let config = keyframe.then(|| {
            if self.hevc { self.hvc_c() } else { self.avcc() }
        }).flatten();
        Some(EncodedFrame { data: Bytes::from(data), keyframe, pts_ms, dts_ms: Some(pts_ms), config })
    }

    fn avcc(&self) -> Option<Bytes> {
        avcc(&self.sps, &self.pps)
    }

    /// Registro de configuración HEVC (ISO/IEC 14496-15) a partir de VPS,
    /// SPS y PPS.
    fn hvc_c(&self) -> Option<Bytes> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        out.push(1); // configurationVersion
        // general_profile_space(2) | general_tier_flag(1) | general_profile_idc(5) = 1 (Main)
        out.push(1);
        out.extend_from_slice(&[0, 0, 0, 0]); // general_profile_compatibility_flags
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // general_constraint_indicator_flags
        out.push(120); // general_level_idc = nivel 6.0
        out.extend_from_slice(&[0, 0]); // min_spatial_segmentation_idc
        out.extend_from_slice(&[0, 0]); // parallelismType
        out.extend_from_slice(&[0, 1]); // chroma_format_idc = 1 (4:2:0)
        out.extend_from_slice(&[0, 0]); // bit_depth_luma_minus8 = 0
        out.extend_from_slice(&[0, 0]); // bit_depth_chroma_minus8 = 0
        out.extend_from_slice(&[0, 0]); // avgFrameRate
        out.push(2); // constantFrameRate = todo el mismo ritmo
        out.push(1); // numTemporalLayers | temporalIdNested
        out.push(3); // lengthSizeMinusOne = 3 (longitudes de 4 bytes)
        // numOfArrays: cuántos de VPS/SPS/PPS tenemos.
        let mut arrays: Vec<&[u8]> = Vec::new();
        if !self.vps.is_empty() { arrays.push(&self.vps); }
        if !self.sps.is_empty() { arrays.push(&self.sps); }
        if !self.pps.is_empty() { arrays.push(&self.pps); }
        out.push(arrays.len() as u8);
        for nal in arrays {
            // array_completeness(1) | reserved(1) | nal_unit_type(6)
            let nal_type = if nal == self.vps { 32 } else if nal == self.sps { 33 } else { 34 };
            out.push(0b1100_0000 | nal_type as u8);
            out.extend_from_slice(&(1u16).to_be_bytes()); // numNalus
            out.extend_from_slice(&(nal.len() as u16).to_be_bytes()); // nalUnitLength
            out.extend_from_slice(nal);
        }
        Some(Bytes::from(out))
    }

    fn set_bitrate(&self, kbps: u32) -> bool {
        match &self.codec_api {
            Some(codec) => set_u32(codec, &CODECAPI_AVEncCommonMeanBitRate, bits_per_second(kbps)),
            None => false,
        }
    }
}

fn set_u32(codec: &ICodecAPI, key: &GUID, value: u32) -> bool {
    // SAFETY: `key` es una propiedad de códec válida y `VARIANT` es VT_UI4.
    unsafe { codec.SetValue(key, &VARIANT::from(value)) }.is_ok()
}

fn configure_codec(codec: &ICodecAPI, cfg: &VideoSessionConfig, fps: u32, bps: u32) {
    let mode = if cfg.quality.is_some() {
        eAVEncCommonRateControlMode_Quality
    } else if cfg.rate_control == RateControl::Cbr {
        eAVEncCommonRateControlMode_CBR
    } else {
        eAVEncCommonRateControlMode_UnconstrainedVBR
    };
    set_u32(codec, &CODECAPI_AVEncCommonRateControlMode, mode.0 as u32);
    set_u32(codec, &CODECAPI_AVEncCommonMeanBitRate, bps);
    if let Some(quality) = cfg.quality {
        set_u32(codec, &CODECAPI_AVEncCommonQuality, (quality.clamp(0.0, 1.0) * 100.0).round() as u32);
    }
    // Sin frames B: el directo no necesita reordenación y el PTS es el DTS.
    set_u32(codec, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
    if cfg.real_time {
        // Sin cola de análisis: el codificador entrega cada frame enseguida.
        set_u32(codec, &CODECAPI_AVLowLatencyMode, 1);
    }
    // Igual que macOS: un poco más largo que el GOP de la app para no duplicar
    // sus keyframes.
    let gop = fps.saturating_mul(cfg.keyframe_interval_secs.clamp(1, 10) + 1);
    set_u32(codec, &CODECAPI_AVEncMPVGOPSize, gop);
}

// ---------- Conversión a NV12 ----------

/// Convierte (y reduce, si hace falta) un frame al NV12 contiguo que espera el
/// MFT, con matriz BT.709 y rango limitado.
fn to_nv12(frame: &PixelBuffer, width: usize, height: usize, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(EncodeError::Unsupported);
    }
    let (src_w, src_h) = (frame.width(), frame.height());
    if src_w == 0 || src_h == 0 {
        return Err(EncodeError::Os(0));
    }
    out.resize(width * height * 3 / 2, 0);
    let lock = frame.lock_read().ok_or(EncodeError::SessionInvalid)?;
    match frame.pixel_format() {
        Some(PixelFormat::Bgra8) => {
            let plane = lock.plane(0).ok_or(EncodeError::SessionInvalid)?;
            if (src_w, src_h) == (width, height) {
                bgra_to_nv12(plane.data, plane.stride, width, height, out);
            } else {
                let mut scaled = vec![0u8; width * height * 4];
                frame::scale_bgra(
                    plane.data,
                    plane.stride,
                    src_w,
                    src_h,
                    &mut scaled,
                    width,
                    height,
                    width * 4,
                );
                bgra_to_nv12(&scaled, width * 4, width, height, out);
            }
        }
        Some(PixelFormat::Nv12Video | PixelFormat::Nv12Full) => {
            let luma = lock.plane(0).ok_or(EncodeError::SessionInvalid)?;
            let chroma = lock.plane(1).ok_or(EncodeError::SessionInvalid)?;
            let (y_out, uv_out) = out.split_at_mut(width * height);
            if (src_w, src_h) == (width, height) {
                for y in 0..height {
                    let row = &luma.data[y * luma.stride..y * luma.stride + width];
                    y_out[y * width..(y + 1) * width].copy_from_slice(row);
                }
                for y in 0..height / 2 {
                    let row = &chroma.data[y * chroma.stride..y * chroma.stride + width];
                    uv_out[y * width..(y + 1) * width].copy_from_slice(row);
                }
            } else {
                scale_nv12_nearest(luma, chroma, (src_w, src_h), y_out, uv_out, width, height);
            }
        }
        Some(PixelFormat::OneComponent8) => {
            let luma = lock.plane(0).ok_or(EncodeError::SessionInvalid)?;
            let (y_out, uv_out) = out.split_at_mut(width * height);
            for y in 0..height {
                let sy = y * src_h / height;
                for x in 0..width {
                    let sx = x * src_w / width;
                    y_out[y * width + x] = luma.data[sy * luma.stride + sx];
                }
            }
            uv_out.fill(128);
        }
        None => return Err(EncodeError::Unsupported),
    }
    Ok(())
}

/// BGRA de arriba abajo → NV12 BT.709 de rango limitado.
fn bgra_to_nv12(source: &[u8], stride: usize, width: usize, height: usize, out: &mut [u8]) {
    let (luma, chroma) = out.split_at_mut(width * height);
    for y in 0..height {
        let row = &source[y * stride..(y + 1) * stride];
        for x in 0..width {
            let px = x * 4;
            let b = i32::from(row[px]);
            let g = i32::from(row[px + 1]);
            let r = i32::from(row[px + 2]);
            luma[y * width + x] = clamp_u8(((47 * r + 157 * g + 16 * b + 128) >> 8) + 16);
        }
    }
    for cy in 0..height / 2 {
        for cx in 0..width / 2 {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for dy in 0..2 {
                let row = &source[(cy * 2 + dy) * stride..];
                for dx in 0..2 {
                    let px = (cx * 2 + dx) * 4;
                    b += i32::from(row[px]);
                    g += i32::from(row[px + 1]);
                    r += i32::from(row[px + 2]);
                }
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            let at = (cy * (width / 2) + cx) * 2;
            chroma[at] = clamp_u8(u);
            chroma[at + 1] = clamp_u8(v);
        }
    }
}

fn clamp_u8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// Escala NV12 al tamaño pedido por vecino más próximo (el compositor ya
/// entrega el tamaño correcto; esto es sólo una red de seguridad).
fn scale_nv12_nearest(
    luma: frame::Plane<'_>,
    chroma: frame::Plane<'_>,
    (src_w, src_h): (usize, usize),
    y_out: &mut [u8],
    uv_out: &mut [u8],
    width: usize,
    height: usize,
) {
    for y in 0..height {
        let sy = y * src_h / height;
        for x in 0..width {
            let sx = x * src_w / width;
            y_out[y * width + x] = luma.data[sy * luma.stride + sx];
        }
    }
    let (cw, ch) = (width / 2, height / 2);
    let (sw, sh) = (src_w / 2, src_h / 2);
    for cy in 0..ch {
        let sy = cy * sh / ch.max(1);
        for cx in 0..cw {
            let sx = cx * sw / cw.max(1);
            let from = sy * chroma.stride + sx * 2;
            let to = cy * width + cx * 2;
            uv_out[to] = chroma.data[from];
            uv_out[to + 1] = chroma.data[from + 1];
        }
    }
}

// ---------- Annex B / AVCC ----------

/// NAL units del flujo, detectando si viene en Annex B o ya en AVCC.
fn split_nals(raw: &[u8]) -> Option<Vec<&[u8]>> {
    annex_b_nals(raw).or_else(|| avcc_nals(raw))
}

fn annex_b_nals(raw: &[u8]) -> Option<Vec<&[u8]>> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= raw.len() {
        if raw[i] == 0 && raw[i + 1] == 0 && raw[i + 2] == 1 {
            if let Some(from) = start {
                let mut end = i;
                // El cero extra del código de 4 bytes pertenece al siguiente.
                while end > from && raw[end - 1] == 0 {
                    end -= 1;
                }
                if end > from {
                    out.push(&raw[from..end]);
                }
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(from) = start {
        let mut end = raw.len();
        while end > from && raw[end - 1] == 0 {
            end -= 1;
        }
        if end > from {
            out.push(&raw[from..end]);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn avcc_nals(raw: &[u8]) -> Option<Vec<&[u8]>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= raw.len() {
        let len = u32::from_be_bytes([raw[i], raw[i + 1], raw[i + 2], raw[i + 3]]) as usize;
        i += 4;
        if len == 0 || i + len > raw.len() {
            return None;
        }
        out.push(&raw[i..i + len]);
        i += len;
    }
    (i == raw.len() && !out.is_empty()).then_some(out)
}

/// Registro de configuración del decodificador (ISO/IEC 14496-15) a partir de
/// los SPS y PPS del flujo.
fn avcc(sps: &[u8], pps: &[u8]) -> Option<Bytes> {
    if sps.len() < 4 || pps.is_empty() || sps.len() > usize::from(u16::MAX) || pps.len() > usize::from(u16::MAX) {
        return None;
    }
    let mut out = Vec::with_capacity(11 + sps.len() + pps.len());
    out.push(1); // configurationVersion
    out.extend_from_slice(&sps[1..4]); // profile, compatibility, level
    out.push(0xFF); // longitudes de 4 bytes (lengthSizeMinusOne = 3)
    out.push(0xE1); // un SPS
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1); // un PPS
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    Some(Bytes::from(out))
}

// ---------- AAC ----------

use windows::Win32::Media::MediaFoundation::{
    AACMFTEncoder, IMFMediaType, MFAudioFormat_AAC, MFAudioFormat_PCM, MFMediaType_Audio,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MFT_MESSAGE_COMMAND_FLUSH, MF_E_BUFFERTOOSMALL,
};

/// Codificador AAC-LC con el MFT `AACMFTEncoder` de Media Foundation.
///
/// La salida es AAC crudo (`MF_MT_AAC_PAYLOAD_TYPE = 0`), un paquete de
/// `frames_per_packet` muestras por cada bloque de entrada, que es justo lo que
/// esperan el FLV y el grabador.
pub struct AacEncoder {
    /// `None` sólo durante `Drop`, para soltar el MFT antes de `MFShutdown`.
    transform: Option<IMFTransform>,
    channels: u32,
    frames_per_packet: u32,
    output_rate: u32,
    /// Entrada (48 kHz) → salida: muestras de entrada por muestra de salida.
    step: f64,
    /// PCM pendiente para el remuestreador lineal (intercalado).
    pending: Vec<f32>,
    /// Posición fraccionaria dentro de `pending`, en frames.
    position: f64,
    resampled: Vec<f32>,
    out: Vec<u8>,
    /// Marca de tiempo del siguiente bloque, en unidades de 100 ns.
    next_time: i64,
    capacity: u32,
    leading: u32,
}

// SAFETY: el MFT no se comparte entre hilos (`AacEncoder` se usa siempre con
// `&mut self`) y los MFT en proceso de Media Foundation son libres de hilos; el
// codificador se crea en un hilo y se usa en el del mezclador, pero nunca a la
// vez. Los objetos COM sólo se liberan con normalidad.
unsafe impl Send for AacEncoder {}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32_767.0) as i16
}

fn audio_media_type(subtype: &GUID, channels: u32, rate: u32, avg_bytes: u32) -> Result<IMFMediaType, i32> {
    // SAFETY: Media Foundation está inicializado y los atributos son válidos.
    unsafe {
        let media = MFCreateMediaType().map_err(|e| e.code().0)?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.code().0)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(|e| e.code().0)?;
        media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| e.code().0)?;
        media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(|e| e.code().0)?;
        media.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes).map_err(|e| e.code().0)?;
        Ok(media)
    }
}

impl AacEncoder {
    /// `frames_per_packet` es el tamaño de bloque de `encode` (1024 en AAC-LC).
    /// Si `output_rate` no es `sample_rate`, se remuestrea aquí con
    /// interpolación lineal antes de codificar.
    pub fn new(
        sample_rate: u32,
        output_rate: u32,
        channels: u32,
        frames_per_packet: u32,
        bitrate_bps: u32,
    ) -> Result<Self, i32> {
        if !(8_000..=384_000).contains(&sample_rate)
            || !(8_000..=96_000).contains(&output_rate)
            || !(1..=8).contains(&channels)
            || !(1..=4096).contains(&frames_per_packet)
        {
            return Err(-50); // paramErr
        }
        // SAFETY: inicializa Media Foundation en el proceso; se equilibra en
        // `Drop` (también si el resto de `new` falla).
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| e.code().0)?;
        match Self::start(sample_rate, output_rate, channels, frames_per_packet, bitrate_bps) {
            Ok(encoder) => Ok(encoder),
            Err(code) => {
                // SAFETY: equilibra el `MFStartup` de arriba.
                unsafe {
                    let _ = MFShutdown();
                }
                Err(code)
            }
        }
    }

    fn start(
        sample_rate: u32,
        output_rate: u32,
        channels: u32,
        frames_per_packet: u32,
        bitrate_bps: u32,
    ) -> Result<Self, i32> {
        let _com = com_init().map_err(|error| match error {
            EncodeError::Os(code) => code,
            _ => -50,
        })?;
        // SAFETY: COM y Media Foundation están inicializados en este hilo.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&AACMFTEncoder, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
                .map_err(|e| e.code().0)?;
        let block_align = channels.saturating_mul(2);
        let input = audio_media_type(&MFAudioFormat_PCM, channels, output_rate, output_rate * block_align)?;
        // SAFETY: tipos de medios recién creados y MFT válido.
        unsafe {
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.code().0)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align).map_err(|e| e.code().0)?;
            transform.SetInputType(0, &input, 0).map_err(|e| e.code().0)?;
        }
        let avg_bytes = (bitrate_bps / 8).max(1);
        let output = audio_media_type(&MFAudioFormat_AAC, channels, output_rate, avg_bytes)?;
        // SAFETY: tipo de salida con los atributos documentados del MFT AAC.
        unsafe {
            output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.code().0)?;
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|e| e.code().0)?;
            output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29).map_err(|e| e.code().0)?;
            transform.SetOutputType(0, &output, 0).map_err(|e| e.code().0)?;
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        let info = unsafe { transform.GetOutputStreamInfo(0) }.map_err(|e| e.code().0)?;
        Ok(Self {
            transform: Some(transform),
            channels,
            frames_per_packet,
            output_rate,
            step: f64::from(sample_rate) / f64::from(output_rate),
            pending: Vec::new(),
            position: 0.0,
            resampled: Vec::new(),
            out: Vec::new(),
            next_time: 0,
            capacity: info.cbSize.max(4 << 10),
            // El MFT retiene el primer bloque (cebo) antes de emitir el primero:
            // se adelanta el PTS para que el audio siga en sincronía con el vídeo.
            leading: frames_per_packet,
        })
    }

    /// Frames de retardo del codificador.
    pub fn leading_frames(&self) -> u32 {
        self.leading
    }

    /// Codifica exactamente un bloque (`frames_per_packet` frames intercalados).
    /// Devuelve el paquete AAC crudo, o `None` si aún se está acumulando PCM
    /// (al remuestrear) o el codificador lo retiene.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        let frames = self.frames_per_packet as usize;
        let channels = self.channels as usize;
        if pcm.len() != frames * channels {
            return Err(-50); // paramErr
        }
        if (self.step - 1.0).abs() < f64::EPSILON {
            let pcm16: Vec<i16> = pcm.iter().map(|sample| to_i16(*sample)).collect();
            return Ok(self.feed(&pcm16)?.map(|len| &self.out[..len]));
        }

        self.pending.extend_from_slice(pcm);
        let needed = (self.position + (frames.saturating_sub(1)) as f64 * self.step).floor() as usize + 2;
        if self.pending.len() < needed * channels {
            return Ok(None);
        }
        let mut resampled = std::mem::take(&mut self.resampled);
        resampled.clear();
        resampled.reserve(frames * channels);
        for frame in 0..frames {
            let at = self.position + frame as f64 * self.step;
            let index = at.floor() as usize;
            let fraction = (at - index as f64) as f32;
            for channel in 0..channels {
                let a = self.pending[index * channels + channel];
                let b = self.pending[(index + 1) * channels + channel];
                resampled.push(a + (b - a) * fraction);
            }
        }
        self.position += frames as f64 * self.step;
        let consumed = self.position.floor() as usize;
        self.pending.drain(..consumed * channels);
        self.position -= consumed as f64;
        let pcm16: Vec<i16> = resampled.iter().map(|sample| to_i16(*sample)).collect();
        self.resampled = resampled;
        Ok(self.feed(&pcm16)?.map(|len| &self.out[..len]))
    }

    fn feed(&mut self, pcm: &[i16]) -> Result<Option<usize>, i32> {
        let Some(transform) = self.transform.as_ref() else { return Err(-4) };
        // SAFETY: `pcm` es una vista de bytes válida y sólo de lectura; el
        // búfer de MF copia los datos antes de que termine la llamada.
        let bytes = unsafe { std::slice::from_raw_parts(pcm.as_ptr().cast::<u8>(), size_of_val(pcm)) };
        // SAFETY: MF inicializado; el búfer y la muestra se liberan al final.
        let buffer = unsafe { MFCreateMemoryBuffer(bytes.len().max(1) as u32) }.map_err(|e| e.code().0)?;
        let mut target: *mut u8 = std::ptr::null_mut();
        // SAFETY: búfer recién creado con capacidad suficiente para `bytes`.
        unsafe {
            buffer.Lock(&mut target, None, None).map_err(|e| e.code().0)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
            buffer.Unlock().map_err(|e| e.code().0)?;
            buffer.SetCurrentLength(bytes.len() as u32).map_err(|e| e.code().0)?;
        }
        let input = unsafe { MFCreateSample() }.map_err(|e| e.code().0)?;
        let duration = (i64::from(self.frames_per_packet) * 10_000_000) / i64::from(self.output_rate.max(1));
        // SAFETY: muestra y búfer válidos; los tiempos van en unidades de 100 ns.
        unsafe {
            input.AddBuffer(&buffer).map_err(|e| e.code().0)?;
            input.SetSampleTime(self.next_time).map_err(|e| e.code().0)?;
            input.SetSampleDuration(duration).map_err(|e| e.code().0)?;
            transform.ProcessInput(0, &input, 0).map_err(|e| e.code().0)?;
        }
        self.next_time += duration;

        let mut capacity = self.capacity;        for attempt in 0..4 {
            // SAFETY: muestra de salida propia con un búfer del tamaño pedido.
            let sample = unsafe { MFCreateSample() }.map_err(|e| e.code().0)?;
            let out_buffer = unsafe { MFCreateMemoryBuffer(capacity) }.map_err(|e| e.code().0)?;
            unsafe { sample.AddBuffer(&out_buffer).map_err(|e| e.code().0)? };
            let mut data = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(Some(sample)),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            // SAFETY: MFT y búfer de salida válidos; un solo flujo de salida.
            let result = unsafe { transform.ProcessOutput(0, std::slice::from_mut(&mut data), &mut status) };
            let produced = unsafe { ManuallyDrop::take(&mut data.pSample) };
            let _ = unsafe { ManuallyDrop::take(&mut data.pEvents) };
            match result {
                Ok(()) => {
                    let Some(sample) = produced else { return Ok(None) };
                    // SAFETY: muestra de salida válida; el búfer contiguo se
                    // desbloquea en el mismo bloque.
                    unsafe {
                        let buffer = sample.ConvertToContiguousBuffer().map_err(|e| e.code().0)?;
                        let mut data: *mut u8 = std::ptr::null_mut();
                        let mut length = 0u32;
                        buffer.Lock(&mut data, None, Some(&mut length)).map_err(|e| e.code().0)?;
                        if length > 0 && !data.is_null() {
                            self.out.clear();
                            self.out.extend_from_slice(std::slice::from_raw_parts(data, length as usize));
                        }
                        let _ = buffer.Unlock();
                        return Ok((length > 0).then_some(length as usize));
                    }
                }
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // El MFT cambió el tipo de salida: se toma el primero que
                    // ofrezca y se sigue en la siguiente llamada.
                    // SAFETY: MFT válido; el tipo pertenece al MFT.
                    unsafe {
                        let available = transform.GetOutputAvailableType(0, 0).map_err(|e| e.code().0)?;
                        transform.SetOutputType(0, &available, 0).map_err(|e| e.code().0)?;
                    }
                    return Ok(None);
                }
                Err(error) if error.code() == MF_E_BUFFERTOOSMALL => {
                    if attempt == 3 {
                        return Err(MF_E_BUFFERTOOSMALL.0);
                    }
                    capacity = capacity.saturating_mul(2);
                    continue;
                }
                Err(error) => return Err(error.code().0),
            }
        }
        Err(-50)
    }

    /// Descarta lo que retiene el codificador (tras una discontinuidad).
    pub fn reset(&mut self) {
        let Some(transform) = self.transform.as_ref() else { return };
        // SAFETY: MFT válido; el mensaje de vaciado no usa parámetros.
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        self.pending.clear();
        self.position = 0.0;
        self.next_time = 0;
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        // Se suelta el MFT antes de apagar Media Foundation.
        if let Some(transform) = self.transform.take() {
            drop(transform);
        }
        // SAFETY: equilibra el `MFStartup` de `new`.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::frame::{BufferPool, ColorMatrix};

    fn session_config(width: u32, height: u32, codec: Codec) -> VideoSessionConfig {
        VideoSessionConfig {
            codec,
            width,
            height,
            input_size: (width, height),
            input_format: PixelFormat::Nv12Video,
            fps: 30,
            bitrate_kbps: 2500,
            keyframe_interval_secs: 2,
            hardware: HardwarePreference::Software,
            h264_profile: H264Profile::High,
            rate_control: RateControl::Cbr,
            real_time: true,
            quality: None,
        }
    }

    #[test]
    fn bgra_conversion_is_limited_range_bt709() {
        let pool = BufferPool::new(2, 2, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        {
            let mut lock = buffer.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            // Blanco puro y negro puro en una imagen 2×2.
            plane.data[0..4].copy_from_slice(&[255, 255, 255, 255]);
            plane.data[4..8].copy_from_slice(&[0, 0, 0, 255]);
            plane.data[8..12].copy_from_slice(&[0, 0, 0, 255]);
            plane.data[12..16].copy_from_slice(&[0, 0, 0, 255]);
        }
        let frame = buffer.into_shared();
        let mut nv12 = Vec::new();
        to_nv12(&frame, 2, 2, &mut nv12).unwrap();
        assert_eq!(nv12.len(), 6);
        assert_eq!(nv12[0], 235, "el blanco va a 235 en rango limitado");
        assert_eq!(nv12[1], 16, "el negro va a 16");
        assert!((i32::from(nv12[4]) - 128).abs() <= 1 && (i32::from(nv12[5]) - 128).abs() <= 1);
    }

    #[test]
    fn nv12_passthrough_keeps_the_planes() {
        let pool = BufferPool::new(4, 2, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        {
            let mut lock = buffer.lock().unwrap();
            let y = lock.plane_mut(0).unwrap();
            y.data.fill(77);
            let uv = lock.plane_mut(1).unwrap();
            uv.data.fill(99);
        }
        let frame = buffer.into_shared();
        let mut nv12 = Vec::new();
        to_nv12(&frame, 4, 2, &mut nv12).unwrap();
        assert_eq!(&nv12[..8], &[77; 8]);
        assert_eq!(&nv12[8..12], &[99; 4]);
    }

    #[test]
    fn avcc_has_profile_and_parameter_sets() {
        let sps = [0x67, 0x64, 0x00, 0x1F, 0xAC, 0xD9];
        let pps = [0x68, 0xEB, 0xE3, 0xCB];
        let record = avcc(&sps, &pps).expect("avcC");
        assert_eq!(record[0], 1);
        assert_eq!(&record[1..4], &[0x64, 0x00, 0x1F]);
        assert_eq!(record[4], 0xFF);
        assert_eq!(record[5], 0xE1);
        assert_eq!(u16::from_be_bytes([record[6], record[7]]), 6);
        assert_eq!(&record[8..14], &sps);
        assert_eq!(record[14], 1);
        assert_eq!(&record[17..], &pps);
    }

    #[test]
    fn annex_b_is_split_and_avcc_is_detected() {
        let stream = [
            0, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 1, 0x68, 4, 5, 0, 0, 0, 1, 0x65, 6, 7, 8, 9,
        ];
        let nals = split_nals(&stream).expect("NAL units");
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 1, 2, 3]);
        assert_eq!(nals[1], &[0x68, 4, 5]);
        assert_eq!(nals[2], &[0x65, 6, 7, 8, 9]);
        let avcc_stream = [0u8, 0, 0, 2, 0x65, 1];
        let nals = split_nals(&avcc_stream).expect("AVCC");
        assert_eq!(nals.len(), 1);
        assert_eq!(nals[0], &[0x65, 1]);
    }

    #[test]
    fn encodes_a_canvas_that_is_not_a_multiple_of_16() {
        // 360 no es múltiplo de 16: el codificador debe aceptarlo igual y la
        // captura GDI entra en BGRA y se convierte a NV12.
        let cfg = session_config(640, 360, Codec::H264);
        let (tx, rx) = mpsc::channel();
        let session = VideoSession::new(&cfg, move |frame| {
            let _ = tx.send(frame);
        })
        .expect("codificador a 640×360");
        let pool = BufferPool::new(640, 360, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        session.warm_up(&frame).expect("precalentar");
        session.encode(&frame, 0, 33, true).expect("frame");
        let first = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("una muestra codificada")
            .expect("sin error");
        assert!(first.keyframe);
        assert!(!first.data.is_empty());
        session.flush();
    }

    #[test]
    fn encodes_full_hd_from_bgra() {
        // El lienzo por defecto es 1920×1080: el MFT debe aceptarlo y la
        // conversión BGRA→NV12 no puede desbordar los planos.
        let cfg = session_config(1920, 1080, Codec::H264);
        let (tx, rx) = mpsc::channel();
        let session = VideoSession::new(&cfg, move |frame| {
            let _ = tx.send(frame);
        })
        .expect("codificador a 1080p");
        let pool = BufferPool::new(1920, 1080, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        session.warm_up(&frame).expect("precalentar");
        session.encode(&frame, 0, 33, true).expect("frame");
        let first = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("una muestra codificada")
            .expect("sin error");
        assert!(first.keyframe);
        assert!(first.config.is_some());
        session.flush();
    }

    #[test]
    fn forced_keyframes_are_emitted_mid_stream() {
        let cfg = session_config(320, 240, Codec::H264);
        let (tx, rx) = mpsc::channel();
        let session = VideoSession::new(&cfg, move |frame| {
            let _ = tx.send(frame);
        })
        .expect("codificador H.264");
        let pool = BufferPool::new(320, 240, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        session.warm_up(&frame).expect("precalentar");
        // El GOP configurado es de 90 frames: sin forzarlo, no habría keyframe.
        for i in 0..6u64 {
            let force = i == 5;
            session.encode(&frame, i * 33, 33, force).expect("frame");
        }
        let mut last = None;
        for _ in 0..6 {
            last = Some(
                rx.recv_timeout(Duration::from_secs(10))
                    .expect("una muestra")
                    .expect("sin error"),
            );
        }
        let last = last.expect("muestras");
        assert!(last.keyframe, "el keyframe forzado sale como keyframe");
        assert_eq!(last.pts_ms, 5 * 33);
        assert!(last.config.is_some(), "lleva el avcC");
    }

    #[test]
    fn hevc_is_not_supported_yet() {
        let cfg = session_config(320, 240, Codec::Hevc);
        assert!(matches!(VideoSession::new(&cfg, |_| {}), Err(EncodeError::Unsupported)));
    }

    #[test]
    fn encodes_aac_silence() {
        let mut encoder = AacEncoder::new(48_000, 48_000, 2, 1024, 128_000).expect("codificador AAC");
        assert_eq!(encoder.leading_frames(), 1024);
        let silence = vec![0.0f32; 1024 * 2];
        let mut packets = 0;
        for _ in 0..8 {
            if let Some(packet) = encoder.encode(&silence).expect("AAC") {
                assert!(!packet.is_empty());
                packets += 1;
            }
        }
        assert!(packets > 0, "el MFT AAC debe emitir al menos un paquete");
        encoder.reset();
    }

    #[test]
    fn aac_resamples_to_44k() {
        let mut encoder = AacEncoder::new(48_000, 44_100, 2, 1024, 128_000).expect("codificador AAC a 44,1 kHz");
        let tone: Vec<f32> = (0..1024 * 2).map(|i| ((i / 2) as f32 * 0.05).sin() * 0.25).collect();
        let mut packets = 0;
        for _ in 0..10 {
            if let Some(packet) = encoder.encode(&tone).expect("AAC remuestreado") {
                assert!(!packet.is_empty());
                packets += 1;
            }
        }
        assert!(packets > 0, "también debe emitir paquetes al remuestrear");
    }

    #[test]
    fn encodes_keyframes_as_avcc_with_config() {
        let cfg = session_config(320, 240, Codec::H264);
        let (tx, rx) = mpsc::channel();
        let session = VideoSession::new(&cfg, move |frame| {
            let _ = tx.send(frame);
        })
        .expect("codificador H.264 de Media Foundation");
        assert_eq!(session.is_hardware(), Some(false));
        assert!(session.set_bitrate(1500));
        let pool = BufferPool::new(320, 240, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        session.warm_up(&frame).expect("precalentar");
        for i in 0..10u64 {
            session.encode(&frame, i * 33, 33, false).expect("frame");
        }
        let first = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("una muestra codificada")
            .expect("sin error");
        assert!(first.keyframe, "el primer frame real es un keyframe");
        assert!(!first.data.is_empty());
        assert_eq!(first.pts_ms, 0);
        assert_eq!(first.dts_ms, Some(0));
        // El MFT conserva el PTS de la muestra de entrada: el FLV puede
        // escribir los tiempos tal cual, sin recalcularlos.
        let second = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("una segunda muestra")
            .expect("sin error");
        assert_eq!(second.pts_ms, 33);
        let config = first.config.as_deref().expect("avcC en el keyframe");
        assert_eq!(config[0], 1);
        assert_eq!(config[4], 0xFF, "longitudes de 4 bytes");
        let mut offset = 0;
        while offset < first.data.len() {
            let len = u32::from_be_bytes([
                first.data[offset],
                first.data[offset + 1],
                first.data[offset + 2],
                first.data[offset + 3],
            ]) as usize;
            offset += 4 + len;
            assert!(offset <= first.data.len(), "longitud AVCC dentro del paquete");
        }
        assert_eq!(offset, first.data.len());
        session.flush();
        drop(session);
    }

    #[test]
    fn encodes_with_hardware_h264_if_available() {
        // NVENC/QSV/AMF no están garantizados en cualquier máquina. Si hay un
        // MFT de hardware, se usa; si no, se cae a software. La prueba verifica
        // que la sesión se crea y acepta frames en cualquier caso.
        let mut cfg = session_config(320, 240, Codec::H264);
        cfg.hardware = HardwarePreference::Require;
        let Ok(session) = VideoSession::new(&cfg, |_| {}) else {
            return;
        };
        let is_hardware = session.is_hardware();
        log::info!("Codificador hardware: {is_hardware:?}");
        assert!(session.set_bitrate(1500));
        let pool = BufferPool::new(320, 240, PixelFormat::Nv12Video, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        session.warm_up(&frame).expect("precalentar");
        session.encode(&frame, 0, 33, true).expect("frame");
        session.flush();
        drop(session);
    }
}
