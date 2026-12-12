// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Captura de pantalla y de ventanas en Windows.
//!
//! Enumeración real de pantallas y ventanas con Win32 y dos backends de
//! captura a frames BGRA en memoria: Windows.Graphics.Capture (WGC) sobre
//! Direct3D 11 cuando el sistema lo soporta, y GDI (`BitBlt` para pantallas,
//! `PrintWindow` para ventanas) como reserva. La API neutral no cambia.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::core::{BOOL, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EnumDisplayDevicesW,
    EnumDisplayMonitors, EnumDisplaySettingsW, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DEVMODEW, DIB_RGB_COLORS, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, HDC,
    HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW, ROP_CODE, SRCCOPY,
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
    DrawIconEx, EnumWindows, GetCursorInfo, GetIconInfo, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON, ICONINFO,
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

/// Códigos propios de WGC: se registran como `StopReason::System`.
const WGC_FRAME: u32 = 20;
const WGC_SURFACE: u32 = 21;
const WGC_READ: u32 = 22;
const WGC_MAP: u32 = 23;

/// Una captura WGC en marcha, siempre en el hilo que la creó: las interfaces
/// COM y el pool libre de hilos no cruzan de hilo.
struct WgcCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    /// Mantiene viva la sesión: al soltarse se detiene la captura.
    _session: GraphicsCaptureSession,
    size: SizeInt32,
    /// Textura de lectura reutilizada mientras el tamaño no cambie.
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl WgcCapture {
    fn new(source: &Source, cursor: bool) -> Result<Self, String> {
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
        session.StartCapture().map_err(|error| error.to_string())?;
        Ok(Self { device, context, winrt_device, pool, _session: session, size, staging: None })
    }

    /// Un frame nuevo en `out`, o `None` si aún no hay novedades (quien llama
    /// republica el último para no romper el ritmo). El frame se cierra
    /// siempre: el pool sólo tiene dos y no entregaría más si se quedaran
    /// retenidos.
    fn capture(&mut self, out: &mut Vec<u8>) -> Result<Option<(u32, u32)>, u32> {
        let frame = match self.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            Err(_) => return Ok(None),
        };
        let result = (|| {
            let size = frame.ContentSize().map_err(|_| WGC_FRAME)?;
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
            let texture = frame
                .Surface()
                .and_then(|surface| surface.cast::<IDirect3DDxgiInterfaceAccess>())
                .and_then(|access| {
                    // SAFETY: la superficie envuelve una textura de nuestro
                    // dispositivo; la interfaz pedida es `ID3D11Texture2D`.
                    unsafe { access.GetInterface::<ID3D11Texture2D>() }
                })
                .map_err(|_| WGC_SURFACE)?;
            self.read_texture(&texture, out)?;
            Ok(Some((size.Width as u32, size.Height as u32)))
        })();
        let _ = frame.Close();
        result
    }

    /// Copia la textura de la GPU a `out` como BGRA opaco de arriba abajo.
    fn read_texture(&mut self, texture: &ID3D11Texture2D, out: &mut Vec<u8>) -> Result<(), u32> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `texture` es válida y `desc` es un local del tamaño que
        // espera la API.
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width < 2 || desc.Height < 2 {
            return Err(WGC_READ);
        }
        let (width, height) = (desc.Width, desc.Height);
        let reusable = matches!(
            &self.staging,
            Some((_, w, h)) if *w == width && *h == height
        );
        if !reusable {
            let created = super::render::create_staging_texture(
                &self.device,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
            )
            .ok_or(WGC_READ)?;
            self.staging = Some((created, width, height));
        }
        let staging = self.staging.as_ref().map(|(texture, _, _)| texture.clone()).ok_or(WGC_READ)?;
        let row = width as usize * 4;
        out.resize(row * height as usize, 0);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: la textura STAGING tiene el mismo tamaño y formato que la de
        // origen; `Map` la expone para lectura hasta `Unmap`, y `out` tiene
        // exactamente `row * height` bytes.
        unsafe {
            self.context.CopyResource(&staging, texture);
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|_| WGC_MAP)?;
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
            self.context.Unmap(&staging, 0);
        }
        Ok(())
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self._session.Close();
        let _ = self.pool.Close();
    }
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

fn spawn_capture(
    shared: Arc<Shared>,
    reason: Arc<Mutex<Option<StopReason>>>,
    handler: Arc<dyn SampleHandler>,
) -> JoinHandle<()> {
    let spawned = std::thread::Builder::new().name("midulive-capture".into()).spawn(move || {
        // COM en este hilo: lo necesita el pool libre de hilos de WGC y la
        // fábrica de interop.
        let _com = super::com::com_init();
        let mut wgc = if matches!(&shared.source, Source::AudioOnly) {
            None
        } else {
            match WgcCapture::new(&shared.source, shared.cursor) {
                Ok(capture) => {
                    log::info!("Captura con Windows.Graphics.Capture");
                    Some(capture)
                }
                Err(error) => {
                    log::info!("Captura con GDI: {error}");
                    None
                }
            }
        };
        let mut failures = 0u32;
        let mut next = Instant::now();
        let mut scratch = Vec::new();
        let mut captured: Option<(u32, u32)> = None;
        while !shared.stopped.load(Ordering::Relaxed) {
            let started = Instant::now();
            let result = match &mut wgc {
                Some(capture) => capture.capture(&mut scratch),
                None => capture_frame(&shared, &mut scratch).map(Some),
            };
            let publish_now = match result {
                Ok(Some(size)) => {
                    failures = 0;
                    captured = Some(size);
                    true
                }
                // Sin frame nuevo: se republica el último; si aún no hay
                // ninguno, se espera al siguiente intervalo.
                Ok(None) => captured.is_some(),
                Err(code) => {
                    failures += 1;
                    log::warn!("Captura fallida ({code}), intento {failures}");
                    if failures >= 60 {
                        *reason.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(StopReason::System(i64::from(code)));
                        break;
                    }
                    false
                }
            };
            if publish_now
                && let Some((src_w, src_h)) = captured
                && let Some(buffer) = shared.pool.next_mut()
            {
                let frame = publish(&shared, &scratch, (src_w, src_h), buffer);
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
        let mut capture = WgcCapture::new(&source, false).expect("sesión WGC");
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
        panic!("WGC no entregó ningún frame en 5 s");
    }
}
