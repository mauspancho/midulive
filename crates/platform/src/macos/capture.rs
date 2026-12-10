//! Captura nativa: ScreenCaptureKit (pantalla, ventanas, audio del sistema) y
//! AVFoundation (cámaras y micrófonos), con un receptor de muestras seguro.

use crate::macos::cf::{nsdict, ns};
use crate::macos::cm::{AudioPcm, Pcm, SampleBufferExt, host_age_secs, seconds};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Retained, Weak, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, Message, define_class, msg_send};
use objc2_app_kit::NSScreen;
use objc2_core_graphics::{CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureAudioDataOutput, AVCaptureAudioDataOutputSampleBufferDelegate,
    AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDeviceFormat, AVCaptureDeviceInput,
    AVFrameRateRange,
    AVCaptureDevicePosition, AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera,
    AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeMicrophone, AVCaptureOutput, AVCaptureSession,
    AVCaptureSessionPreset1280x720, AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate,
    AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMClock, CMSampleBuffer, CMTime, CMTimeFlags, CMVideoFormatDescriptionGetDimensions};
pub use crate::types::{
    AudioBlock, AudioSamples, DeviceInfo, DisplayInfo, FrameInterval, Permission, SampleHandler, ShareDisplay,
    ShareWindow, ShareableContent, StopReason, StreamOptions, StreamTarget, WindowInfo,
};
use crate::types::PixelFormat;
use objc2_core_video::kCVPixelBufferPixelFormatTypeKey;
use objc2_foundation::{NSArray, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCCaptureResolutionType, SCContentFilter, SCDisplay, SCRunningApplication, SCShareableContent, SCStream,
    SCStreamConfiguration, SCStreamDelegate, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use objc2_app_kit::NSRunningApplication;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    /// Muestras entregándose en este hilo (para no bloquear la cola desde ella).
    static IN_CALLBACK: Cell<u32> = const { Cell::new(0) };
}

struct CallbackGuard;

impl CallbackGuard {
    fn enter() -> Self {
        IN_CALLBACK.with(|n| n.set(n.get() + 1));
        Self
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        IN_CALLBACK.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// Entrega una muestra al manejador, marcando el hilo mientras dura.
fn deliver(f: impl FnOnce()) {
    let _guard = CallbackGuard::enter();
    crate::macos::from_system(f);
}

/// Margen compartido para absorber variaciones en la entrega de ambas pistas.
const CAPTURE_PLAYOUT: Duration = Duration::from_millis(50);

fn capture_presentation(sample: &CMSampleBuffer, clock: Option<&CMClock>) -> Instant {
    let now = Instant::now();
    let duration = seconds(sample.duration_time());
    let duration = if (0.0..1.0).contains(&duration) { Duration::from_secs_f64(duration) } else { Duration::ZERO };
    let arrival = now.checked_sub(duration).unwrap_or(now);
    let Some(clock) = clock else { return arrival + CAPTURE_PLAYOUT };
    let age = host_age_secs(sample.pts(), clock);
    if !(-0.1..5.0).contains(&age) {
        return arrival + CAPTURE_PLAYOUT;
    }
    capture_deadline(now, age, arrival)
}

fn capture_deadline(received: Instant, age_secs: f64, earliest: Instant) -> Instant {
    let delta = Duration::from_secs_f64(age_secs.abs());
    let captured = if age_secs >= 0.0 { received.checked_sub(delta).unwrap_or(received) } else { received + delta };
    // Un dispositivo que entrega bloques muy tarde debe seguir siendo audible.
    (captured + CAPTURE_PLAYOUT).max(earliest)
}

/// Pasa una muestra de vídeo al manejador: con imagen y su instante de
/// presentación, o como llamada sin imagen (frames "idle" de ScreenCaptureKit).
fn dispatch_video(handler: &dyn SampleHandler, sample: &CMSampleBuffer, clock: Option<&CMClock>) {
    match sample.image() {
        Some(image) => handler.video(image, capture_presentation(sample, clock)),
        None => handler.video_idle(),
    }
}

/// Convierte un CMSampleBuffer PCM (float32 o int16, intercalado o planar) en
/// un bloque neutral para el manejador.
fn dispatch_audio(handler: &dyn SampleHandler, sample: &CMSampleBuffer, clock: Option<&CMClock>) {
    let at = capture_presentation(sample, clock);
    let read = sample.audio_pcm(|AudioPcm { frames, rate, data }| {
        let samples = match data {
            Pcm::F32Planar(left, right) => AudioSamples::F32Planar { left, right },
            Pcm::F32Interleaved(data, channels) => AudioSamples::F32Interleaved { data, channels },
            Pcm::I16Interleaved(data, channels) => AudioSamples::I16Interleaved { data, channels },
        };
        handler.audio(AudioBlock { samples, frames, rate, at });
    });
    match read {
        Ok(Some(())) => {}
        Ok(None) => handler.audio(AudioBlock { samples: AudioSamples::Empty, frames: 0, rate: 0, at }),
        Err(error) => handler.audio(AudioBlock {
            samples: AudioSamples::Unreadable { status: error.status, needed: error.needed },
            frames: 0,
            rate: 0,
            at,
        }),
    }
}

/// Entra por el mismo camino que el delegado de SCStream (`deliver`).
#[cfg(test)]
pub(crate) fn deliver_video_for_test(handler: &dyn SampleHandler, frame: crate::frame::PixelBuffer) {
    deliver(|| handler.video(frame, Instant::now()));
}

pub struct SinkIvars {
    handler: Arc<dyn SampleHandler>,
    /// En ScreenCaptureKit: el código con el que el sistema detuvo la captura.
    stopped: Arc<std::sync::Mutex<Option<isize>>>,
    /// Sólo en capturas de AVFoundation: su sesión (para el reloj).
    session: Option<Weak<AVCaptureSession>>,
    /// En AVFoundation, si este receptor es de vídeo (si no, de audio).
    video: bool,
}

define_class!(
    // SAFETY: NSObject no tiene requisitos de subclase y no se implementa Drop.
    #[unsafe(super(NSObject))]
    #[name = "MiduliveSampleSink"]
    #[ivars = SinkIvars]
    struct SampleSink;

    // SAFETY: NSObjectProtocol no tiene requisitos adicionales.
    unsafe impl NSObjectProtocol for SampleSink {}

    // SAFETY: firma idéntica a la del protocolo.
    unsafe impl SCStreamOutput for SampleSink {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(&self, stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            // SAFETY: flujo válido durante la llamada; sólo lee su reloj.
            let clock = unsafe { stream.synchronizationClock() };
            let handler = &self.ivars().handler;
            deliver(|| {
                if kind == SCStreamOutputType::Screen {
                    dispatch_video(&**handler, sample, clock.as_deref());
                } else if kind == SCStreamOutputType::Audio {
                    dispatch_audio(&**handler, sample, clock.as_deref());
                }
            });
        }
    }

    // SAFETY: firma idéntica a la del protocolo.
    unsafe impl SCStreamDelegate for SampleSink {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            crate::macos::from_system(|| {
                log::warn!("La captura de pantalla se detuvo ({}): {}", error.code(), error.localizedDescription());
                *self.ivars().stopped.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.code());
            });
        }
    }

    // SAFETY: firma idéntica a la del protocolo.
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for SampleSink {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn capture_did_output(&self, _output: &AVCaptureOutput, sample: &CMSampleBuffer, _conn: &AVCaptureConnection) {
            // El mismo selector sirve para vídeo y audio; cada receptor atiende a un solo tipo.
            // (No se consulta la clase del output: AVFoundation entrega subclases KVO dinámicas.)
            let ivars = self.ivars();
            // SAFETY: sesión viva (recién cargada del Weak); sólo lee su reloj.
            let clock = ivars.session.as_ref().and_then(Weak::load).and_then(|s| unsafe { s.synchronizationClock() });
            deliver(|| {
                if ivars.video {
                    dispatch_video(&*ivars.handler, sample, clock.as_deref());
                } else {
                    dispatch_audio(&*ivars.handler, sample, clock.as_deref());
                }
            });
        }
    }

    // SAFETY: el protocolo de audio comparte el método de arriba.
    unsafe impl AVCaptureAudioDataOutputSampleBufferDelegate for SampleSink {}
);

impl SampleSink {
    fn new(handler: Arc<dyn SampleHandler>, session: Option<Weak<AVCaptureSession>>, video: bool) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SinkIvars { handler, stopped: Default::default(), session, video });
        // SAFETY: `init` de NSObject sobre una instancia recién reservada.
        unsafe { msg_send![super(this), init] }
    }
}

// ---------- ScreenCaptureKit ----------

/// Contenido capturable (respuesta de ScreenCaptureKit).
pub struct Shareable(Retained<SCShareableContent>);

impl Shareable {
    pub fn displays(&self) -> Vec<ShareDisplay> {
        autoreleasepool(|_| {
            // SAFETY: contenido válido; sólo lee sus propiedades.
            unsafe {
                self.0
                    .displays()
                    .iter()
                    .map(|d| ShareDisplay { id: d.displayID(), width: d.width() as u32, height: d.height() as u32 })
                    .collect()
            }
        })
    }

    pub fn windows(&self) -> Vec<ShareWindow> {
        autoreleasepool(|_| {
            // SAFETY: contenido válido; `applicationName` se lee como `Option`
            // porque procesos de consola o sin bundle devuelven `nil` en tiempo
            // de ejecución pese a la anotación `nonnull` del SDK.
            unsafe {
                self.0
                    .windows()
                    .iter()
                    .map(|w| {
                        let frame = w.frame();
                        ShareWindow {
                            id: w.windowID(),
                            title: w.title().map(|t| t.to_string()).unwrap_or_default(),
                            app: w.owningApplication().and_then(|app| {
                                let name: Option<Retained<NSString>> = msg_send![&*app, applicationName];
                                Some((name?.to_string(), app.processID()))
                            }),
                            layer: w.windowLayer(),
                            width: frame.size.width,
                            height: frame.size.height,
                        }
                    })
                    .collect()
            }
        })
    }
}

/// Pide a ScreenCaptureKit el contenido capturable; `then` se llama una vez
/// (en una cola del sistema) con el resultado, o `None` si falla. Con
/// `on_screen_only`, sólo las ventanas visibles y las apps que tienen alguna;
/// sin él, también las demás (el Centro de notificaciones, para ocultarlo).
pub fn fetch_shareable(on_screen_only: bool, then: impl Fn(Option<&Shareable>) + Send + 'static) {
    let block = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        crate::macos::from_system(|| {
            // SAFETY: ScreenCaptureKit pasa objetos válidos durante la llamada (o nulos).
            if let Some(error) = unsafe { error.as_ref() } {
                log::warn!("ScreenCaptureKit: {}", error.localizedDescription());
            }
            // SAFETY: ver arriba; se retiene para envolverlo.
            let content = unsafe { content.as_ref() }.map(|c| Shareable(c.retain()));
            then(content.as_ref());
        })
    });
    // Se llama cada pocos segundos durante horas si el origen no aparece (ventana
    // cerrada, pantalla desconectada) desde un hilo sin pool propio.
    // SAFETY: el bloque tiene la firma que espera la API y su cierre es Send
    // (se llama en otra cola).
    autoreleasepool(|_| unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            on_screen_only,
            &block,
        );
    });
}

/// App que dibuja los avisos de macOS (banners, alertas y el propio Centro de notificaciones).
const NOTIFICATION_CENTER: &str = "com.apple.notificationcenterui";

/// Procesos del Centro de notificaciones en marcha, ordenados. Si cambian, se ha
/// reiniciado y hay que rehacer los filtros que lo ocultan (van por proceso).
pub fn notification_center_pids() -> Vec<i32> {
    autoreleasepool(|_| {
        let id = NSString::from_str(NOTIFICATION_CENTER);
        let mut pids: Vec<i32> = NSRunningApplication::runningApplicationsWithBundleIdentifier(&id)
            .iter()
            .filter(|app| !app.isTerminated())
            .map(|app| app.processIdentifier())
            .collect();
        pids.sort_unstable();
        pids
    })
}

/// Filtro de una pantalla entera. Con `hide_notifications`, sin el Centro de
/// notificaciones: ni sus ventanas (también las que abra después, porque el
/// filtro va por app) ni su audio.
///
/// # Safety
/// `display` y `content` son objetos válidos de ScreenCaptureKit.
unsafe fn display_filter(
    display: &SCDisplay,
    content: &SCShareableContent,
    hide_notifications: bool,
) -> Retained<SCContentFilter> {
    let windows = NSArray::<SCWindow>::new();
    if !hide_notifications {
        // SAFETY: ver la función.
        return unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &windows) };
    }
    // SAFETY: contenido válido; `bundleIdentifier` se lee como `Option` porque
    // los procesos sin bundle devuelven `nil` pese a la anotación `nonnull` del SDK.
    let apps: Vec<Retained<SCRunningApplication>> = unsafe { content.applications() }
        .iter()
        .filter(|app| {
            let id: Option<Retained<NSString>> = unsafe { msg_send![&**app, bundleIdentifier] };
            id.is_some_and(|id| id.to_string() == NOTIFICATION_CENTER)
        })
        .collect();
    if apps.is_empty() {
        log::debug!("El Centro de notificaciones no está en marcha: no hay nada que ocultar");
    }
    let apps = NSArray::from_retained_slice(&apps);
    // SAFETY: ver la función; las apps son del mismo contenido que la pantalla.
    unsafe {
        SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
            SCContentFilter::alloc(),
            display,
            &apps,
            &windows,
        )
    }
}

/// `SCStreamErrorUserStopped`: el usuario paró la captura desde la barra de menús.
const USER_STOPPED: isize = -3817;

/// CMTime exacto de un intervalo entre frames.
fn cm_interval(interval: FrameInterval) -> CMTime {
    CMTime { value: interval.value, timescale: interval.timescale, flags: CMTimeFlags::Valid, epoch: 0 }
}

/// Captura de ScreenCaptureKit configurada. Se detiene con `stop` o al soltarla.
pub struct ScreenStream {
    stream: Retained<SCStream>,
    /// La configuración con la que arrancó (para cambiarle los fps en marcha).
    config: Mutex<Retained<SCStreamConfiguration>>,
    sink: Retained<SampleSink>,
    queue: DispatchRetained<DispatchQueue>,
    stopped: Arc<AtomicBool>,
    has_audio: bool,
    /// Pantalla que captura de verdad (puede no ser la pedida: ver `exact_display`).
    display_id: Option<u32>,
}

/// El receptor y su cola, retenidos hasta que el sistema ya no puede llamarlo.
struct KeepAlive {
    _sink: Retained<SampleSink>,
    queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: retain/release de NSObject son thread-safe y el estado del receptor
// (`SinkIvars`) es Send + Sync; la cola de dispatch es thread-safe.
unsafe impl Send for KeepAlive {}

// SAFETY: SCStream admite arrancar, parar y reconfigurarse desde cualquier
// hilo (sus métodos son asíncronos); la configuración, que no es thread-safe,
// sólo se toca bajo el Mutex; el receptor sólo lo usa ScreenCaptureKit en su
// cola y la cola de dispatch es thread-safe.
unsafe impl Send for ScreenStream {}
// SAFETY: ver `Send`.
unsafe impl Sync for ScreenStream {}

impl ScreenStream {
    pub fn build(
        content: &Shareable,
        target: &StreamTarget,
        options: StreamOptions,
        handler: Arc<dyn SampleHandler>,
    ) -> Option<Self> {
        let content = &content.0;
        let audio_only = matches!(target, StreamTarget::SystemAudio);
        autoreleasepool(|_| {
            // SAFETY: objetos de ScreenCaptureKit válidos y recién creados; el
            // receptor implementa los protocolos con sus firmas exactas.
            unsafe {
                let config = SCStreamConfiguration::new();
                let displays = content.displays();
                let mut display_id = None;
                let filter = match target {
                    StreamTarget::Display { id, cursor } => {
                        let exact = displays.iter().find(|d| d.displayID() == *id);
                        let display = if options.exact_display { exact? } else { exact.or_else(|| displays.iter().next())? };
                        display_id = Some(display.displayID());
                        config.setShowsCursor(*cursor);
                        display_filter(&display, content, options.hide_notifications)
                    }
                    StreamTarget::Window(id) => {
                        let windows = content.windows();
                        // Como con `fetch_shareable(true, …)`: una ventana minimizada o
                        // en otro escritorio no se captura (se espera a que vuelva).
                        let window = windows.iter().find(|w| w.windowID() == *id && w.isOnScreen())?;
                        config.setShowsCursor(false);
                        SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &window)
                    }
                    StreamTarget::SystemAudio => {
                        let display = displays.iter().next()?;
                        display_filter(&display, content, options.hide_notifications)
                    }
                };
                if audio_only {
                    // Vídeo mínimo: 1 frame cada 10 s a 2×2 px; sólo interesa el audio.
                    config.setWidth(2);
                    config.setHeight(2);
                    config.setMinimumFrameInterval(CMTime { value: 10, timescale: 1, flags: CMTimeFlags::Valid, epoch: 0 });
                } else {
                    // Captura a resolución Retina nativa (hasta 4K, 3840×2160) para que el
                    // compositor Metal reduzca con filtro Lanczos y los recortes no pierdan nitidez.
                    let rect = filter.contentRect();
                    let scale = (filter.pointPixelScale() as f64).max(1.0);
                    let (pw, ph) = (rect.size.width * scale, rect.size.height * scale);
                    if !pw.is_finite() || !ph.is_finite() || pw < 1.0 || ph < 1.0 {
                        return None;
                    }
                    let cw = if options.canvas.0.is_finite() { options.canvas.0.clamp(3840.0, 16384.0) } else { 3840.0 };
                    let ch = if options.canvas.1.is_finite() { options.canvas.1.clamp(2160.0, 16384.0) } else { 2160.0 };
                    let fit = (cw / pw).min(ch / ph).min(1.0);
                    config.setCaptureResolution(SCCaptureResolutionType::Best);
                    config.setWidth(((pw * fit).round() as usize).clamp(2, 16384) & !1);
                    config.setHeight(((ph * fit).round() as usize).clamp(2, 16384) & !1);
                    config.setMinimumFrameInterval(cm_interval(options.interval));
                }
                config.setPixelFormat(options.pixel_format.to_cv());
                if !audio_only {
                    // Convierte pantallas con gama amplia (Display P3 / OLED) a sRGB
                    // (= primarios BT.709): evita colores lavados o desaturados.
                    config.setColorSpaceName(crate::macos::consts::kCGColorSpaceSRGB());
                    if matches!(options.pixel_format, PixelFormat::Nv12Video | PixelFormat::Nv12Full)
                    {
                        config.setColorMatrix(crate::macos::consts::kCGDisplayStreamYCbCrMatrix_ITU_R_709_2());
                    }
                }
                // La app retiene la superficie publicada, la que compone la GPU y las
                // del margen de presentación (50 ms: tres a 60 fps). Sin una libre,
                // ScreenCaptureKit descarta frames. Las grandes ocupan mucho: sólo
                // las necesarias, más una de holgura (el máximo que admite es 8).
                let scheduled = (options.max_fps.clamp(1, 1000) * 50).div_ceil(1000) as isize;
                let large = !audio_only && config.width() > 2048;
                config.setQueueDepth(if audio_only {
                    3
                } else if large {
                    (scheduled + 3).clamp(4, 8)
                } else {
                    (scheduled + 3).clamp(6, 8)
                });
                if let Some(rate) = options.audio_rate {
                    config.setCapturesAudio(true);
                    config.setSampleRate(rate.clamp(8_000, 384_000) as isize);
                    config.setChannelCount(2);
                    config.setExcludesCurrentProcessAudio(true);
                }

                let sink = SampleSink::new(handler, None, false);
                let delegate: &ProtocolObject<dyn SCStreamDelegate> = ProtocolObject::from_ref(&*sink);
                let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, Some(delegate));
                let queue = DispatchQueue::new("dev.midu.midulive.capture", None);
                let output: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*sink);
                if let Err(e) =
                    stream.addStreamOutput_type_sampleHandlerQueue_error(output, SCStreamOutputType::Screen, Some(&queue))
                {
                    log::warn!("addStreamOutput(screen): {}", e.localizedDescription());
                    return None;
                }
                let mut has_audio = false;
                if options.audio_rate.is_some() {
                    match stream.addStreamOutput_type_sampleHandlerQueue_error(output, SCStreamOutputType::Audio, Some(&queue))
                    {
                        Ok(()) => has_audio = true,
                        Err(e) => log::warn!("addStreamOutput(audio): {}", e.localizedDescription()),
                    }
                }
                Some(Self {
                    stream,
                    config: Mutex::new(config),
                    sink,
                    queue,
                    stopped: Arc::new(AtomicBool::new(false)),
                    has_audio,
                    display_id,
                })
            }
        })
    }

    /// Arranca la captura. Si falla, se registra y [`Self::stopped_by_system`] lo indica.
    pub fn start(&self) {
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let sys_stopped = self.sink.ivars().stopped.clone();
        let user_stopped = self.stopped.clone();
        let stream = self.stream.clone();
        let keep = Mutex::new(Some(KeepAlive { _sink: self.sink.clone(), queue: self.queue.clone() }));
        let has_audio = self.has_audio;
        let sink = self.sink.clone();
        let block = RcBlock::new(move |error: *mut NSError| {
            crate::macos::from_system(|| {
                // SAFETY: ScreenCaptureKit pasa un error válido durante la llamada (o nulo).
                if let Some(error) = unsafe { error.as_ref() } {
                    log::warn!("No se pudo iniciar la captura ({}): {}", error.code(), error.localizedDescription());
                    *sys_stopped.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.code());
                    return;
                }
                // Si se pidió parar mientras `startCapture` estaba en vuelo, `stopCapture`
                // anterior falló con -3808 (aún arrancando): se detiene ahora que ya arrancó.
                if user_stopped.load(Ordering::Acquire) {
                    let keep = keep.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(keep) = keep {
                        stop_sc_stream(&stream, &sink, has_audio, keep);
                    }
                }
            });
        });
        // SAFETY: flujo válido; el bloque tiene la firma esperada y su cierre es Send.
        autoreleasepool(|_| unsafe { self.stream.startCaptureWithCompletionHandler(Some(&block)) });
    }

    /// Pantalla que se captura (en capturas de pantalla).
    pub fn display_id(&self) -> Option<u32> {
        self.display_id
    }

    /// Código de error si la captura se detuvo sin pedirlo (o no llegó a arrancar).
    pub fn stopped_by_system(&self) -> Option<StopReason> {
        let code = (*self.sink.ivars().stopped.lock().unwrap_or_else(|e| e.into_inner()))?;
        Some(if code == USER_STOPPED { StopReason::User } else { StopReason::System(code as i64) })
    }

    /// Detiene la captura. El receptor sigue vivo hasta que el sistema confirma
    /// la parada y se entregan las muestras que quedaran en su cola.
    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let keep = KeepAlive { _sink: self.sink.clone(), queue: self.queue.clone() };
        stop_sc_stream(&self.stream, &self.sink, self.has_audio, keep);
    }

    /// Cambia el intervalo mínimo entre frames sin reiniciar la captura.
    pub fn set_frame_interval(&self, interval: FrameInterval) {
        let interval = cm_interval(interval);
        let config = self.config.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: configuración y flujo válidos; la configuración sólo se toca
        // con el cerrojo tomado.
        autoreleasepool(|_| unsafe {
            config.setMinimumFrameInterval(interval);
            self.stream.updateConfiguration_completionHandler(&config, None);
        });
    }
}

impl Drop for ScreenStream {
    fn drop(&mut self) {
        self.stop();
    }
}

fn stop_sc_stream(stream: &SCStream, sink: &SampleSink, has_audio: bool, keep: KeepAlive) {
    let keep = Mutex::new(Some(keep));
    let block = RcBlock::new(move |_error: *mut NSError| {
        crate::macos::from_system(|| {
            let keep = keep.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(keep) = keep {
                // La cola es serie: el receptor se suelta detrás de lo pendiente.
                let queue = keep.queue.clone();
                queue.exec_async(move || crate::macos::from_system(|| drop(keep)));
            }
        });
    });
    // SAFETY: flujo y receptor válidos; el bloque tiene la firma esperada y su
    // cierre es Send (ScreenCaptureKit lo llama en otra cola).
    autoreleasepool(|_| unsafe {
        let output: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(sink);
        let _ = stream.removeStreamOutput_type_error(output, SCStreamOutputType::Screen);
        if has_audio {
            let _ = stream.removeStreamOutput_type_error(output, SCStreamOutputType::Audio);
        }
        stream.stopCaptureWithCompletionHandler(Some(&block));
    });
}

/// UUID de una pantalla (vacío si no lo tiene).
pub fn display_uuid(id: u32) -> String {
    crate::macos::cg::display_uuid(id)
}

/// Nombre que macOS da a cada pantalla («Pantalla integrada», «DELL U2723QE»…) por
/// `CGDirectDisplayID`. AppKit sólo se consulta en el hilo principal; fuera de él, vacío.
pub fn display_names() -> HashMap<u32, String> {
    let Some(mtm) = MainThreadMarker::new() else { return HashMap::new() };
    crate::macos::system::with_pool(|| {
        let key = NSString::from_str("NSScreenNumber");
        NSScreen::screens(mtm)
            .iter()
            .filter_map(|screen| {
                let number = screen.deviceDescription().objectForKey(&key)?.downcast::<NSNumber>().ok()?;
                Some((number.unsignedIntValue(), screen.localizedName().to_string()))
            })
            .collect()
    })
}

/// Pantalla principal (la de la barra de menús).
pub fn main_display_id() -> u32 {
    CGMainDisplayID()
}

// ---------- AVFoundation ----------

fn media_type(video: bool) -> Option<&'static AVMediaType> {
    // SAFETY: constantes inmutables del framework.
    unsafe { if video { AVMediaTypeVideo } else { AVMediaTypeAudio } }
}

/// Permiso de grabación de pantalla.
pub fn screen_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Muestra el diálogo del sistema (sólo la primera vez).
pub fn request_screen_permission() -> bool {
    CGRequestScreenCaptureAccess()
}

/// Permiso de cámara (`video`) o micrófono.
pub fn permission(video: bool) -> Permission {
    let Some(media) = media_type(video) else { return Permission::Denied };
    // SAFETY: tipo de medio válido.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) };
    if status == AVAuthorizationStatus::Authorized {
        Permission::Authorized
    } else if status == AVAuthorizationStatus::NotDetermined {
        Permission::NotDetermined
    } else {
        Permission::Denied
    }
}

/// Muestra el diálogo del sistema; `then` recibe la respuesta (en otra cola).
pub fn request_permission(video: bool, then: impl Fn(bool) + Send + 'static) {
    let Some(media) = media_type(video) else { return then(false) };
    let block = RcBlock::new(move |granted: Bool| crate::macos::from_system(|| then(granted.as_bool())));
    // SAFETY: tipo de medio válido; el bloque tiene la firma esperada y su
    // cierre es Send (AVFoundation lo llama en otra cola).
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &block) };
}

fn describe(device: &AVCaptureDevice) -> Option<DeviceInfo> {
    // SAFETY: dispositivo válido; se leen como `Option` por defensa ante
    // dispositivos virtuales/DAL que incumplan `nonnull`.
    unsafe {
        let id: Option<Retained<NSString>> = msg_send![device, uniqueID];
        let name: Option<Retained<NSString>> = msg_send![device, localizedName];
        Some(DeviceInfo { id: id?.to_string(), name: name.map(|n| n.to_string()).unwrap_or_default() })
    }
}

/// Cámaras (`video`) o micrófonos disponibles.
pub fn list_devices(video: bool) -> Vec<DeviceInfo> {
    let Some(media) = media_type(video) else { return Vec::new() };
    autoreleasepool(|_| {
        // SAFETY: constantes del framework y tipo de medio válido.
        unsafe {
            let types = if video {
                NSArray::from_slice(&[
                    AVCaptureDeviceTypeBuiltInWideAngleCamera,
                    AVCaptureDeviceTypeExternal,
                    AVCaptureDeviceTypeContinuityCamera,
                ])
            } else {
                NSArray::from_slice(&[AVCaptureDeviceTypeMicrophone, AVCaptureDeviceTypeExternal])
            };
            let session = AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
                &types,
                Some(media),
                AVCaptureDevicePosition::Unspecified,
            );
            session.devices().iter().filter_map(|d| describe(&d)).collect()
        }
    })
}

/// Dispositivo predeterminado del sistema.
pub fn default_device(video: bool) -> Option<DeviceInfo> {
    let media = media_type(video)?;
    autoreleasepool(|_| {
        // SAFETY: tipo de medio válido.
        let device = unsafe { AVCaptureDevice::defaultDeviceWithMediaType(media) }?;
        describe(&device)
    })
}

fn find_device(video: bool, id: Option<&str>) -> Option<Retained<AVCaptureDevice>> {
    // SAFETY: cadena y tipo de medio válidos.
    unsafe {
        match id {
            Some(id) => AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id)),
            None => AVCaptureDevice::defaultDeviceWithMediaType(media_type(video)?),
        }
    }
}

/// uniqueID del dispositivo `id` (o del predeterminado) si está conectado.
pub fn connected_device_id(video: bool, id: Option<&str>) -> Option<String> {
    autoreleasepool(|_| {
        let device = find_device(video, id)?;
        // SAFETY: dispositivo válido; sólo lee sus propiedades.
        unsafe {
            if !device.isConnected() {
                return None;
            }
            let uid: Option<Retained<NSString>> = msg_send![&*device, uniqueID];
            Some(uid?.to_string())
        }
    })
}

/// Sesión de captura de AVFoundation configurada.
pub struct CaptureSession {
    session: Retained<AVCaptureSession>,
    /// Dispositivo abierto de verdad (puede ser el predeterminado si el pedido no estaba).
    device: Retained<AVCaptureDevice>,
    output: DataOutput,
    sink: Retained<SampleSink>,
    queue: DispatchRetained<DispatchQueue>,
}

/// Salida de datos de la sesión (a la que se ata el receptor).
#[derive(Clone)]
enum DataOutput {
    Video(Retained<AVCaptureVideoDataOutput>),
    Audio(Retained<AVCaptureAudioDataOutput>),
}

// SAFETY: AVCaptureSession admite startRunning/stopRunning/isRunning desde
// cualquier hilo (Apple recomienda llamarlos fuera del principal) y las
// propiedades leídas del dispositivo son thread-safe; el receptor sólo lo usa
// AVFoundation en su cola y la cola de dispatch es thread-safe.
unsafe impl Send for CaptureSession {}
// SAFETY: ver `Send`.
unsafe impl Sync for CaptureSession {}

impl CaptureSession {
    /// Abre `device_id` (o el predeterminado). Vídeo en NV12 (`pixel_format`); audio
    /// en PCM float32 intercalado estéreo a `audio_rate`. `canvas`: alto y fps del
    /// lienzo, para elegir el formato de la cámara y fijar sus fps.
    pub fn build(
        video: bool,
        canvas: Option<(u32, u32)>,
        device_id: Option<&str>,
        pixel_format: PixelFormat,
        audio_rate: u32,
        handler: Arc<dyn SampleHandler>,
        debug: bool,
    ) -> Option<Self> {
        autoreleasepool(|_| {
            // Una cámara concreta: nunca otra en su lugar (se espera a que se conecte).
            // Un micro concreto que falta: el predeterminado, para no quedarse sin audio.
            let device = match device_id {
                Some(id) if video => find_device(true, Some(id))?,
                Some(id) => find_device(false, Some(id)).or_else(|| find_device(false, None))?,
                None => find_device(video, None)?,
            };
            // SAFETY: objetos de AVFoundation válidos y recién creados; el receptor
            // implementa los protocolos con sus firmas exactas; las claves de los
            // ajustes son las documentadas.
            unsafe {
                let input = match AVCaptureDeviceInput::deviceInputWithDevice_error(&device) {
                    Ok(input) => input,
                    Err(e) => {
                        log::warn!("No se pudo abrir {}: {}", device.localizedName(), e.localizedDescription());
                        return None;
                    }
                };
                let session = AVCaptureSession::new();
                session.beginConfiguration();
                let low_res = canvas.is_some_and(|(height, _)| height <= 720);
                // Con lienzos de hasta 720p basta capturar a 720p; por encima se usa la
                // resolución nativa de la cámara para no perder nitidez a pantalla completa.
                if video && low_res && session.canSetSessionPreset(AVCaptureSessionPreset1280x720) {
                    session.setSessionPreset(AVCaptureSessionPreset1280x720);
                }
                if !session.canAddInput(&input) {
                    session.commitConfiguration();
                    return None;
                }
                session.addInput(&input);
                if video && let Some((height, fps)) = canvas {
                    lock_camera_format(&device, height, fps);
                }
                let sink = SampleSink::new(handler, Some(Weak::from_retained(&session)), video);
                let queue = DispatchQueue::new("dev.midu.midulive.avcapture", None);
                let data_output = if video {
                    let output = AVCaptureVideoDataOutput::new();
                    let supported = output.availableVideoCVPixelFormatTypes();
                    let format = if supported.iter().any(|n| n.unsignedIntValue() == pixel_format.to_cv()) {
                        Some(pixel_format.to_cv())
                    } else if supported.iter().any(|n| n.unsignedIntValue() == PixelFormat::Bgra8.to_cv()) {
                        Some(PixelFormat::Bgra8.to_cv())
                    } else {
                        None
                    };
                    if let Some(format) = format {
                        let number = NSNumber::new_u32(format);
                        let settings = nsdict(&[(ns(kCVPixelBufferPixelFormatTypeKey), &number)]);
                        output.setVideoSettings(Some(&settings));
                    }
                    output.setAlwaysDiscardsLateVideoFrames(true);
                    let delegate: &ProtocolObject<dyn AVCaptureVideoDataOutputSampleBufferDelegate> =
                        ProtocolObject::from_ref(&*sink);
                    output.setSampleBufferDelegate_queue(Some(delegate), Some(&queue));
                    // Sin comprobarlo, `addOutput` lanza una excepción y la app se cierra.
                    if !session.canAddOutput(&output) {
                        session.commitConfiguration();
                        return None;
                    }
                    session.addOutput(&output);
                    DataOutput::Video(output)
                } else {
                    let output = AVCaptureAudioDataOutput::new();
                    // Con más de dos canales (interfaces de audio) se piden todos y
                    // el mezclador usa los dos primeros: al pedir dos, macOS los suma
                    // todos, y el micro llega saturado y con el sonido del ordenador.
                    let channels = audio_channels(&device).max(2);
                    output.setAudioSettings(Some(&pcm_settings(audio_rate, channels)));
                    let delegate: &ProtocolObject<dyn AVCaptureAudioDataOutputSampleBufferDelegate> =
                        ProtocolObject::from_ref(&*sink);
                    output.setSampleBufferDelegate_queue(Some(delegate), Some(&queue));
                    if !session.canAddOutput(&output) {
                        session.commitConfiguration();
                        return None;
                    }
                    session.addOutput(&output);
                    DataOutput::Audio(output)
                };
                session.commitConfiguration();
                if debug {
                    let responds: bool = msg_send![&*sink, respondsToSelector: objc2::sel!(captureOutput:didOutputSampleBuffer:fromConnection:)];
                    eprintln!(
                        "[captura] {} responde={} entradas={} salidas={} conexiones={}",
                        device.localizedName(),
                        responds,
                        session.inputs().len(),
                        session.outputs().len(),
                        session.connections().len()
                    );
                }
                Some(Self { session, device, output: data_output, sink, queue })
            }
        })
    }

    /// Arranca la sesión (bloquea un rato).
    pub fn start(&self) {
        // SAFETY: sesión válida.
        autoreleasepool(|_| unsafe { self.session.startRunning() });
    }

    /// Para la sesión (bloquea un rato).
    pub fn stop(&self) {
        // SAFETY: sesión válida.
        autoreleasepool(|_| unsafe { self.session.stopRunning() });
    }

    pub fn is_running(&self) -> bool {
        // SAFETY: sesión válida.
        autoreleasepool(|_| unsafe { self.session.isRunning() })
    }

    /// ¿Sigue conectado el dispositivo abierto?
    pub fn device_connected(&self) -> bool {
        // SAFETY: dispositivo válido.
        autoreleasepool(|_| unsafe { self.device.isConnected() })
    }

    /// uniqueID del dispositivo abierto.
    pub fn device_id(&self) -> String {
        autoreleasepool(|_| {
            // SAFETY: dispositivo válido.
            unsafe {
                let uid: Option<Retained<NSString>> = msg_send![&*self.device, uniqueID];
                uid.map(|s| s.to_string()).unwrap_or_default()
            }
        })
    }
}

/// Canales que entrega un dispositivo de audio (0 si no se sabe).
fn audio_channels(device: &AVCaptureDevice) -> u32 {
    // SAFETY: dispositivo válido; el puntero devuelto vive lo que la descripción.
    unsafe {
        let description = device.activeFormat().formatDescription();
        CMAudioFormatDescriptionGetStreamBasicDescription(&description).as_ref().map_or(0, |d| d.mChannelsPerFrame)
    }
}

/// Frecuencia de un rango (`maxFrameRate`) que se considera la del lienzo.
fn rate_matches(rate: f64, fps: f64) -> bool {
    (rate - fps).abs() < 0.1
}

/// Duración de frame para `fps` admitida por `range`, si la hay. Se usa la
/// del propio rango cuando coincide con uno de sus extremos: un valor fuera
/// de él hace que AVFoundation lance una excepción (y la app se cerraría).
///
/// SAFETY: `range` es un objeto válido de AVFoundation.
unsafe fn duration_for(range: &AVFrameRateRange, fps: f64) -> Option<CMTime> {
    // SAFETY: ver la función.
    let (min_rate, max_rate, shortest, longest) =
        unsafe { (range.minFrameRate(), range.maxFrameRate(), range.minFrameDuration(), range.maxFrameDuration()) };
    if rate_matches(max_rate, fps) {
        return Some(shortest);
    }
    if rate_matches(min_rate, fps) {
        return Some(longest);
    }
    if !(min_rate < fps && fps < max_rate) {
        return None;
    }
    let wanted = CMTime { value: 1, timescale: fps.round() as i32, flags: CMTimeFlags::Valid, epoch: 0 };
    // SAFETY: tiempos válidos.
    let inside = unsafe { wanted.compare(shortest) >= 0 && wanted.compare(longest) <= 0 };
    inside.then_some(wanted)
}

/// Elige el formato de la cámara y fija sus fps a los del lienzo. Sin esto
/// AVFoundation elige un formato cualquiera y, con poca luz, baja los fps
/// (hasta 15 o menos) para alargar la exposición: la cámara va a saltos en el
/// directo. Formato: el más pequeño que llegue al alto del lienzo con sus fps
/// (o, si ninguno llega, el más grande con ellos). Si la cámara no llega a esos
/// fps, los más altos que dé por debajo. Nada de esto debe impedir que se abra.
///
/// SAFETY: `device` es un dispositivo de vídeo válido ya añadido a la sesión,
/// que está dentro de `beginConfiguration`.
unsafe fn lock_camera_format(device: &AVCaptureDevice, canvas_height: u32, fps: u32) {
    let canvas_fps = f64::from(fps.max(1));
    // SAFETY: ver la función; los formatos y sus rangos son de este dispositivo.
    unsafe {
        let formats = device.formats();
        let offered = formats.iter().any(|f| {
            f.videoSupportedFrameRateRanges().iter().any(|r| duration_for(&r, canvas_fps).is_some())
        });
        let fps = if offered {
            canvas_fps
        } else {
            // Los más altos por debajo de los del lienzo (p. ej. 30 en un lienzo a 60).
            let below = formats.iter().flat_map(|f| f.videoSupportedFrameRateRanges().iter().map(|r| r.maxFrameRate()).collect::<Vec<_>>())
                .filter(|rate| *rate < canvas_fps && *rate >= 1.0)
                .fold(0.0, f64::max);
            if below <= 0.0 {
                log::info!("{}: no da {canvas_fps} fps; se usa su formato por defecto", device.localizedName());
                return;
            }
            below
        };
        let mut best: Option<(Retained<AVCaptureDeviceFormat>, (u32, u32), CMTime)> = None;
        for format in formats.iter() {
            let description = format.formatDescription();
            let dims = CMVideoFormatDescriptionGetDimensions(&description);
            let (w, h) = (dims.width.max(0) as u32, dims.height.max(0) as u32);
            let Some(duration) = format.videoSupportedFrameRateRanges().iter().find_map(|r| duration_for(&r, fps)) else {
                continue;
            };
            let better = match &best {
                None => true,
                Some((_, (_, bh), _)) => {
                    let (reaches, best_reaches) = (h >= canvas_height, *bh >= canvas_height);
                    match (reaches, best_reaches) {
                        (true, false) => true,
                        (false, true) => false,
                        (true, true) => h < *bh,
                        (false, false) => h > *bh,
                    }
                }
            };
            if better {
                best = Some((format, (w, h), duration));
            }
        }
        let name = device.localizedName();
        let Some((format, (w, h), duration)) = best else { return };
        if device.lockForConfiguration().is_err() {
            log::warn!("{name}: no se pudo configurar (otra app la controla); se usa su formato por defecto");
            return;
        }
        device.setActiveFormat(&format);
        let auto = objc2::sel!(isAutoVideoFrameRateEnabled);
        let has_auto: bool = msg_send![device, respondsToSelector: auto];
        if !(has_auto && device.isAutoVideoFrameRateEnabled()) {
            device.setActiveVideoMinFrameDuration(duration);
            device.setActiveVideoMaxFrameDuration(duration);
        }
        device.unlockForConfiguration();
        log::info!("{name}: {w}×{h} a {:.0} fps fijos (lienzo a {canvas_fps})", 1.0 / duration.seconds().max(1e-6));
    }
}

/// Cierre de una sesión de AVFoundation (bloquea un rato).
struct SessionTeardown {
    session: Retained<AVCaptureSession>,
    output: DataOutput,
    _sink: Retained<SampleSink>,
    queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: ver `CaptureSession` (mismo contenido); las salidas de datos admiten
// cambiar su delegado desde cualquier hilo.
unsafe impl Send for SessionTeardown {}

impl SessionTeardown {
    fn run(self) {
        // SAFETY: sesión y salida válidas; sin delegado no se encolan más
        // muestras y `exec_sync` espera a las que ya estaban en la cola. Después,
        // nadie puede llamar al receptor y se suelta.
        autoreleasepool(|_| unsafe {
            self.session.stopRunning();
            match &self.output {
                DataOutput::Video(output) => output.setSampleBufferDelegate_queue(None, None),
                DataOutput::Audio(output) => output.setSampleBufferDelegate_queue(None, None),
            }
        });
        self.queue.exec_sync(|| {});
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        let teardown = SessionTeardown {
            session: self.session.clone(),
            output: self.output.clone(),
            _sink: self.sink.clone(),
            queue: self.queue.clone(),
        };
        if IN_CALLBACK.with(Cell::get) == 0 {
            teardown.run();
        } else {
            // Soltada desde una muestra: esperar a la cola desde ella la bloquearía.
            crate::macos::system::spawn_detached("midulive-capture-teardown", move || teardown.run());
        }
    }
}

/// Ajustes de PCM float32 intercalado (formato nativo del mezclador).
pub(crate) fn pcm_settings(rate: u32, channels: u32) -> Retained<objc2_foundation::NSDictionary<NSString, AnyObject>> {
    let rate = rate.clamp(8_000, 384_000);
    let channels = channels.clamp(1, 32);
    nsdict(&[
        (&NSString::from_str("AVFormatIDKey"), &NSNumber::new_u32(u32::from_be_bytes(*b"lpcm")) as &AnyObject),
        (&NSString::from_str("AVSampleRateKey"), &NSNumber::new_f64(rate as f64)),
        (&NSString::from_str("AVNumberOfChannelsKey"), &NSNumber::new_u32(channels)),
        (&NSString::from_str("AVLinearPCMBitDepthKey"), &NSNumber::new_u32(32)),
        (&NSString::from_str("AVLinearPCMIsFloatKey"), &NSNumber::new_bool(true)),
        (&NSString::from_str("AVLinearPCMIsNonInterleaved"), &NSNumber::new_bool(false)),
        (&NSString::from_str("AVLinearPCMIsBigEndianKey"), &NSNumber::new_bool(false)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{BufferPool, ColorMatrix};
    use crate::types::{AudioBlock, SampleHandler};
    use std::time::{Duration, Instant};

    fn test_frame() -> crate::frame::PixelBuffer {
        BufferPool::new(64, 64, PixelFormat::Bgra8, ColorMatrix::Bt709).and_then(|pool| pool.next()).expect("buffer de prueba")
    }

    #[test]
    fn panicking_handler_does_not_unwind_into_system() {
        struct Boom;
        impl SampleHandler for Boom {
            fn video(&self, _: crate::frame::PixelBuffer, _: Instant) {
                panic!("x")
            }
            fn video_idle(&self) {}
            fn audio(&self, _: AudioBlock<'_>) {}
        }
        // Mismo camino que el delegado de SCStream: el pánico no debe propagarse.
        deliver_video_for_test(&Boom, test_frame());
    }

    #[test]
    fn simultaneous_capture_uses_one_deadline_despite_different_callback_latency() {
        let capture = Instant::now();
        for lag_ms in [2, 17, 38] {
            let lag = Duration::from_millis(lag_ms);
            let arrived = capture + lag;
            assert_eq!(capture_deadline(arrived, lag.as_secs_f64(), arrived), capture + CAPTURE_PLAYOUT);
        }
        let late = capture + Duration::from_millis(150);
        let first_sample = late - Duration::from_millis(21);
        assert_eq!(capture_deadline(late, 0.15, first_sample), first_sample);
    }
}
