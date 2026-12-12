// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Captura de pantalla y de ventanas en Windows.
//!
//! Enumeración real de pantallas y ventanas con Win32 y tres backends de
//! captura a frames BGRA en memoria: Windows.Graphics.Capture (WGC) sobre
//! Direct3D 11 cuando el sistema lo soporta, DXGI Desktop Duplication para
//! pantallas y GDI (`BitBlt` para pantallas, `PrintWindow` para ventanas) como
//! última reserva. La API neutral no cambia.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::core::{BOOL, IInspectable, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice,
    IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
    EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetDC, GetDIBits,
    GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
    DEVMODEW, DIB_RGB_COLORS, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, HDC, HGDIOBJ, HMONITOR,
    MONITORINFO, MONITORINFOEXW, RGBQUAD, ROP_CODE, SRCCOPY,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, DrawIconEx, EnumWindows, GetCursorInfo, GetIconInfo, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    MSG, PM_REMOVE, PeekMessageW, TranslateMessage, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON,
    ICONINFO,
};

pub use crate::types::{
    AudioBlock, AudioSamples, DeviceInfo, DisplayInfo, FrameInterval, Permission, SampleHandler, ShareDisplay,
    ShareWindow, ShareableContent, StopReason, StreamOptions, StreamTarget, WindowInfo,
};
use crate::types::PixelFormat;
use crate::windows::audio;
use crate::windows::camera;
use crate::windows::frame::{self, BufferPool, ColorMatrix, PixelBuffer};

/// `PW_RENDERFULLCONTENT`: captura también el contenido de ventanas que se
/// dibujan con aceleración (navegadores, apps de la Store).
const RENDER_FULL_CONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

// ---------- Pantallas ----------

/// Una pantalla conectada, en píxeles físicos y con el origen del escritorio
/// virtual (puede ser negativo: hay monitores a la izquierda del principal).
pub(crate) struct Monitor {
    pub id: u32,
    /// `HMONITOR` de la enumeración, para WGC. Se guarda como `isize` porque
    /// cruza al hilo de captura (los handles de Win32 son valores).
    pub handle: isize,
    /// Identificador estable entre reconexiones: el dispositivo GDI
    /// (`\\.\DISPLAY1`).
    pub name: String,
    /// Nombre comercial del monitor, si el sistema lo da.
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub primary: bool,
}

/// Identificador de 32 bits estable a partir del nombre del dispositivo.
fn display_id(name: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &byte in name.as_bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

unsafe extern "system" fn monitor_callback(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` es el `&mut Vec<HMONITOR>` que pasa `monitors()`, válido
    // durante toda la enumeración (Win32 la hace de forma síncrona).
    let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    list.push(monitor);
    TRUE
}

fn friendly_name(device: &str) -> String {
    let name = wide(device);
    let mut info = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    // SAFETY: nombre de dispositivo válido y estructura inicializada; sólo lee.
    let ok = unsafe { EnumDisplayDevicesW(PCWSTR(name.as_ptr()), 0, &mut info, 0) };
    if ok.as_bool() { from_wide(&info.DeviceString) } else { String::new() }
}

fn refresh_hz(device: &str) -> f64 {
    let name = wide(device);
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: nombre válido y `DEVMODEW` con `dmSize` relleno; sólo lee.
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
    if ok.as_bool() { f64::from(mode.dmDisplayFrequency) } else { 0.0 }
}

/// Pantallas conectadas, en el orden en que las enumera el sistema.
pub(crate) fn monitors() -> Vec<Monitor> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: el callback sólo escribe en `handles`, que vive durante la llamada.
    let ok = unsafe {
        EnumDisplayMonitors(None, None, Some(monitor_callback), LPARAM(&mut handles as *mut _ as isize))
    };
    if !ok.as_bool() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO { cbSize: size_of::<MONITORINFOEXW>() as u32, ..Default::default() },
            ..Default::default()
        };
        // SAFETY: handle de la enumeración; `info` declara su tamaño y es local.
        let ok = unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) };
        if !ok.as_bool() {
            continue;
        }
        let rect = info.monitorInfo.rcMonitor;
        let name = from_wide(&info.szDevice);
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width == 0 || height == 0 {
            continue;
        }
        out.push(Monitor {
            id: display_id(&name),
            handle: handle.0 as isize,
            label: friendly_name(&name),
            name: name.clone(),
            x: rect.left,
            y: rect.top,
            width,
            height,
            refresh_hz: refresh_hz(&name),
            primary: info.monitorInfo.dwFlags & 1 != 0,
        });
    }
    out
}

pub fn display_uuid(id: u32) -> String {
    monitors().into_iter().find(|m| m.id == id).map(|m| m.name).unwrap_or_default()
}

pub fn display_names() -> HashMap<u32, String> {
    monitors()
        .into_iter()
        .map(|m| {
            let name = if m.label.is_empty() { m.name } else { m.label };
            (m.id, name)
        })
        .collect()
}

/// Pantalla principal (la que el sistema marca como tal).
pub fn main_display_id() -> u32 {
    let all = monitors();
    all.iter().find(|m| m.primary).or_else(|| all.first()).map(|m| m.id).unwrap_or(0)
}

// ---------- Ventanas ----------

/// Una ventana capturable.
pub(crate) struct WindowEntry {
    pub hwnd: isize,
    pub title: String,
    pub app: Option<(String, i32)>,
    pub width: u32,
    pub height: u32,
}

fn exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: sólo abre el proceso para consultar su ruta; el handle se cierra
    // antes de volver y no se usa ningún buffer fuera de su ámbito.
    unsafe {
        let handle: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        let file = path.rsplit(['\\', '/']).next()?;
        Some(file.strip_suffix(".exe").unwrap_or(file).to_string())
    }
}

unsafe extern "system" fn window_callback(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` es el `&mut Vec<WindowEntry>` de `windows()`.
    let list = unsafe { &mut *(data.0 as *mut Vec<WindowEntry>) };
    // SAFETY: sólo se consultan propiedades de la ventana; no se modifica.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return TRUE;
        }
        let mut title = vec![0u16; len as usize + 1];
        if GetWindowTextW(hwnd, &mut title) <= 0 {
            return TRUE;
        }
        let title = from_wide(&title);
        if title.trim().is_empty() {
            return TRUE;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return TRUE;
        }
        let width = (rect.right - rect.left).max(0) as u32;
        let height = (rect.bottom - rect.top).max(0) as u32;
        if width < 32 || height < 32 {
            return TRUE;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let entry = WindowEntry {
            hwnd: hwnd.0 as isize,
            title,
            app: exe_name(pid).map(|name| (name, pid as i32)),
            width,
            height,
        };
        list.push(entry);
    }
    TRUE
}

/// Ventanas visibles con título y tamaño útil.
pub(crate) fn windows() -> Vec<WindowEntry> {
    let mut list: Vec<WindowEntry> = Vec::new();
    // SAFETY: el callback sólo escribe en `list`, que vive durante la llamada.
    let _ = unsafe { EnumWindows(Some(window_callback), LPARAM(&mut list as *mut _ as isize)) };
    list
}

/// `StreamTarget::Window` usa 32 bits: los handles de Win32 son índices del
/// kernel que caben en 32 bits (van con signo extendido en x64), así que se
/// conservan completos.
fn window_id(hwnd: isize) -> u32 {
    hwnd as u32
}

fn hwnd_from_id(id: u32) -> Option<isize> {
    windows().into_iter().find(|w| window_id(w.hwnd) == id).map(|w| w.hwnd)
}

// ---------- Contenido capturable ----------

/// Contenido capturable: pantallas y ventanas.
pub struct Shareable {
    displays: Vec<ShareDisplay>,
    windows: Vec<ShareWindow>,
}

impl Shareable {
    pub fn displays(&self) -> Vec<ShareDisplay> {
        self.displays.clone()
    }

    pub fn windows(&self) -> Vec<ShareWindow> {
        self.windows.clone()
    }
}

/// Enumera pantallas y ventanas. `on_screen_only` no cambia nada en Windows:
/// no hay un centro de notificaciones aparte que ocultar.
pub fn fetch_shareable(_on_screen_only: bool, then: impl Fn(Option<&Shareable>) + Send + 'static) {
    let displays = monitors()
        .into_iter()
        .map(|m| ShareDisplay { id: m.id, width: m.width, height: m.height })
        .collect();
    let windows = windows()
        .into_iter()
        .map(|w| ShareWindow {
            id: window_id(w.hwnd),
            title: w.title,
            app: w.app,
            layer: 0,
            width: f64::from(w.width),
            height: f64::from(w.height),
        })
        .collect();
    let content = Shareable { displays, windows };
    then(Some(&content));
}

/// Windows no tiene un proceso que dibuje avisos sobre la captura.
pub fn notification_center_pids() -> Vec<i32> {
    Vec::new()
}

// ---------- Captura ----------

/// Trabajo compartido entre la aplicación y el hilo de captura.
struct Shared {
    source: Source,
    cursor: bool,
    /// Handle de la ventana de Midulive para excluirla de la captura (WGC).
    /// `None` si no se conoce aún.
    #[allow(dead_code)]
    exclude_hwnd: Option<isize>,
    /// Intervalo mínimo entre frames, en microsegundos.
    interval_us: AtomicU64,
    pool: BufferPool,
    canvas: (u32, u32),
    stopped: AtomicBool,
}

enum Source {
    Display { handle: isize, x: i32, y: i32, width: u32, height: u32 },
    Window { hwnd: isize },
    /// Sólo audio del sistema: un frame diminuto para no romper el motor.
    AudioOnly,
}

/// Captura de pantalla o ventana en marcha.
pub struct ScreenStream {
    display_id: Option<u32>,
    shared: Arc<Shared>,
    reason: Arc<Mutex<Option<StopReason>>>,
    /// Loopback del sistema cuando el destino es `StreamTarget::SystemAudio`.
    audio: Option<audio::AudioSource>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn even(value: u32) -> u32 {
    value.max(2) & !1
}

impl ScreenStream {
    pub fn build(
        _content: &Shareable,
        target: &StreamTarget,
        options: StreamOptions,
        handler: Arc<dyn SampleHandler>,
    ) -> Option<Self> {
        let canvas = (options.canvas.0.max(2.0) as u32, options.canvas.1.max(2.0) as u32);
        let (source, display_id, (width, height)) = match target {
            StreamTarget::Display { id, cursor } => {
                let all = monitors();
                let monitor = all
                    .iter()
                    .find(|m| m.id == *id)
                    // Con `exact_display` nunca se captura otra pantalla.
                    .or_else(|| if options.exact_display { None } else { all.first() })?;
                let _ = cursor;
                (
                    Source::Display {
                        handle: monitor.handle,
                        x: monitor.x,
                        y: monitor.y,
                        width: monitor.width,
                        height: monitor.height,
                    },
                    Some(monitor.id),
                    (monitor.width, monitor.height),
                )
            }
            StreamTarget::Window(id) => {
                let hwnd = hwnd_from_id(*id)?;
                let (width, height) = window_size(hwnd)?;
                (Source::Window { hwnd }, None, (width, height))
            }
            StreamTarget::SystemAudio => (Source::AudioOnly, None, (2, 2)),
        };
        // El lienzo sólo reduce: la captura nunca se amplía.
        let out = match options.pixel_format {
            PixelFormat::Nv12Video | PixelFormat::Nv12Full => {
                (even(width.min(canvas.0)), even(height.min(canvas.1)))
            }
            _ => (width.min(canvas.0).max(2), height.min(canvas.1).max(2)),
        };
        let interval_us = if options.interval.timescale > 0 {
            (options.interval.value.max(1) as u64 * 1_000_000) / options.interval.timescale as u64
        } else {
            1_000_000 / u64::from(options.max_fps.max(1))
        };
        let shared = Arc::new(Shared {
            source,
            cursor: matches!(target, StreamTarget::Display { cursor: true, .. }),
            exclude_hwnd: None,
            interval_us: AtomicU64::new(interval_us.max(1_000)),
            pool: BufferPool::new(out.0, out.1, options.pixel_format, ColorMatrix::Bt709)?,
            canvas: out,
            stopped: AtomicBool::new(false),
        });
        let reason = Arc::new(Mutex::new(None));
        // Sólo audio del sistema: el loopback de WASAPI entrega los bloques y el
        // hilo de captura sigue publicando frames negros para mantener vivo el
        // motor (el audio no depende de que haya imagen).
        let audio = if matches!(target, StreamTarget::SystemAudio) {
            Some(audio::AudioSource::system(true, handler.clone())?)
        } else {
            None
        };
        let thread = spawn_capture(shared.clone(), reason.clone(), handler);
        Some(Self { display_id, shared, reason, audio, thread: Mutex::new(Some(thread)) })
    }

    pub fn start(&self) {}

    pub fn display_id(&self) -> Option<u32> {
        self.display_id
    }

    pub fn stopped_by_system(&self) -> Option<StopReason> {
        if let Some(reason) = *self.reason.lock().unwrap_or_else(|e| e.into_inner()) {
            return Some(reason);
        }
        // El loopback cambia de dispositivo por su cuenta; si al hacerlo no
        // pudo abrir el nuevo predeterminado, pide que se reabra la captura.
        self.audio.as_ref().and_then(|audio| audio.stopped_by_system())
    }

    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        if let Some(audio) = &self.audio {
            audio.shutdown();
        }
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }

    pub fn set_frame_interval(&self, interval: FrameInterval) {
        if interval.timescale <= 0 {
            return;
        }
        let micros = (interval.value.max(1) as u64 * 1_000_000) / interval.timescale as u64;
        self.shared.interval_us.store(micros.max(1_000), Ordering::Relaxed);
    }
}

impl Drop for ScreenStream {
    fn drop(&mut self) {
        self.stop();
    }
}

fn window_size(hwnd: isize) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: handle comprobado de una ventana viva; sólo lee su rectángulo.
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut rect).ok()? };
    Some(((rect.right - rect.left).max(2) as u32, (rect.bottom - rect.top).max(2) as u32))
}

// ---------- Captura con Windows.Graphics.Capture ----------

/// Códigos propios de captura: se registran como `StopReason::System`.
const CAPTURE_FRAME: u32 = 20;
const CAPTURE_SURFACE: u32 = 21;
const CAPTURE_READ: u32 = 22;
const CAPTURE_MAP: u32 = 23;
/// WGC: la ventana o la pantalla capturada se cerró.
const WGC_CLOSED: u32 = 24;
/// DXGI: no se pudo adquirir el frame.
const DXGI_ACQUIRE: u32 = 30;
/// DXGI: el escritorio cambió (bloqueo, modo, UAC); hay que recrear.
const DXGI_ACCESS_LOST: u32 = 31;

/// Una captura WGC en marcha, siempre en el hilo que la creó: las interfaces
/// COM y el pool libre de hilos no cruzan de hilo.
struct WgcCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    /// Hay que retenerlo: al soltar el ítem se pierden sus eventos.
    _item: GraphicsCaptureItem,
    /// Mantiene viva la sesión: al soltarse se detiene la captura.
    _session: GraphicsCaptureSession,
    /// Se activa cuando la ventana o pantalla capturada se cierra.
    closed: Arc<AtomicBool>,
    /// Ventana capturada: si desaparece sin avisar el evento, se usa para
    /// detenerse igualmente.
    window: Option<HWND>,
    /// El manejador tiene que seguir vivo mientras dure la sesión.
    _closed_handler: TypedEventHandler<GraphicsCaptureItem, IInspectable>,
    size: SizeInt32,
    /// Tamaño del canvas de destino (para la textura interna compartida).
    canvas: (u32, u32),
    /// Handle de la ventana de Midulive para excluirla de la captura WGC.
    /// `None` si no se conoce aún.
    #[allow(dead_code)]
    exclude_hwnd: Option<isize>,
    /// Textura GPU compartida reutilizada: WGC copia cada frame a ella con
    /// `CopyResource` y la composición la usa directamente (sin readback a CPU).
    gpu_texture: Option<ID3D11Texture2D>,
    /// Textura de lectura de respaldo (STAGING) si `CopyResource` no puede
    /// usarse (tamaños distintos).
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl WgcCapture {
    fn new(source: &Source, cursor: bool, canvas: (u32, u32), exclude_hwnd: Option<isize>) -> Result<Self, String> {
        let supported = GraphicsCaptureSession::IsSupported().map_err(|error| error.to_string())?;
        if !supported {
            return Err("Windows.Graphics.Capture no está disponible".into());
        }
        let item = capture_item(source).map_err(|error| error.to_string())?;
        let (device, context) =
            super::render::create_device().ok_or_else(|| "no se pudo crear Direct3D 11".to_string())?;
        let dxgi: IDXGIDevice = device.cast().map_err(|error| error.to_string())?;
        // SAFETY: el dispositivo DXGI es válido y se conserva hasta soltar la
        // superficie de WinRT; la llamada sólo lee su identidad.
        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.map_err(|error| error.to_string())?;
        let winrt_device: IDirect3DDevice = inspectable.cast().map_err(|error| error.to_string())?;
        let size = item.Size().map_err(|error| error.to_string())?;
        if size.Width < 2 || size.Height < 2 {
            return Err(format!("tamaño de captura no válido: {}x{}", size.Width, size.Height));
        }
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|error| error.to_string())?;
        let session = pool.CreateCaptureSession(&item).map_err(|error| error.to_string())?;
        // En Windows 10 estas opciones no existen: el error se ignora y la
        // captura sigue con el borde y el cursor que decida el sistema.
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        let _ = session.SetIsBorderRequired(false);
        // El cierre de la ventana llega por evento: así se para en el acto en
        // vez de esperar a que fallen 60 intentos seguidos.
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let handler = TypedEventHandler::new(move |_sender, _args| {
            flag.store(true, Ordering::Relaxed);
            Ok(())
        });
        item.Closed(&handler).map_err(|error| error.to_string())?;
        session.StartCapture().map_err(|error| error.to_string())?;
        let window = match source {
            Source::Window { hwnd } => Some(HWND(*hwnd as *mut _)),
            _ => None,
        };

        // Textura GPU interna compartida: WGC copia cada frame a ella con
        // CopyResource y la composición la usa directamente (sin readback a CPU).
        let gpu_texture = create_shared_texture(
            &device,
            canvas.0,
            canvas.1,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        );

        Ok(Self {
            device,
            context,
            winrt_device,
            pool,
            _item: item,
            _session: session,
            closed,
            window,
            _closed_handler: handler,
            size,
            canvas,
            exclude_hwnd,
            gpu_texture,
            staging: None,
        })
    }

    /// La textura GPU compartida, si se puede crear.
    #[allow(dead_code)]
    fn gpu_texture(&self) -> Option<&ID3D11Texture2D> {
        self.gpu_texture.as_ref()
    }

    /// Excluye la ventana de Midulive de la captura WGC (evita bucle de
    /// retroalimentación al capturar la pantalla completa).
    ///
    /// `SetExcludeFromCapture` está en `IGraphicsCaptureItemInterop2`, que
    /// aún no está en windows-0.62. Se añade la llamada FFI cuando se disponga
    /// de la interfaz.
    #[allow(dead_code)]
    fn apply_exclude_hwnd(&self) {}

    /// La ventana o pantalla de origen se cerró. El evento puede llegar tarde
    /// (o no llegar si el hilo no bombea mensajes), así que la ventana se
    /// comprueba también directamente.
    fn closed(&self) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return true;
        }
        match self.window {
            // SAFETY: consultar un handle no lo modifica; si ya no existe,
            // `IsWindow` devuelve falso.
            Some(hwnd) => unsafe { !IsWindow(Some(hwnd)).as_bool() },
            None => false,
        }
    }

    /// Un frame nuevo en `out`, o `None` si aún no hay novedades (quien llama
    /// republica el último para no romper el ritmo). El frame se cierra
    /// siempre: el pool sólo tiene dos y no entregaría más si se quedaran
    /// retenidos.
    ///
    /// Cuando hay textura GPU compartida, copia la superficie de WinRT a la
    /// textura interna con `CopyResource` (GPU→GPU, sin readback a CPU) y
    /// devuelve `CapturedFrame::Gpu`. Si los tamaños no coinciden o no hay
    /// textura interna, cae a la lectura por CPU (`CapturedFrame::Cpu`).
    fn capture(&mut self, out: &mut Vec<u8>) -> Result<Option<CapturedFrame>, u32> {
        // Algunos eventos de WinRT (el cierre del ítem, entre ellos) llegan
        // como mensajes de este hilo. Este hilo no tiene ventanas propias, así
        // que vaciar la cola no roba mensajes de nadie.
        pump_thread_messages();
        let frame = match self.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            // Sin frame nuevo el pool devuelve error con HRESULT S_OK: no es
            // un fallo, sólo que no hubo cambios desde la última vez.
            Err(_) => return Ok(None),
        };
        let result = (|| {
            let size = frame.ContentSize().map_err(|_| CAPTURE_FRAME)?;
            if size.Width < 2 || size.Height < 2 {
                return Ok(None);
            }
            if size.Width != self.size.Width || size.Height != self.size.Height {
                // La pantalla o la ventana cambió de tamaño: el pool se recrea
                // y este frame ya no sirve.
                let _ = self.pool.Recreate(
                    &self.winrt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    size,
                );
                self.size = size;
                self.staging = None;
                return Ok(None);
            }
            // Intenta textura compartida (GPU→GPU, sin readback a CPU).
            if let Some(gpu) = &self.gpu_texture
                && size.Width as u32 == self.canvas.0
                && size.Height as u32 == self.canvas.1
            {
                let surface = frame
                    .Surface()
                    .and_then(|surface| surface.cast::<IDirect3DDxgiInterfaceAccess>())
                    .and_then(|access| {
                        // SAFETY: la superficie envuelve una textura de nuestro
                        // dispositivo; la interfaz pedida es `ID3D11Texture2D`.
                        unsafe { access.GetInterface::<ID3D11Texture2D>() }
                    })
                    .map_err(|_| CAPTURE_SURFACE)?;
                // SAFETY: la superficie y la textura interna tienen el mismo
                // tamaño y formato; `CopyResource` es GPU→GPU y no implica CPU.
                unsafe {
                    self.context.CopyResource(&surface, gpu);
                }
                let _ = frame.Close();
                return Ok(Some(CapturedFrame::Gpu(
                    gpu.clone(),
                    self.canvas.0,
                    self.canvas.1,
                )));
            }
            // Respaldo: leer a CPU mediante textura de staging.
            let texture = frame
                .Surface()
                .and_then(|surface| surface.cast::<IDirect3DDxgiInterfaceAccess>())
                .and_then(|access| {
                    // SAFETY: la superficie envuelve una textura de nuestro
                    // dispositivo; la interfaz pedida es `ID3D11Texture2D`.
                    unsafe { access.GetInterface::<ID3D11Texture2D>() }
                })
                .map_err(|_| CAPTURE_SURFACE)?;
            read_bgra_texture(&self.device, &self.context, &mut self.staging, &texture, out)?;
            Ok(Some(CapturedFrame::Cpu(
                std::mem::take(out),
                size.Width as u32,
                size.Height as u32,
            )))
        })();
        let _ = frame.Close();
        result
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self._session.Close();
        let _ = self.pool.Close();
    }
}

/// Crea una textura GPU compartida (DEFAULT, SHADER_RESOURCE) que WGC rellena
/// con `CopyResource` cada frame, evitando el readback a CPU.
fn create_shared_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Option<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: el descriptor es válido y la salida apunta a un local.
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture as *mut _))
            .ok()?;
    }
    texture
}

/// Vacía la cola de mensajes del hilo actual. WinRT puede entregar eventos
/// (como el cierre del ítem de captura) por la ventana oculta del apartamento.
fn pump_thread_messages() {
    let mut message = MSG::default();
    // SAFETY: sólo se consumen los mensajes de este hilo; `message` es un
    // local del tamaño que espera la API.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            let _ = DispatchMessageW(&message);
        }
    }
}

/// Copia una textura BGRA de la GPU a `out` como píxeles opacos de arriba
/// abajo, reutilizando la textura de lectura mientras no cambie el tamaño.
fn read_bgra_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    staging: &mut Option<(ID3D11Texture2D, u32, u32)>,
    texture: &ID3D11Texture2D,
    out: &mut Vec<u8>,
) -> Result<(), u32> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `texture` es válida y `desc` es un local del tamaño que espera
    // la API.
    unsafe { texture.GetDesc(&mut desc) };
    if desc.Width < 2 || desc.Height < 2 || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(CAPTURE_READ);
    }
    let (width, height) = (desc.Width, desc.Height);
    let reusable = matches!(staging.as_ref(), Some((_, w, h)) if *w == width && *h == height);
    if !reusable {
        let created =
            super::render::create_staging_texture(device, width, height, DXGI_FORMAT_B8G8R8A8_UNORM)
                .ok_or(CAPTURE_READ)?;
        *staging = Some((created, width, height));
    }
    let staging = staging.as_ref().map(|(texture, _, _)| texture.clone()).ok_or(CAPTURE_READ)?;
    let row = width as usize * 4;
    out.resize(row * height as usize, 0);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: la textura STAGING tiene el mismo tamaño y formato que la de
    // origen; `Map` la expone para lectura hasta `Unmap`, y `out` tiene
    // exactamente `row * height` bytes.
    unsafe {
        context.CopyResource(&staging, texture);
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|_| CAPTURE_MAP)?;
        let pitch = mapped.RowPitch as usize;
        let source = mapped.pData as *const u8;
        for y in 0..height as usize {
            let from = std::slice::from_raw_parts(source.add(y * pitch), row);
            let to = &mut out[y * row..(y + 1) * row];
            to.copy_from_slice(from);
            // El escritorio es opaco: el compositor trata el BGRA como
            // premultiplicado y un alfa 0 lo volvería negro.
            for pixel in to.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        context.Unmap(&staging, 0);
    }
    Ok(())
}

/// Elemento de captura WGC para la pantalla o la ventana del origen.
fn capture_item(source: &Source) -> windows::core::Result<GraphicsCaptureItem> {
    let interop: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: el handle viene de la enumeración de Win32 y sigue vivo mientras
    // dura la captura; la fábrica sólo lee sus propiedades.
    unsafe {
        match source {
            Source::Display { handle, .. } => interop.CreateForMonitor(HMONITOR(*handle as *mut _)),
            Source::Window { hwnd } => interop.CreateForWindow(HWND(*hwnd as *mut _)),
            Source::AudioOnly => Err(windows::Win32::Foundation::E_INVALIDARG.into()),
        }
    }
}

// ---------- Captura con DXGI Desktop Duplication ----------

/// Duplicación del escritorio para una pantalla. Sólo se usa cuando WGC no
/// está disponible; no compone el cursor del sistema.
struct DxgiCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    size: (u32, u32),
    /// Rotación del escritorio respecto al sistema de coordenadas de captura.
    rotation: DXGI_MODE_ROTATION,
    /// Coordenadas del monitor en el escritorio (origen de la captura).
    desktop_origin: (i32, i32),
    /// Si se pide el cursor del sistema, se compone encima del frame.
    cursor: bool,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

enum Acquired {
    Frame { duplication: IDXGIOutputDuplication, resource: IDXGIResource },
    Timeout,
    Lost,
    Failed,
}

impl DxgiCapture {
    fn new(source: &Source, cursor: bool) -> Result<Self, String> {
        let Source::Display { handle, .. } = source else {
            return Err("DXGI sólo captura pantallas".into());
        };
        let (device, context) =
            super::render::create_device().ok_or_else(|| "no se pudo crear Direct3D 11".to_string())?;
        let dxgi: IDXGIDevice = device.cast().map_err(|error| error.to_string())?;
        // SAFETY: el dispositivo DXGI es válido y la lista de salidas se
        // consulta con un índice acotado.
        let adapter = unsafe { dxgi.GetAdapter() }.map_err(|error| error.to_string())?;
        let mut output = None;
        let mut desktop_origin = (0, 0);
        for index in 0..16 {
            // SAFETY: `EnumOutputs` devuelve error al pasar del último.
            let Ok(candidate) = (unsafe { adapter.EnumOutputs(index) }) else {
                break;
            };
            // SAFETY: la salida es válida; el descriptor se copia a un local.
            let Ok(desc) = (unsafe { candidate.GetDesc() }) else {
                continue;
            };
            if desc.AttachedToDesktop.as_bool() && desc.Monitor.0 as isize == *handle {
                output = Some(candidate);
                // SAFETY: `DesktopCoordinates` es un `RECT` válido del descriptor.
                desktop_origin = (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
                break;
            }
        }
        let output =
            output.ok_or_else(|| "la pantalla no está en el adaptador de Direct3D".to_string())?;
        let output: IDXGIOutput1 = output.cast().map_err(|error| error.to_string())?;
        let mut capture = Self {
            device,
            context,
            output,
            duplication: None,
            size: (0, 0),
            rotation: DXGI_MODE_ROTATION_IDENTITY,
            desktop_origin,
            cursor,
            staging: None,
        };
        capture.reacquire().map_err(|_| {
            "no se pudo duplicar el escritorio (¿pantalla girada o en otro adaptador?)".to_string()
        })?;
        Ok(capture)
    }

    /// (Re)crea la duplicación: el escritorio cambió de modo o se bloqueó y
    /// la anterior deja de ser válida.
    fn reacquire(&mut self) -> Result<(), u32> {
        // Soltar la anterior antes de pedir otra: DXGI sólo admite una.
        self.duplication = None;
        // SAFETY: la salida y el dispositivo siguen vivos; la duplicación se
        // guarda y se suelta con la estructura.
        let duplication =
            unsafe { self.output.DuplicateOutput(&self.device) }.map_err(|_| DXGI_ACCESS_LOST)?;
        // SAFETY: la duplicación es válida; el descriptor se copia a un local.
        let desc = unsafe { duplication.GetDesc() };
        if desc.ModeDesc.Width < 2 || desc.ModeDesc.Height < 2 {
            return Err(DXGI_ACQUIRE);
        }
        self.size = (desc.ModeDesc.Width, desc.ModeDesc.Height);
        // Guarda la rotación del escritorio: el lector rota los píxeles al
        // entregar el frame, así que DXGI sirve incluso si el escritorio está
        // girado 90, 180 o 270 grados.
        self.rotation = desc.Rotation;
        self.staging = None;
        self.duplication = Some(duplication);
        Ok(())
    }

    fn acquire(&self) -> Acquired {
        let Some(duplication) = self.duplication.as_ref() else {
            return Acquired::Lost;
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: la duplicación es válida; `info` y `resource` son locales y
        // el recurso queda retenido hasta `ReleaseFrame`.
        match unsafe { duplication.AcquireNextFrame(0, &mut info, &mut resource) } {
            Ok(()) => match resource {
                Some(resource) => Acquired::Frame { duplication: duplication.clone(), resource },
                None => Acquired::Failed,
            },
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => Acquired::Timeout,
            Err(error) if error.code() == DXGI_ERROR_ACCESS_LOST => Acquired::Lost,
            Err(_) => Acquired::Failed,
        }
    }

    fn capture(&mut self, out: &mut Vec<u8>) -> Result<Option<(u32, u32)>, u32> {
        let (duplication, resource) = match self.acquire() {
            Acquired::Frame { duplication, resource } => (duplication, resource),
            Acquired::Timeout => return Ok(None),
            Acquired::Lost => {
                // Bloqueo de sesión, cambio de modo o UAC: se recrea y se
                // espera al siguiente frame.
                self.reacquire()?;
                return Ok(None);
            }
            Acquired::Failed => return Err(DXGI_ACQUIRE),
        };
        let result = (|| {
            let texture: ID3D11Texture2D = resource.cast().map_err(|_| DXGI_ACQUIRE)?;
            read_bgra_texture(&self.device, &self.context, &mut self.staging, &texture, out)?;
            // Rota los píxeles si el escritorio está girado: DXGI entrega el
            // frame en coordenadas del adaptador, no en las de pantalla.
            let (w, h) = self.size;
            if self.rotation != DXGI_MODE_ROTATION_IDENTITY {
                *out = rotate_bgra(out, w, h, self.rotation);
            }
            // El cursor del sistema no va en la textura de DXGI: se compone
            // encima si se pide y el escritorio no está girado (la rotación
            // desplaza el cursor y se deja para un corte posterior).
            if self.cursor && self.rotation == DXGI_MODE_ROTATION_IDENTITY {
                unsafe { draw_cursor_on_buffer(out, w, h, self.desktop_origin) };
            }
            let delivered = match self.rotation.0 {
                2 | 4 => (h, w),
                _ => (w, h),
            };
            Ok(Some(delivered))
        })();
        // SAFETY: el frame se suelta después de copiarlo y antes de pedir otro.
        let _ = unsafe { duplication.ReleaseFrame() };
        result
    }
}

/// Rota los píxeles BGRA de `src` (fila principal, arriba abajo, `width ×
/// height` píxeles de 4 bytes) según `rotation` y devuelve el resultado en
/// un nuevo búfer. Para rotaciones de 90 y 270 grados el tamaño se invierte.
fn rotate_bgra(src: &[u8], width: u32, height: u32, rotation: DXGI_MODE_ROTATION) -> Vec<u8> {
    if rotation == DXGI_MODE_ROTATION_IDENTITY {
        return src.to_vec();
    }
    let (w, h) = (width as usize, height as usize);
    match rotation.0 {
        3 => {
            // ROTATE180: mismo tamaño, cada píxel va a (w-1-x, h-1-y).
            let mut out = vec![0u8; src.len()];
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let di = ((h - 1 - y) * w + (w - 1 - x)) * 4;
                    out[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
            out
        }
        2 => {
            // ROTATE90: tamaño (h × w): (x, y) → (y, w-1-x).
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let di = ((w - 1 - x) * h + y) * 4;
                    out[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
            out
        }
        4 => {
            // ROTATE270: tamaño (h × w): (x, y) → (h-1-y, x).
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let si = (y * w + x) * 4;
                    let di = (x * h + (h - 1 - y)) * 4;
                    out[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
            out
        }
        _ => src.to_vec(),
    }
}

/// Dibuja el cursor del sistema encima de `out` (BGRA, arriba abajo,
/// `width × height` píxeles de 4 bytes), en coordenadas locales de la
/// captura. `origin` es el origen del monitor en el escritorio. Si el cursor
/// no está visible o no se puede leer, no se dibuja nada.
unsafe fn draw_cursor_on_buffer(out: &mut [u8], width: u32, height: u32, origin: (i32, i32)) {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: estructura local con `cbSize` relleno.
    if unsafe { GetCursorInfo(&mut info) }.is_err()
        || info.flags.0 & CURSOR_SHOWING.0 == 0
    {
        return;
    }
    let mut icon = ICONINFO::default();
    // SAFETY: cursor del sistema; `icon` es local y sus mapas de bits se
    // liberan al final de esta función.
    if unsafe { GetIconInfo(HICON(info.hCursor.0), &mut icon) }.is_err() {
        return;
    }
    let hotspot = (icon.xHotspot as i32, icon.yHotspot as i32);
    let cursor_x = info.ptScreenPos.x - origin.0 - hotspot.0;
    let cursor_y = info.ptScreenPos.y - origin.1 - hotspot.1;

    // SAFETY: `mem_dc` es un DC de memoria creado y destruido aquí.
    let mem_dc = unsafe { CreateCompatibleDC(None) };
    if mem_dc.is_invalid() {
        unsafe { release_icon_bitmaps(&icon) };
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down, igual que `out`
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `bmi` describe un DIB 32bpp BGRA top-down; `bits` recibe el
    // puntero a la memoria asignada por `CreateDIBSection`.
    let dib_result = unsafe {
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
    };
    let Ok(dib) = dib_result else {
        let _ = unsafe { DeleteDC(mem_dc) };
        unsafe { release_icon_bitmaps(&icon) };
        return;
    };
    let old = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };
    let len = (width as usize) * (height as usize) * 4;
    // Copia el frame al bitmap, dibuja el cursor y copia el resultado de
    // vuelta a `out`.
    unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), bits as *mut u8, len) };
    // SAFETY: `mem_dc` tiene seleccionado el DIB de 32bpp; `DrawIconEx`
    // compone el cursor con su máscara de alpha.
    let _ = unsafe {
        DrawIconEx(
            mem_dc,
            cursor_x,
            cursor_y,
            HICON(info.hCursor.0),
            0,
            0,
            0,
            None,
            DI_NORMAL,
        )
    };
    unsafe { std::ptr::copy_nonoverlapping(bits as *mut u8, out.as_mut_ptr(), len) };
    // SAFETY: equilibra los objetos GDI creados/seleccionados aquí.
    unsafe { SelectObject(mem_dc, old) };
    let _ = unsafe { DeleteObject(HGDIOBJ(dib.0)) };
    let _ = unsafe { DeleteDC(mem_dc) };
    unsafe { release_icon_bitmaps(&icon) };
}

/// Libera los mapas de bits que `GetIconInfo` duplicó del cursor del sistema.
unsafe fn release_icon_bitmaps(icon: &ICONINFO) {
    if !icon.hbmColor.is_invalid() {
        let _ = unsafe { DeleteObject(HGDIOBJ(icon.hbmColor.0)) };
    }
    if !icon.hbmMask.is_invalid() {
        let _ = unsafe { DeleteObject(HGDIOBJ(icon.hbmMask.0)) };
    }
}

// ---------- Selección de backend ----------

enum Backend {
    Wgc(WgcCapture),
    Dxgi(DxgiCapture),
    Gdi {
        /// Ventana de origen, para notar su cierre sin esperar a los fallos.
        window: Option<HWND>,
    },
}

/// Resultado de capturar un frame: datos de CPU (GDI/DXGI) o textura GPU
/// compartida (WGC).
enum CapturedFrame {
    Cpu(Vec<u8>, u32, u32),
    Gpu(ID3D11Texture2D, u32, u32),
}

impl Backend {
    fn capture(&mut self, shared: &Shared, out: &mut Vec<u8>) -> Result<Option<CapturedFrame>, u32> {
        match self {
            Self::Wgc(capture) => capture.capture(out),
            Self::Dxgi(capture) => capture
                .capture(out)
                .map(|o| o.map(|(w, h)| CapturedFrame::Cpu(std::mem::take(out), w, h))),
            Self::Gdi { .. } => capture_frame(shared, out)
                .map(|(w, h)| Some(CapturedFrame::Cpu(std::mem::take(out), w, h))),
        }
    }

    fn closed(&self) -> bool {
        // SAFETY: consultar un handle no lo modifica; si ya no existe,
        // `IsWindow` devuelve falso.
        let gone = |hwnd: &HWND| unsafe { !IsWindow(Some(*hwnd)).as_bool() };
        match self {
            Self::Wgc(capture) => capture.closed(),
            Self::Dxgi(_) => false,
            Self::Gdi { window } => window.as_ref().is_some_and(gone),
        }
    }
}

/// WGC si se puede; si no, DXGI para pantallas (salvo que se pida cursor);
/// GDI como última reserva.
fn select_backend(shared: &Shared) -> Backend {
    if !matches!(&shared.source, Source::AudioOnly) {
        match WgcCapture::new(&shared.source, shared.cursor, shared.canvas, shared.exclude_hwnd) {
            Ok(capture) => {
                capture.apply_exclude_hwnd();
                log::info!("Captura con Windows.Graphics.Capture");
                return Backend::Wgc(capture);
            }
            Err(error) => log::info!("WGC no disponible: {error}"),
        }
        // DXGI compone el cursor del sistema si se pidió; cuando no se pide,
        // GDI lo dibuja.
        if matches!(&shared.source, Source::Display { .. }) {
            match DxgiCapture::new(&shared.source, shared.cursor) {
                Ok(capture) => {
                    log::info!("Captura con DXGI Desktop Duplication");
                    return Backend::Dxgi(capture);
                }
                Err(error) => log::info!("DXGI no disponible: {error}"),
            }
        }
    }
    let window = match &shared.source {
        Source::Window { hwnd } => Some(HWND(*hwnd as *mut _)),
        _ => None,
    };
    log::info!("Captura con GDI");
    Backend::Gdi { window }
}

fn spawn_capture(
    shared: Arc<Shared>,
    reason: Arc<Mutex<Option<StopReason>>>,
    handler: Arc<dyn SampleHandler>,
) -> JoinHandle<()> {
    let spawned = std::thread::Builder::new().name("midulive-capture".into()).spawn(move || {
        // COM en este hilo: lo necesita el pool libre de hilos de WGC y la
        // fábrica de interop.
        let _com = super::com::com_init();
        let mut backend = select_backend(&shared);
        let mut failures = 0u32;
        let mut next = Instant::now();
        let mut scratch = Vec::new();
        let mut captured: Option<(u32, u32)> = None;
        while !shared.stopped.load(Ordering::Relaxed) {
            // El cierre de una ventana WGC se detecta por evento: se para sin
            // esperar al límite de fallos.
            if backend.closed() {
                *reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(StopReason::System(i64::from(WGC_CLOSED)));
                break;
            }
            let started = Instant::now();
            let result = backend.capture(&shared, &mut scratch);
            let (publish_now, cpu_data) = match result {
                Ok(Some(CapturedFrame::Cpu(data, w, h))) => {
                    failures = 0;
                    captured = Some((w, h));
                    (true, Some(data))
                }
                Ok(Some(CapturedFrame::Gpu(texture, w, h))) => {
                    // Textura GPU compartida (WGC): no hay readback a CPU ni
                    // subida por frame. Se crea un PixelBuffer del pool con la
                    // textura ya en la GPU; la composición la usa directamente.
                    failures = 0;
                    captured = Some((w, h));
                    if let Some(buffer) = shared.pool.next_mut() {
                        let mut frame = buffer.into_shared();
                        frame.set_gpu_texture(texture);
                        handler.video(frame, Instant::now());
                    }
                    (true, None)
                }
                // Sin frame nuevo: se republica el último; si aún no hay
                // ninguno, se espera al siguiente intervalo.
                Ok(None) => (false, None),
                Err(code) => {
                    failures += 1;
                    log::warn!("Captura fallida ({code}), intento {failures}");
                    if failures >= 60 {
                        *reason.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(StopReason::System(i64::from(code)));
                        break;
                    }
                    (false, None)
                }
            };
            if publish_now
                && let Some((src_w, src_h)) = captured
                && let Some(buffer) = shared.pool.next_mut()
            {
                let source = cpu_data.as_deref().unwrap_or(&scratch);
                let frame = publish(&shared, source, (src_w, src_h), buffer);
                handler.video(frame, Instant::now());
            }
            let interval = Duration::from_micros(shared.interval_us.load(Ordering::Relaxed));
            next = next.max(started) + interval;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now;
            }
        }
    });
    match spawned {
        Ok(handle) => handle,
        Err(e) => {
            log::error!("No se pudo crear el hilo de captura: {e}");
            std::thread::spawn(|| {})
        }
    }
}

/// Captura el origen en BGRA de arriba abajo dentro de `out` y devuelve su
/// tamaño.
fn capture_frame(shared: &Shared, out: &mut Vec<u8>) -> Result<(u32, u32), u32> {
    let (width, height, origin, window) = match &shared.source {
        Source::Display { x, y, width, height, .. } => (*width as i32, *height as i32, (*x, *y), None),
        Source::Window { hwnd } => {
            let (width, height) = window_size(*hwnd).ok_or(5u32)?;
            (width as i32, height as i32, (0, 0), Some(*hwnd))
        }
        Source::AudioOnly => return Ok((2, 2)),
    };
    let width = width.max(2);
    let height = height.max(2);
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negativo: filas de arriba abajo, el orden de los frames.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    out.resize(width as usize * height as usize * 4, 0);
    // SAFETY: todo el ciclo vive dentro de esta función: los DC y el mapa de
    // bits se liberan en el mismo ámbito. El destino de `GetDIBits` (`out`)
    // tiene `width * height * 4` bytes.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(1);
        }
        let memory = CreateCompatibleDC(Some(screen));
        if memory.is_invalid() {
            ReleaseDC(None, screen);
            return Err(2);
        }
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        if bitmap.is_invalid() {
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            return Err(3);
        }
        let old = SelectObject(memory, HGDIOBJ(bitmap.0));
        let drawn = match window {
            Some(hwnd) => PrintWindow(HWND(hwnd as *mut _), memory, RENDER_FULL_CONTENT).as_bool(),
            None => BitBlt(memory, 0, 0, width, height, Some(screen), origin.0, origin.1, ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0))
                .is_ok(),
        };
        if drawn && shared.cursor && window.is_none() {
            draw_cursor(memory, origin);
        }
        // El mapa de bits no puede estar seleccionado en el DC al leerlo.
        SelectObject(memory, old);
        let lines = if drawn {
            GetDIBits(memory, bitmap, 0, height as u32, Some(out.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS)
        } else {
            0
        };
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        if lines != height {
            return Err(4);
        }
    }
    Ok((width as u32, height as u32))
}

/// Dibuja el cursor del sistema encima de la captura, en coordenadas locales.
unsafe fn draw_cursor(dc: HDC, origin: (i32, i32)) {
    let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    // SAFETY: estructura local con `cbSize` relleno.
    if unsafe { GetCursorInfo(&mut info) }.is_err() || info.flags.0 & CURSOR_SHOWING.0 == 0 {
        return;
    }
    let mut icon = ICONINFO::default();
    let (mut dx, mut dy) = (0, 0);
    // SAFETY: cursor del sistema; `icon` es local y sus mapas de bits se
    // liberan aquí mismo.
    unsafe {
        if GetIconInfo(HICON(info.hCursor.0), &mut icon).is_ok() {
            dx = icon.xHotspot as i32;
            dy = icon.yHotspot as i32;
            if !icon.hbmMask.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(icon.hbmMask.0));
            }
            if !icon.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(icon.hbmColor.0));
            }
        }
    }
    let x = info.ptScreenPos.x - origin.0 - dx;
    let y = info.ptScreenPos.y - origin.1 - dy;
    // SAFETY: cursor válido del sistema y DC de la captura.
    let _ = unsafe { DrawIconEx(dc, x, y, HICON(info.hCursor.0), 0, 0, 0, None, DI_NORMAL) };
}

/// Copia (o reduce) la captura al frame del pool y lo publica.
fn publish(shared: &Shared, source: &[u8], (src_w, src_h): (u32, u32), mut buffer: frame::PixelBufferMut) -> PixelBuffer {
    let (dst_w, dst_h) = shared.canvas;
    {
        if let Some(mut lock) = buffer.lock()
            && let Some(plane) = lock.plane_mut(0)
        {
            if source.is_empty() {
                // Sólo audio: frame negro del tamaño del lienzo.
                plane.data.fill(0);
            } else {
                let src_stride = src_w as usize * 4;
                if plane.width as u32 == src_w && plane.height as u32 == src_h {
                    for y in 0..plane.height {
                        let row = &source[y * src_stride..(y + 1) * src_stride];
                        plane.data[y * plane.stride..y * plane.stride + src_stride].copy_from_slice(row);
                    }
                } else {
                    frame::scale_bgra(
                        source,
                        src_stride,
                        src_w as usize,
                        src_h as usize,
                        plane.data,
                        dst_w as usize,
                        dst_h as usize,
                        plane.stride,
                    );
                }
            }
        }
    }
    buffer.into_shared()
}

// ---------- Permisos y dispositivos ----------

/// Windows no pide permiso para capturar el escritorio a las apps de escritorio.
pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

/// El sistema concede cámara y micrófono a las apps de escritorio (Ajustes
/// puede bloquearlas para todas las apps, pero no hay una consulta por app).
pub fn permission(_video: bool) -> Permission {
    Permission::Authorized
}

pub fn request_permission(_video: bool, then: impl Fn(bool) + Send + 'static) {
    then(true);
}

/// Cámaras y micrófonos. La cámara usa Media Foundation y el micrófono WASAPI.
pub fn list_devices(video: bool) -> Vec<DeviceInfo> {
    if video { camera::list() } else { audio::list_devices(false) }
}

pub fn default_device(video: bool) -> Option<DeviceInfo> {
    if video { camera::default() } else { audio::default_device(false) }
}

pub fn connected_device_id(video: bool, id: Option<&str>) -> Option<String> {
    if video { camera::connected_device_id(id) } else { audio::connected_device_id(false, id) }
}

/// Sesión de cámara (Media Foundation) o de micrófono (WASAPI).
pub struct CaptureSession {
    source: CaptureSource,
}

enum CaptureSource {
    Camera(camera::Camera),
    Microphone(audio::AudioSource),
}

impl CaptureSession {
    pub fn build(
        video: bool,
        canvas: Option<(u32, u32)>,
        device_id: Option<&str>,
        pixel_format: PixelFormat,
        _audio_rate: u32,
        handler: Arc<dyn SampleHandler>,
        debug: bool,
    ) -> Option<Self> {
        if video {
            let camera = camera::Camera::build(device_id, canvas, pixel_format, handler, debug)?;
            if debug {
                log::info!("Cámara Media Foundation abierta ({})", camera.device_id());
            }
            return Some(Self { source: CaptureSource::Camera(camera) });
        }
        let source = audio::AudioSource::microphone(device_id, false, handler)?;
        if debug {
            log::info!("Micrófono WASAPI abierto ({})", source.device_id());
        }
        Some(Self { source: CaptureSource::Microphone(source) })
    }

    pub fn start(&self) {
        match &self.source {
            CaptureSource::Camera(camera) => camera.start(),
            CaptureSource::Microphone(source) => source.start(),
        }
    }

    pub fn stop(&self) {
        match &self.source {
            CaptureSource::Camera(camera) => camera.stop(),
            CaptureSource::Microphone(source) => source.pause(),
        }
    }

    pub fn is_running(&self) -> bool {
        match &self.source {
            CaptureSource::Camera(camera) => camera.is_running(),
            CaptureSource::Microphone(source) => source.is_running(),
        }
    }

    pub fn device_connected(&self) -> bool {
        match &self.source {
            CaptureSource::Camera(camera) => camera.device_connected(),
            CaptureSource::Microphone(source) => source.device_connected(),
        }
    }

    pub fn device_id(&self) -> String {
        match &self.source {
            CaptureSource::Camera(camera) => camera.device_id(),
            CaptureSource::Microphone(source) => source.device_id(),
        }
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

        fn audio(&self, _block: AudioBlock<'_>) {}
    }

    fn options(format: PixelFormat) -> StreamOptions {
        StreamOptions {
            canvas: (640.0, 360.0),
            interval: FrameInterval { value: 1, timescale: 2 },
            max_fps: 2,
            pixel_format: format,
            audio_rate: None,
            exact_display: true,
            hide_notifications: false,
        }
    }

    #[test]
    fn displays_are_enumerable_and_stable() {
        let first = monitors();
        assert!(!first.is_empty(), "un escritorio Windows siempre tiene una pantalla");
        for monitor in &first {
            assert!(monitor.width >= 320 && monitor.height >= 200);
            assert_eq!(display_id(&monitor.name), monitor.id);
            assert_eq!(display_uuid(monitor.id), monitor.name);
        }
        assert_eq!(monitors().len(), first.len());
        assert!(first.iter().any(|m| m.id == main_display_id()));
        assert_eq!(display_names().len(), first.len());
    }

    #[test]
    fn shareable_lists_the_same_displays() {
        let (tx, rx) = std::sync::mpsc::channel();
        fetch_shareable(true, move |content| tx.send(content.map(|c| c.displays().len())).unwrap());
        assert_eq!(rx.recv().unwrap(), Some(monitors().len()));
    }

    #[test]
    fn captures_the_main_display_as_shared_bgra() {
        let id = main_display_id();
        let (tx, rx) = std::sync::mpsc::channel();
        let handler = Arc::new(Collect(Mutex::new(Some(tx))));
        let content = Shareable { displays: Vec::new(), windows: Vec::new() };
        let stream = ScreenStream::build(
            &content,
            &StreamTarget::Display { id, cursor: false },
            options(PixelFormat::Bgra8),
            handler,
        )
        .expect("captura de la pantalla principal");
        assert_eq!(stream.display_id(), Some(id));
        let frame = rx.recv_timeout(Duration::from_secs(5)).expect("un frame");
        assert_eq!(frame.pixel_format(), Some(PixelFormat::Bgra8));
        let (width, height) = (frame.width() as u32, frame.height() as u32);
        assert!(width > 1 && height > 1);
        let main = monitors().into_iter().find(|m| m.id == id).unwrap();
        assert_eq!(width, main.width.min(640));
        assert_eq!(height, main.height.min(360));
        let lock = frame.lock_read().unwrap();
        assert_eq!(lock.plane(0).unwrap().stride, width as usize * 4);
        stream.stop();
        assert!(stream.stopped_by_system().is_none());
    }

    #[test]
    fn creates_nv12_frames_when_asked() {
        let id = main_display_id();
        let content = Shareable { displays: Vec::new(), windows: Vec::new() };
        let handler = Arc::new(Collect(Mutex::new(None)));
        let stream = ScreenStream::build(
            &content,
            &StreamTarget::Display { id, cursor: false },
            options(PixelFormat::Nv12Video),
            handler,
        )
        .expect("captura en NV12");
        stream.stop();
    }

    #[test]
    fn scaling_keeps_the_size() {
        let source = vec![7u8; 4 * 4 * 4];
        let mut out = vec![0u8; 2 * 2 * 4];
        frame::scale_bgra(&source, 16, 4, 4, &mut out, 2, 2, 8);
        assert!(out.iter().all(|&b| b == 7));
    }

    /// Captura real con WGC, a mano:
    /// `cargo test -p midulive-platform captures_one_frame_with_wgc -- --ignored`.
    /// No entra en CI: un agente sin escritorio interactivo no entrega frames
    /// aunque Windows.Graphics.Capture esté instalado.
    #[test]
    #[ignore = "WGC necesita un escritorio interactivo"]
    fn captures_one_frame_with_wgc() {
        let _com = super::super::com::com_init();
        assert!(
            matches!(GraphicsCaptureSession::IsSupported(), Ok(true)),
            "Windows.Graphics.Capture disponible"
        );
        let monitor =
            monitors().into_iter().find(|m| m.id == main_display_id()).expect("una pantalla principal");
        let source = Source::Display {
            handle: monitor.handle,
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
        };
        let mut capture = WgcCapture::new(&source, false, (monitor.width, monitor.height), None)
            .expect("sesión WGC");
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(captured)) = capture.capture(&mut out) {
                match captured {
                    CapturedFrame::Gpu(_, width, height) => {
                        assert!(width >= 2 && height >= 2);
                        return;
                    }
                    CapturedFrame::Cpu(data, width, height) => {
                        assert!(width >= 2 && height >= 2);
                        assert_eq!(data.len(), width as usize * height as usize * 4);
                        assert!(data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
                        return;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("WGC no entregó ningún frame en 5 s");
    }

    /// Captura real con DXGI, a mano:
    /// `cargo test -p midulive-platform captures_one_frame_with_dxgi -- --ignored`.
    /// Igual que WGC, necesita un escritorio interactivo.
    #[test]
    #[ignore = "DXGI necesita un escritorio interactivo"]
    fn captures_one_frame_with_dxgi() {
        let _com = super::super::com::com_init();
        let monitor =
            monitors().into_iter().find(|m| m.id == main_display_id()).expect("una pantalla principal");
        let source = Source::Display {
            handle: monitor.handle,
            x: monitor.x,
            y: monitor.y,
            width: monitor.width,
            height: monitor.height,
        };
        let mut capture = DxgiCapture::new(&source, false).expect("duplicación DXGI");
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some((width, height))) = capture.capture(&mut out) {
                assert!(width >= 2 && height >= 2);
                assert_eq!(out.len(), width as usize * height as usize * 4);
                assert!(out.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("DXGI no entregó ningún frame en 5 s");
    }

    /// El evento `Closed` de WGC tiene que avisar al destruir la ventana.
    /// `cargo test -p midulive-platform wgc_reports_a_closed_window -- --ignored`
    #[test]
    #[ignore = "WGC necesita un escritorio interactivo"]
    fn wgc_reports_a_closed_window() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_SHOW,
            ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };

        let _com = super::super::com::com_init();
        assert!(matches!(GraphicsCaptureSession::IsSupported(), Ok(true)));
        // La ventana vive en su propio hilo con bucle de mensajes, como una
        // ventana real: sólo así DWM la compone y WGC avisa de su cierre.
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let window_thread = std::thread::spawn(move || {
            // SAFETY: ventana del sistema (`STATIC`) con handles nulos.
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    windows::core::w!("STATIC"),
                    windows::core::w!("Midulive WGC test"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    320,
                    240,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("ventana de prueba");
            // SAFETY: la ventana la creó este hilo.
            let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
            let _ = tx.send(hwnd.0 as isize);
            let mut message = MSG::default();
            loop {
                // SAFETY: el bucle consume sólo mensajes de este hilo.
                while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    let _ = unsafe { TranslateMessage(&message) };
                    let _ = unsafe { DispatchMessageW(&message) };
                }
                if stop_thread.load(Ordering::Relaxed) {
                    // SAFETY: la ventana la creó este hilo.
                    let _ = unsafe { DestroyWindow(hwnd) };
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let hwnd = rx.recv().expect("HWND de la ventana");
        let source = Source::Window { hwnd };
        let mut capture =
            WgcCapture::new(&source, false, (320, 240), None).expect("sesión WGC de la ventana");
        let mut out = Vec::new();
        // Primero un frame real: si la sesión nunca llega a capturar, el
        // evento de cierre no dice nada de nuestro código.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_frame = false;
        while Instant::now() < deadline && !got_frame {
            got_frame = matches!(
                capture.capture(&mut out),
                Ok(Some(CapturedFrame::Gpu(..))) | Ok(Some(CapturedFrame::Cpu(..)))
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(got_frame, "WGC no capturó la ventana de prueba");
        stop.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if capture.closed() {
                window_thread.join().ok();
                return;
            }
            let _ = capture.capture(&mut out);
            std::thread::sleep(Duration::from_millis(20));
        }
        window_thread.join().ok();
        panic!("WGC no avisó del cierre de la ventana");
    }
}
