// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Fuente de navegador con WebView2 (Microsoft Edge / Chromium) para Windows.
//!
//! WebView2 necesita el runtime de Edge (Evergreen) instalado en el sistema.
//! Toda la interacción con WebView2 ocurre en un hilo dedicado con su propio
//! bucle de mensajes, porque crear el entorno/controlador y capturar previews
//! son operaciones asíncronas que entregan resultados vía mensajes de Windows.
//!
//! Esta implementación compila con MinGW pero no se ha podido ejecutar en esta
//! máquina (no hay runtime de WebView2 ni entorno gráfico interactivo).
//! Requiere `WebView2Loader.dll` junto al ejecutable (toolchain gnu).

use super::com::com_init;
use super::frame::{BufferPool, PixelBuffer};
use super::imaging::{self, Decoded};
use crate::types::Unsupported;
use std::cell::Cell;
use std::fmt;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, atomic::Ordering};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use webview2::{
    CapturePreviewImageFormat, Controller, Environment, Stream, WebView,
};
use webview2_sys::IStreamVTable;
use windows::Win32::Foundation::{HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG, MsgWaitForMultipleObjects,
    PeekMessageW, PM_REMOVE, PostQuitMessage, QS_ALLINPUT, RegisterClassW, TranslateMessage,
    WNDCLASSW, WM_DESTROY, WM_QUIT, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, ShowWindow, SW_HIDE, SW_SHOW};

/// Instantánea de la página: píxeles BGRA decodificados del PNG de WebView2.
pub struct Snapshot(Decoded);

impl Snapshot {
    /// Vuelca la instantánea en un buffer BGRA del pool.
    pub fn render_into(&self, pool: &BufferPool) -> Option<PixelBuffer> {
        let mut buffer = pool.next_mut()?;
        let lock = buffer.lock()?;
        let mut lock = lock;
        let plane = lock.plane_mut(0)?;
        let (w, h) = (self.0.width, self.0.height);
        let row = w * 4;
        if plane.stride < row || plane.data.len() < h * row {
            return None;
        }
        for y in 0..h {
            plane.data[y * plane.stride..y * plane.stride + row]
                .copy_from_slice(&self.0.pixels[y * row..(y + 1) * row]);
        }
        Some(buffer.into_shared())
    }
}

/// Comando enviado al hilo dedicado de WebView2.
enum WebViewCommand {
    Navigate {
        url: String,
        tx: Sender<Result<(), WebViewError>>,
    },
    Snapshot {
        tx: Sender<Result<(), WebViewError>>,
    },
    SetAwake { awake: bool },
    Close,
}

/// Error de WebView2.
#[derive(Debug, Clone)]
enum WebViewError {
    Creation(String),
    Navigation(String),
    Snapshot(String),
    NotReady,
}

impl fmt::Display for WebViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WebViewError::Creation(s) => write!(f, "creation: {s}"),
            WebViewError::Navigation(s) => write!(f, "navigation: {s}"),
            WebViewError::Snapshot(s) => write!(f, "snapshot: {s}"),
            WebViewError::NotReady => write!(f, "not ready"),
        }
    }
}

/// Página cargada en una ventana Win32 oculta con WebView2.
pub struct WebPage {
    /// Hilo dedicado que aloja el control WebView2.
    _thread: Option<std::thread::JoinHandle<()>>,
    /// Canal para enviar comandos al hilo dedicado.
    cmd_tx: Option<Sender<WebViewCommand>>,
    /// Bandera activada cuando el proceso de render de WebView2 termina.
    terminated: Arc<AtomicBool>,
    /// `true` si el WebView2 está listo para aceptar comandos.
    ready: Arc<AtomicBool>,
    _mt: std::marker::PhantomData<*const ()>,
}

impl WebPage {
    /// Crea la página (sin cargar nada) de `size` puntos. `user_script` se
    /// inyecta al final de cada documento.
    pub fn open(
        _main: super::exec::MainThread,
        (w, h): (f64, f64),
        user_script: Option<&str>,
        on_snapshot: impl Fn(Option<Snapshot>) + Send + 'static,
    ) -> Result<Self, Unsupported> {
        let _guard = com_init().map_err(|_| Unsupported)?;
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (_ready_tx, ready_rx) = mpsc::channel();
        let terminated = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let terminated_t = terminated.clone();
        let script = user_script.map(|s| s.to_string());
        let on_snapshot_cell =
            Cell::new(Some(Box::new(on_snapshot) as Box<dyn Fn(Option<Snapshot>) + Send>));

        let thread = std::thread::Builder::new()
            .name("midulive-webview2".into())
            .spawn(move || {
                let _com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let _ = webview_thread(
                    w, h, script, cmd_rx, _ready_tx, terminated_t, on_snapshot_cell,
                );
                unsafe { CoUninitialize() };
            });

        let thread = match thread {
            Ok(t) => t,
            Err(_) => return Err(Unsupported),
        };

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {
                ready.store(true, Ordering::Release);
                Ok(Self {
                    _thread: Some(thread),
                    cmd_tx: Some(cmd_tx),
                    terminated,
                    ready,
                    _mt: std::marker::PhantomData,
                })
            }
            Ok(Err(e)) => {
                log::warn!("WebView2 no se pudo crear: {e}");
                let _ = thread.join();
                Err(Unsupported)
            }
            Err(_) => {
                log::warn!("WebView2 tardó demasiado en crearse");
                let _ = thread.join();
                Err(Unsupported)
            }
        }
    }

    /// Bandera activada cuando el proceso de render de WebView2 termina inesperadamente.
    pub fn terminated_flag(&self) -> Arc<AtomicBool> {
        self.terminated.clone()
    }

    /// Carga `url`. `false` si la sesión no está lista.
    pub fn load(&self, url: &str) -> bool {
        if !self.ready.load(Ordering::Acquire) {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        let cmd = WebViewCommand::Navigate {
            url: url.to_string(),
            tx,
        };
        if self.cmd_tx.as_ref().is_some_and(|tx| tx.send(cmd).is_ok()) {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(())) => true,
                Ok(Err(e)) => {
                    log::warn!("WebView2 navigate falló: {e}");
                    false
                }
                Err(_) => false,
            }
        } else {
            false
        }
    }

    /// Despierta o duerme la página.
    pub fn set_awake(&self, awake: bool) {
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        let _ = self.cmd_tx.as_ref().unwrap().send(WebViewCommand::SetAwake { awake });
    }

    /// Pide una instantánea; llega al callback `on_snapshot` de `open`.
    pub fn snapshot(&self) {
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let _ = self
            .cmd_tx
            .as_ref()
            .unwrap()
            .send(WebViewCommand::Snapshot { tx });
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }

    /// Detiene la carga y cierra la ventana del control.
    pub fn close(mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WebViewCommand::Close);
        }
        if let Some(thread) = self._thread.take() {
            let _ = thread.join();
        }
    }
}

/// Hilo dedicado de WebView2.
#[allow(clippy::type_complexity)]
fn webview_thread(
    w: f64,
    h: f64,
    script: Option<String>,
    cmd_rx: Receiver<WebViewCommand>,
    ready_tx: Sender<Result<(), WebViewError>>,
    _terminated: Arc<AtomicBool>,
    on_snapshot: Cell<Option<Box<dyn Fn(Option<Snapshot>) + Send>>>,
) -> Result<(), WebViewError> {
    unsafe {
        let hinstance = HINSTANCE::default();
        let class_name = windows::core::PCWSTR::from_raw(
            windows::core::w!("MiduliveWebView2").as_ptr(),
        );
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        if RegisterClassW(&wnd_class) == 0 {
            return Err(WebViewError::Creation("RegisterClassW falló".into()));
        }

        let _hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            windows::core::PCWSTR::from_raw(ptr::null()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            -100,
            -100,
            w as i32,
            h as i32,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| WebViewError::Creation(format!("CreateWindowExW: {e}")))?;

        // Crear el entorno WebView2 (asíncrono, entrega por mensaje).
        let env = create_environment_sync(_hwnd, &ready_tx)?;
        // Crear el controlador (asíncrono, entrega por mensaje).
        let controller = create_controller_sync(&env, _hwnd)?;
        let webview = controller.get_webview().map_err(|e| {
            WebViewError::Creation(format!("get_webview: {e}"))
        })?;

        if let Some(script) = &script {
            let _ = webview.add_script_to_execute_on_document_created(script, |_id| Ok(()));
        }

        ready_tx.send(Ok(())).map_err(|_| WebViewError::NotReady)?;

        let mut message = MSG::default();
        'running: loop {
            let _ = MsgWaitForMultipleObjects(None, false, INFINITE, QS_ALLINPUT);
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                // PM_REMOVE = 1
                if message.message == WM_QUIT {
                    break 'running;
                }
                let _ = TranslateMessage(&message);
                let _ = DispatchMessageW(&message);
            }
            match cmd_rx.try_recv() {
                Ok(WebViewCommand::Navigate { url, tx }) => {
                    let result = webview.navigate(&url).map_err(|e| {
                        WebViewError::Navigation(format!("{e}"))
                    });
                    let _ = tx.send(result);
                }
                Ok(WebViewCommand::Snapshot { tx }) => {
                    match do_snapshot(&webview) {
                        Ok(snap) => {
                            let _ = tx.send(Ok(()));
                            let cb = on_snapshot.take();
                            if let Some(cb) = cb {
                                cb(snap);
                                on_snapshot.set(Some(cb));
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            let cb = on_snapshot.take();
                            if let Some(cb) = cb {
                                cb(None);
                                on_snapshot.set(Some(cb));
                            }
                        }
                    }
                }
                Ok(WebViewCommand::SetAwake { awake }) => {
                    if awake {
                        let _ = ShowWindow(_hwnd, SW_SHOW);
                    } else {
                        let _ = ShowWindow(_hwnd, SW_HIDE);
                    }
                }
                Ok(WebViewCommand::Close) => break 'running,
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => break 'running,
            }
        }

        let _ = controller.close();
        let _ = DestroyWindow(_hwnd);
        Ok(())
    }
}

/// Espera sincrónicamente a que se cree el entorno WebView2.
fn create_environment_sync(
    _hwnd: HWND,
    _ready_tx: &Sender<Result<(), WebViewError>>,
) -> Result<Environment, WebViewError> {
    let (env_tx, env_rx) = mpsc::channel();
    let cb = Cell::new(Some(move |result: Result<Environment, WebViewError>| -> Result<(), webview2::Error> {
        let _ = env_tx.send(result);
        Ok(())
    }));
    let callback = cb.take().unwrap();

    let builder = Environment::builder();
    let build_result = builder.build(move |result: Result<Environment, webview2::Error>| {
        let r = result.map_err(|e| WebViewError::Creation(format!("{e}")));
        let _ = callback(r);
        Ok::<(), webview2::Error>(())
    });
    if let Err(e) = build_result {
        return Err(WebViewError::Creation(format!("build: {e}")));
    }

    let mut message = MSG::default();
    loop {
        if let Ok(result) = env_rx.try_recv() {
            return result;
        }
        if unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() } {
            if message.message == WM_QUIT {
                return Err(WebViewError::Creation("WM_QUIT durante la creación del entorno".into()));
            }
            let _ = unsafe { TranslateMessage(&message) };
            let _ = unsafe { DispatchMessageW(&message) };
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Espera sincrónicamente a que se cree el controlador WebView2.
fn create_controller_sync(
    env: &Environment,
    _hwnd: HWND,
) -> Result<Controller, WebViewError> {
    let (ctrl_tx, ctrl_rx) = mpsc::channel();
    let cb = Cell::new(Some(move |result: Result<Controller, WebViewError>| -> Result<(), webview2::Error> {
        let _ = ctrl_tx.send(result);
        Ok(())
    }));
    let callback = cb.take().unwrap();

    let ctrl_result = env.create_controller(_hwnd.0 as *mut _, move |result: Result<Controller, webview2::Error>| {
        let r = result.map_err(|e| WebViewError::Creation(format!("{e}")));
        let _ = callback(r);
        Ok::<(), webview2::Error>(())
    });
    if let Err(e) = ctrl_result {
        return Err(WebViewError::Creation(format!("create_controller: {e}")));
    }

    let mut message = MSG::default();
    loop {
        if let Ok(result) = ctrl_rx.try_recv() {
            return result;
        }
        if unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() } {
            if message.message == WM_QUIT {
                return Err(WebViewError::Creation("WM_QUIT durante la creación del controlador".into()));
            }
            let _ = unsafe { TranslateMessage(&message) };
            let _ = unsafe { DispatchMessageW(&message) };
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Pide una captura PNG y espera a que llegue el resultado.
fn do_snapshot(webview: &WebView) -> Result<Option<Snapshot>, WebViewError> {
    // Crear un stream de memoria para que WebView2 escriba el PNG.
    let stream_com: windows::Win32::System::Com::IStream = unsafe {
        CreateStreamOnHGlobal(HGLOBAL(ptr::null_mut() as *mut _), true)
    }
    .map_err(|e| WebViewError::Snapshot(format!("CreateStreamOnHGlobal: {e}")))?;

    // Clone (AddRef) para que el IStream sobreviva después de que Stream se drop
    let stream_com_clone = stream_com.clone();

    let stream_raw = std::ptr::from_ref(&stream_com) as *mut *mut IStreamVTable;
    std::mem::forget(stream_com);
    let stream = unsafe { Stream::from_raw(stream_raw) };

    let (snap_tx, snap_rx) = mpsc::channel();

    webview.capture_preview(
        CapturePreviewImageFormat::PNG,
        stream,
        move |result| {
            let _ = snap_tx.send(result.is_ok());
            Ok(())
        },
    ).map_err(|e| WebViewError::Snapshot(format!("capture_preview call: {e}")))?;

    let mut message = MSG::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() > deadline {
            return Err(WebViewError::Snapshot("timeout esperando el PNG".into()));
        }
        if let Ok(ok) = snap_rx.try_recv() {
            if ok {
                // Leer del IStream clonado (AddRef nos garantiza que sigue vivo)
                let stream_reader = stream_com_clone;

                // Colocar el cursor al principio del stream
                unsafe {
                    let _ = stream_reader.Seek(
                        0,
                        windows::Win32::System::Com::STREAM_SEEK_SET,
                        None,
                    );
                }

                let mut bytes = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let mut read = 0u32;
                    let hr = unsafe {
                        stream_reader.Read(
                            buf.as_mut_ptr() as *mut _,
                            buf.len() as u32,
                            Some(&mut read),
                        )
                    };
                    if hr.is_err() || read == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buf[..read as usize]);
                }

                let decoded = imaging::decode_bytes(&bytes).ok_or_else(|| {
                    WebViewError::Snapshot("decode_bytes falló".into())
                })?;
                return Ok(Some(Snapshot(decoded)));
            } else {
                return Err(WebViewError::Snapshot("capture_preview falló".into()));
            }
        }
        if unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() } {
            if message.message == WM_QUIT {
                return Err(WebViewError::Snapshot("WM_QUIT durante la captura".into()));
            }
            let _ = unsafe { TranslateMessage(&message) };
            let _ = unsafe { DispatchMessageW(&message) };
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

unsafe extern "system" fn wnd_proc(
    _hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(_hwnd, msg, wparam, lparam) },
    }
}
