// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Audio de Windows: WASAPI (micrófono y audio del sistema) y enumeración de
//! dispositivos con `MMDeviceEnumerator`.
//!
//! La captura corre en su propio hilo, que es el único que toca los objetos
//! COM de WASAPI. El resto de la capa neutral sólo ve muestras `AudioBlock`
//! float32 estéreo con la frecuencia real del dispositivo; el mezclador las
//! remuestrea si no son de 48 kHz.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{GUID, IUnknown, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceCollection,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
};
use windows::Win32::Media::MediaFoundation::{MFAudioFormat_Float, MFAudioFormat_PCM};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

use super::com::com_init;
use crate::types::{AudioBlock, AudioSamples, DeviceInfo, SampleHandler, StopReason};

/// `PKEY_Device_FriendlyName`: el nombre que ve el usuario en Ajustes.
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

/// `WAVE_FORMAT_EXTENSIBLE`: el formato real va en `SubFormat`.
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `AUDCLNT_E_UNSUPPORTED_FORMAT`: el mezclador del sistema usa un formato que
/// no sabemos leer (no debería pasar: Windows entrega float32 o PCM).
const AUDCLNT_E_UNSUPPORTED_FORMAT: i32 = 0x8889_0008u32 as i32;

fn enumerator() -> Result<IMMDeviceEnumerator, i32> {
    // SAFETY: COM está inicializado en este hilo; el CLSID es el documentado.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
        .map_err(|e| e.code().0)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `IMMDevice::GetId`, liberando la cadena de COM.
fn endpoint_id(device: &IMMDevice) -> Option<String> {
    // SAFETY: dispositivo válido; la cadena la reserva COM y se libera aquí.
    unsafe {
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const c_void));
        text
    }
}

/// Nombre visible del dispositivo (`PKEY_Device_FriendlyName`).
fn friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: dispositivo y almacén de propiedades válidos; el PROPVARIANT y
    // las cadenas que reserva COM se liberan en este mismo bloque.
    unsafe {
        let store: IPropertyStore = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value: PROPVARIANT = store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME).ok()?;
        let name = PropVariantToStringAlloc(&value).ok().and_then(|text| {
            let owned = text.to_string().ok();
            CoTaskMemFree(Some(text.0 as *const c_void));
            owned
        });
        let _ = PropVariantClear(&mut value);
        name
    }
}

fn describe(device: &IMMDevice) -> Option<DeviceInfo> {
    let id = endpoint_id(device)?;
    let name = friendly_name(device).unwrap_or_else(|| id.clone());
    Some(DeviceInfo { id, name })
}

fn collection(flow: windows::Win32::Media::Audio::EDataFlow) -> Result<IMMDeviceCollection, i32> {
    // SAFETY: enumerador y máscara de estado válidos.
    unsafe { enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }.map_err(|e| e.code().0)
}

fn devices_of(flow: windows::Win32::Media::Audio::EDataFlow) -> Vec<DeviceInfo> {
    let mut out = Vec::new();
    let Ok(_guard) = com_init() else { return out };
    let Ok(list) = collection(flow) else { return out };
    // SAFETY: colección válida; los índices van de 0 a `GetCount()`.
    let count = unsafe { list.GetCount() }.unwrap_or(0);
    for index in 0..count {
        if let Ok(device) = unsafe { list.Item(index) }
            && let Some(info) = describe(&device)
        {
            out.push(info);
        }
    }
    out
}

/// Micrófonos disponibles (la cámara llega con la fase de vídeo por Media
/// Foundation; aquí todavía no se enumera).
pub fn list_devices(video: bool) -> Vec<DeviceInfo> {
    if video { Vec::new() } else { devices_of(eCapture) }
}

pub fn default_device(video: bool) -> Option<DeviceInfo> {
    if video {
        return None;
    }
    let _guard = com_init().ok()?;
    // SAFETY: enumerador válido y rol documentado.
    let device = unsafe { enumerator().ok()?.GetDefaultAudioEndpoint(eCapture, eConsole) }.ok()?;
    describe(&device)
}

/// Identificador del dispositivo `id` (o del predeterminado) si sigue activo.
pub fn connected_device_id(video: bool, id: Option<&str>) -> Option<String> {
    if video {
        return None;
    }
    match id {
        Some(id) => {
            let _guard = com_init().ok()?;
            let list = collection(eCapture).ok()?;
            // SAFETY: colección válida; sólo se leen identificadores.
            let count = unsafe { list.GetCount() }.unwrap_or(0);
            (0..count)
                .filter_map(|index| unsafe { list.Item(index) }.ok())
                .filter_map(|device| endpoint_id(&device))
                .find(|found| found == id)
        }
        None => default_device(false).map(|device| device.id),
    }
}

/// Endpoint de render predeterminado (el que suena ahora mismo).
fn default_render_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    // SAFETY: enumerador válido y rol documentado.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
    endpoint_id(&device)
}

/// Formato del mezclador compartido del dispositivo.
#[derive(Clone, Copy)]
struct MixFormat {
    channels: usize,
    rate: u32,
    bytes: usize,
    float: bool,
}

impl MixFormat {
    fn from_ptr(format: *const WAVEFORMATEX) -> Option<Self> {
        // SAFETY: `format` viene de `GetMixFormat` y es válido mientras no se
        // libere; se lee entero aquí.
        let base = unsafe { &*format };
        let channels = usize::from(base.nChannels);
        if channels == 0 || base.nBlockAlign == 0 {
            return None;
        }
        let bytes = usize::from(base.nBlockAlign) / channels;
        if bytes == 0 {
            return None;
        }
        let mut float = base.wFormatTag == 3; // WAVE_FORMAT_IEEE_FLOAT
        if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
            // SAFETY: el formato extensible empieza por WAVEFORMATEX y
            // `GetMixFormat` reserva el bloque completo. La estructura es
            // `packed(1)`, así que el GUID se copia sin crear una referencia.
            let ext = format as *const WAVEFORMATEXTENSIBLE;
            let sub = unsafe { core::ptr::addr_of!((*ext).SubFormat).read_unaligned() };
            float = sub == MFAudioFormat_Float;
            if !float && sub != MFAudioFormat_PCM {
                return None;
            }
        } else if base.wFormatTag != 1 && !float {
            return None;
        }
        Some(Self { channels, rate: base.nSamplesPerSec, bytes, float })
    }
}

/// Convierte un bloque del mezclador a dos planos float32. Los canales extra
/// (interfaces de más de dos) se descartan, como hace el backend de macOS.
fn convert(format: MixFormat, data: &[u8], frames: usize, left: &mut Vec<f32>, right: &mut Vec<f32>) -> bool {
    let stride = match format.channels.checked_mul(format.bytes) {
        Some(stride) if stride > 0 && data.len() >= frames.saturating_mul(stride) => stride,
        _ => return false,
    };
    left.clear();
    right.clear();
    left.reserve(frames);
    right.reserve(frames);
    for frame in 0..frames {
        let base = frame * stride;
        let sample = |channel: usize| -> f32 {
            if channel >= format.channels {
                return 0.0;
            }
            let at = base + channel * format.bytes;
            // SAFETY: `at + format.bytes <= data.len()` por la comprobación de
            // arriba; se leen con la alineación de `data`.
            // WASAPI entrega siempre muestras little-endian.
            match (format.float, format.bytes) {
                (true, 4) => f32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]),
                (false, 2) => i16::from_le_bytes([data[at], data[at + 1]]) as f32 / 32_768.0,
                (false, 3) => {
                    // 24 bits en 3 bytes con signo: se coloca en lo alto de un
                    // i32 y se desplaza para extender el signo.
                    let raw = i32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0]);
                    (raw << 8 >> 8) as f32 / 8_388_608.0
                }
                (false, 4) => {
                    i32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as f32 / 2_147_483_648.0
                }
                _ => 0.0,
            }
        };
        let first = sample(0);
        left.push(first);
        // Un micrófono mono suena por los dos canales.
        right.push(if format.channels == 1 { first } else { sample(1) });
    }
    true
}

struct Shared {
    handler: Arc<dyn SampleHandler>,
    /// Endpoint abierto ahora mismo (el predeterminado puede cambiar en marcha).
    device_id: Mutex<String>,
    running: AtomicBool,
    stopped: AtomicBool,
    connected: AtomicBool,
    reason: Mutex<Option<StopReason>>,
}

/// Captura de audio en marcha (micrófono o loopback del sistema).
pub struct AudioSource {
    loopback: bool,
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl AudioSource {
    /// Abre un micrófono concreto (o el predeterminado si el pedido ya no
    /// está). `start_now` arranca la entrega de muestras sin esperar a
    /// `start()`.
    pub fn microphone(device_id: Option<&str>, start_now: bool, handler: Arc<dyn SampleHandler>) -> Option<Self> {
        let id = resolve_input(device_id)?.0;
        Self::open(id, false, start_now, handler)
    }

    /// Loopback del dispositivo de salida predeterminado (audio del sistema). Si
    /// el usuario cambia el predeterminado en marcha, la captura pasa al nuevo.
    pub fn system(start_now: bool, handler: Arc<dyn SampleHandler>) -> Option<Self> {
        let _guard = com_init().ok()?;
        let enumerator = enumerator().ok()?;
        let id = default_render_id(&enumerator)?;
        drop(_guard);
        Self::open(id, true, start_now, handler)
    }

    fn open(device_id: String, loopback: bool, start_now: bool, handler: Arc<dyn SampleHandler>) -> Option<Self> {
        let shared = Arc::new(Shared {
            handler,
            device_id: Mutex::new(device_id.clone()),
            running: AtomicBool::new(start_now),
            stopped: AtomicBool::new(false),
            connected: AtomicBool::new(true),
            reason: Mutex::new(None),
        });
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), i32>>();
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("midulive-wasapi".into())
            .spawn(move || run(worker, device_id, loopback, ready_tx));
        let thread = match spawned {
            Ok(thread) => thread,
            Err(error) => {
                log::warn!("No se pudo crear el hilo de audio: {error}");
                return None;
            }
        };
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Some(Self { loopback, shared, thread: Mutex::new(Some(thread)) }),
            Ok(Err(code)) => {
                let _ = thread.join();
                log::warn!("WASAPI no pudo abrir el dispositivo (código {code:#x})");
                None
            }
            Err(_) => {
                shared.stopped.store(true, Ordering::Relaxed);
                let _ = thread.join();
                log::warn!("WASAPI tardó demasiado en abrir el dispositivo");
                None
            }
        }
    }

    pub fn start(&self) {
        if !self.shared.stopped.load(Ordering::Relaxed) {
            self.shared.running.store(true, Ordering::Relaxed);
        }
    }

    /// Pausa la entrega sin cerrar el dispositivo (se puede reanudar).
    pub fn pause(&self) {
        self.shared.running.store(false, Ordering::Relaxed);
    }

    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Relaxed) && !self.shared.stopped.load(Ordering::Relaxed)
    }

    /// ¿Sigue activo el dispositivo? Se vuelve a enumerar para no compartir
    /// objetos COM entre hilos.
    pub fn device_connected(&self) -> bool {
        if !self.shared.connected.load(Ordering::Relaxed) {
            return false;
        }
        let current = self.device_id();
        let _guard = com_init().ok();
        let flow = if self.loopback { eRender } else { eCapture };
        let Ok(list) = collection(flow) else { return true };
        // SAFETY: colección válida; sólo se leen identificadores.
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        (0..count)
            .filter_map(|index| unsafe { list.Item(index) }.ok())
            .filter_map(|device| endpoint_id(&device))
            .any(|found| found == current)
    }

    /// Endpoint abierto (el predeterminado del loopback puede cambiar en marcha).
    pub fn device_id(&self) -> String {
        self.shared.device_id.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Código del sistema si la captura se detuvo sin pedírselo (dispositivo
    /// invalidado, nuevo predeterminado no abrible…). El motor reabre la
    /// captura entera al verlo; si el cambio de dispositivo salió bien, no hay
    /// nada que reportar.
    pub fn stopped_by_system(&self) -> Option<StopReason> {
        if self.shared.stopped.load(Ordering::Relaxed) {
            return None;
        }
        *self.shared.reason.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Cierra el dispositivo y espera al hilo. No se puede reanudar.
    pub fn shutdown(&self) {
        self.shared.running.store(false, Ordering::Relaxed);
        self.shared.stopped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

impl Drop for AudioSource {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Micrófono pedido (si sigue activo) o el predeterminado.
fn resolve_input(device_id: Option<&str>) -> Option<(String, String)> {
    if let Some(id) = device_id
        && let Some(found) = look_up(eCapture, id)
    {
        return Some(found);
    }
    let _guard = com_init().ok()?;
    // SAFETY: enumerador válido y rol documentado.
    let device = unsafe { enumerator().ok()?.GetDefaultAudioEndpoint(eCapture, eConsole) }.ok()?;
    let info = describe(&device)?;
    Some((info.id, info.name))
}

fn look_up(flow: windows::Win32::Media::Audio::EDataFlow, wanted: &str) -> Option<(String, String)> {
    let _guard = com_init().ok()?;
    let list = collection(flow).ok()?;
    // SAFETY: colección válida; sólo se leen propiedades de cada dispositivo.
    let count = unsafe { list.GetCount() }.unwrap_or(0);
    (0..count)
        .filter_map(|index| unsafe { list.Item(index) }.ok())
        .filter_map(|device| describe(&device))
        .find(|info| info.id == wanted)
        .map(|info| (info.id, info.name))
}

/// Cada cuánto se comprueba si cambió el dispositivo de salida predeterminado.
const DEFAULT_POLL: Duration = Duration::from_secs(1);

fn run(shared: Arc<Shared>, mut device_id: String, loopback: bool, ready: mpsc::Sender<Result<(), i32>>) {
    let _com = match com_init() {
        Ok(guard) => guard,
        Err(code) => {
            let _ = ready.send(Err(code));
            return;
        }
    };
    let enumerator = match enumerator() {
        Ok(enumerator) => enumerator,
        Err(code) => {
            let _ = ready.send(Err(code));
            return;
        }
    };
    let opened = match open_client(&enumerator, &device_id, loopback) {
        Ok(opened) => opened,
        Err(code) => {
            let _ = ready.send(Err(code));
            return;
        }
    };
    let (mut client, mut capture, mut format) = opened;
    if ready.send(Ok(())).is_err() {
        return;
    }
    let mut started = false;
    let mut failures = 0u32;
    let mut last_data = Instant::now();
    let mut next_silence = Instant::now();
    // La primera comprobación es nada más empezar, por si cambió el
    // predeterminado mientras se abría el dispositivo.
    let mut default_poll = Instant::now();
    let sleep = if loopback { Duration::from_millis(5) } else { Duration::from_millis(8) };
    while !shared.stopped.load(Ordering::Relaxed) {
        // El loopback sigue al dispositivo de salida predeterminado: si el
        // usuario pasa a otros auriculares o a otro altavoz, se reabre el
        // cliente sobre el nuevo endpoint. Si no se pudo, se pide reabrir la
        // captura entera (`stopped_by_system`), como haría el motor.
        if loopback && Instant::now() >= default_poll {
            default_poll = Instant::now() + DEFAULT_POLL;
            if let Some(new_id) = default_render_id(&enumerator)
                && new_id != device_id
            {
                match open_client(&enumerator, &new_id, loopback) {
                    Ok((new_client, new_capture, new_format)) => {
                        log::info!("El audio del sistema pasa al nuevo dispositivo de salida predeterminado");
                        if started {
                            // SAFETY: cliente válido, abierto en este hilo.
                            let _ = unsafe { client.Stop() };
                        }
                        client = new_client;
                        capture = new_capture;
                        format = new_format;
                        device_id = new_id;
                        *shared.device_id.lock().unwrap_or_else(|e| e.into_inner()) = device_id.clone();
                        started = false;
                        failures = 0;
                        last_data = Instant::now();
                        next_silence = last_data;
                    }
                    Err(code) => {
                        log::warn!("No se pudo abrir el nuevo dispositivo de audio predeterminado (código {code:#x}); se reabre la captura");
                        shared.connected.store(false, Ordering::Relaxed);
                        *shared.reason.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(StopReason::System(i64::from(code)));
                        break;
                    }
                }
            }
        }
        let running = shared.running.load(Ordering::Relaxed);
        if running != started {
            // SAFETY: cliente válido; Start/Stop se pueden llamar desde este hilo.
            let result = unsafe { if running { client.Start() } else { client.Stop() } };
            match result {
                Ok(()) => {
                    started = running;
                    last_data = Instant::now();
                    next_silence = last_data;
                }
                Err(error) => {
                    log::warn!("WASAPI no pudo {} la captura: {error}", if running { "arrancar" } else { "parar" });
                    failures += 1;
                    if failures >= 3 {
                        *shared.reason.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(StopReason::System(error.code().0 as i64));
                        shared.connected.store(false, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        if !started {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        match drain(&capture, &shared, format) {
            Ok(true) => {
                failures = 0;
                last_data = Instant::now();
            }
            Ok(false) => failures = 0,
            Err(code) => {
                if code == AUDCLNT_E_DEVICE_INVALIDATED.0 {
                    shared.connected.store(false, Ordering::Relaxed);
                    *shared.reason.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(StopReason::System(i64::from(code)));
                    break;
                }
                failures += 1;
                if failures.is_power_of_two() {
                    log::warn!("WASAPI falló al leer audio (código {code:#x})");
                }
            }
        }
        // El loopback de un dispositivo de salida inactivo no entrega paquetes
        // (ni siquiera silencio). El motor espera un flujo continuo: si hace un
        // rato que no llega nada, se rellena con silencio del tamaño justo.
        if loopback && last_data.elapsed() >= Duration::from_millis(30) {
            let now = Instant::now();
            if now >= next_silence {
                let frames = (format.rate / 50).max(1) as usize; // 20 ms
                let (left, right) = (vec![0.0; frames], vec![0.0; frames]);
                shared.handler.audio(AudioBlock {
                    samples: AudioSamples::F32Planar { left: &left, right: &right },
                    frames,
                    rate: format.rate,
                    at: now,
                });
                next_silence = now + Duration::from_millis(20);
            }
        }
        std::thread::sleep(sleep);
    }
    if started {
        // SAFETY: cliente válido.
        let _ = unsafe { client.Stop() };
    }
}

fn own_error(error: windows::core::Error) -> i32 {
    error.code().0
}

fn open_client(
    enumerator: &IMMDeviceEnumerator,
    device_id: &str,
    loopback: bool,
) -> Result<(IAudioClient, IAudioCaptureClient, MixFormat), i32> {
    let id = wide(device_id);
    // SAFETY: cadena terminada en cero y enumerador válido.
    let device = unsafe { enumerator.GetDevice(PCWSTR(id.as_ptr())) }.map_err(own_error)?;
    // SAFETY: dispositivo válido; el cliente se crea en este hilo con COM.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(own_error)?;
    // SAFETY: cliente válido; el mezclador reserva el formato con COM.
    let raw = unsafe { client.GetMixFormat() }.map_err(own_error)?;
    let format = MixFormat::from_ptr(raw);
    let flags = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
    // SAFETY: `raw` es el formato del mezclador y sigue vivo hasta después de
    // `Initialize`; el búfer de 1 s es el recomendado en modo compartido.
    let initialized = unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 10_000_000, 0, raw, None) };
    unsafe { CoTaskMemFree(Some(raw as *const c_void)) };
    initialized.map_err(own_error)?;
    let format = format.ok_or(AUDCLNT_E_UNSUPPORTED_FORMAT)?;
    // SAFETY: cliente inicializado; la interfaz de captura pertenece a él.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(own_error)?;
    Ok((client, capture, format))
}

/// Vacía lo que haya pendiente en el cliente de captura.
fn drain(capture: &IAudioCaptureClient, shared: &Shared, format: MixFormat) -> Result<bool, i32> {
    let mut delivered = false;
    loop {
        if shared.stopped.load(Ordering::Relaxed) || !shared.running.load(Ordering::Relaxed) {
            return Ok(delivered);
        }
        // SAFETY: cliente de captura válido.
        let pending = unsafe { capture.GetNextPacketSize() }.map_err(own_error)?;
        if pending == 0 {
            return Ok(delivered);
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        // SAFETY: punteros de salida locales válidos.
        unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }.map_err(own_error)?;
        if frames == 0 {
            // SAFETY: se devuelve el paquete aunque venga vacío.
            unsafe { capture.ReleaseBuffer(0) }.map_err(own_error)?;
            continue;
        }
        let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
        let mut left = Vec::new();
        let mut right = Vec::new();
        let readable = if silent || data.is_null() {
            left.resize(frames as usize, 0.0);
            right.resize(frames as usize, 0.0);
            true
        } else {
            // SAFETY: `data` apunta a `frames` del formato del mezclador y sólo
            // se lee durante esta llamada, antes de `ReleaseBuffer`.
            let bytes = unsafe { std::slice::from_raw_parts(data, frames as usize * (format.channels * format.bytes)) };
            convert(format, bytes, frames as usize, &mut left, &mut right)
        };
        // SAFETY: se devuelven exactamente los frames leídos.
        unsafe { capture.ReleaseBuffer(frames) }.map_err(own_error)?;
        if readable {
            shared.handler.audio(AudioBlock {
                samples: AudioSamples::F32Planar { left: &left, right: &right },
                frames: frames as usize,
                rate: format.rate,
                at: Instant::now(),
            });
            delivered = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_enumerable_without_panicking() {
        let microphones = list_devices(false);
        for device in &microphones {
            assert!(!device.id.is_empty());
            assert!(!device.name.is_empty());
        }
        assert!(list_devices(true).is_empty());
        if let Some(default) = default_device(false) {
            assert!(!default.id.is_empty());
            assert_eq!(connected_device_id(false, Some(&default.id)).as_deref(), Some(default.id.as_str()));
        }
        assert!(connected_device_id(false, Some("no-existe")).is_none());
    }

    #[test]
    fn converts_float_and_pcm() {
        let stereo = MixFormat { channels: 2, rate: 48_000, bytes: 4, float: true };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0.5f32.to_le_bytes());
        bytes.extend_from_slice(&(-0.5f32).to_le_bytes());
        let (mut left, mut right) = (Vec::new(), Vec::new());
        assert!(convert(stereo, &bytes, 1, &mut left, &mut right));
        assert_eq!(left, vec![0.5]);
        assert_eq!(right, vec![-0.5]);

        let mono16 = MixFormat { channels: 1, rate: 44_100, bytes: 2, float: false };
        let mut left = Vec::new();
        let mut right = Vec::new();
        assert!(convert(mono16, &16_384i16.to_le_bytes(), 1, &mut left, &mut right));
        assert_eq!(left, right);
        assert!((left[0] - 0.5).abs() < 0.001);
    }

    struct Hearing(mpsc::Sender<(usize, u32)>);

    impl SampleHandler for Hearing {
        fn video(&self, _frame: crate::frame::PixelBuffer, _at: Instant) {}

        fn video_idle(&self) {}

        fn audio(&self, block: AudioBlock<'_>) {
            let _ = self.0.send((block.frames, block.rate));
        }
    }

    #[test]
    fn captures_microphone_blocks() {
        // Sin micrófono (máquinas de integración) no hay nada que comprobar.
        if default_device(false).is_none() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let source = AudioSource::microphone(None, true, Arc::new(Hearing(tx))).expect("abrir el micrófono");
        let block = rx.recv_timeout(Duration::from_secs(3));
        source.shutdown();
        let (frames, rate) = block.expect("bloques de audio del micrófono");
        assert!(frames > 0);
        assert!(rate >= 8_000);
    }

    #[test]
    fn captures_system_loopback_blocks() {
        // Sin salida de audio no hay loopback que abrir.
        let audible = {
            let Ok(_guard) = com_init() else { return };
            // SAFETY: enumerador y rol documentados.
            unsafe { enumerator().ok().and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole).ok()) }.is_some()
        };
        if !audible {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let source = AudioSource::system(true, Arc::new(Hearing(tx))).expect("abrir el loopback");
        // El endpoint abierto es el predeterminado y no hay paradas del sistema.
        let default = {
            let Ok(_guard) = com_init() else { return };
            // SAFETY: enumerador y rol documentados.
            enumerator().ok().and_then(|e| default_render_id(&e))
        };
        assert_eq!(default, Some(source.device_id()));
        assert!(source.stopped_by_system().is_none());
        let block = rx.recv_timeout(Duration::from_secs(3));
        source.shutdown();
        // Parado a propósito: no hay nada que reportar.
        assert!(source.stopped_by_system().is_none());
        let (frames, rate) = block.expect("bloques de audio del sistema");
        assert!(frames > 0);
        assert!(rate >= 8_000);
    }
}
