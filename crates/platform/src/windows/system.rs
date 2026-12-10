// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Sistema en Windows: versión, hardware, memoria, energía y rutas.
//!
//! Sustituye al stub en lo que la interfaz y el motor consultan de verdad
//! (estado del equipo, pantallas, mantener el equipo despierto) y deja en
//! `None` lo que todavía no hay: temperatura y uso de la GPU.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, SYSTEM_POWER_STATUS,
    SetThreadExecutionState,
};
use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, RelationProcessorCore,
    SYSTEM_INFO,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub use crate::types::{Display, HardwareInfo, Thermal, ThreadQos};

/// Ejecuta `f` (Windows no tiene `autoreleasepool`).
pub fn with_pool<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Ejecuta `work` en un hilo propio llamado `name`, capturando pánicos.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    let spawned = std::thread::Builder::new().name(clean).spawn(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    });
    if let Err(e) = spawned {
        log::error!("No se pudo crear el hilo {name}: {e}");
    }
}

/// Prioridad del hilo actual: alta para plazos de frame, normal para el resto.
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    let priority = match qos {
        ThreadQos::UserInteractive | ThreadQos::UserInitiated => THREAD_PRIORITY_HIGHEST,
        ThreadQos::Utility => THREAD_PRIORITY_NORMAL,
        ThreadQos::Background => THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: sólo cambia la prioridad del hilo que llama.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) }.is_ok()
}

fn filetime_ticks(time: windows::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// Tiempo de CPU del proceso (usuario y kernel), en segundos.
pub fn cpu_time_secs() -> f64 {
    let mut creation = Default::default();
    let mut exit = Default::default();
    let mut kernel = Default::default();
    let mut user = Default::default();
    // SAFETY: handles y estructuras locales válidas para la llamada.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok.is_err() {
        return 0.0;
    }
    // FILETIME cuenta intervalos de 100 ns.
    (filetime_ticks(kernel) + filetime_ticks(user)) as f64 / 10_000_000.0
}

/// Memoria en uso (working set), en bytes.
pub fn memory_footprint() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: sólo lee contadores del propio proceso.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    ok.ok().map(|()| counters.WorkingSetSize as u64)
}

fn registry_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    let key: Vec<u16> = key.encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buffer = [0u16; 512];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: claves y nombres terminados en NUL; el destino declara su tamaño.
    let ok = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if ok.is_err() {
        return None;
    }
    let len = (size as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    Some(text.trim_end_matches('\0').to_string())
}

/// Versión de Windows sin el nombre del sistema: «11 Pro 24H2».
pub fn os_version() -> String {
    let name = registry_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "ProductName",
    )
    .unwrap_or_default();
    let release = registry_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "DisplayVersion",
    )
    .or_else(|| registry_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "ReleaseId"))
    .unwrap_or_default();
    let name = name.strip_prefix("Windows ").unwrap_or(&name).to_string();
    match (name.is_empty(), release.is_empty()) {
        (false, false) => format!("{name} {release}"),
        (false, true) => name,
        _ => String::new(),
    }
}

/// Número de versión mayor de Windows (10 en Windows 10 y 11).
pub fn os_major_version() -> u32 {
    let build = registry_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )
    .and_then(|build| build.parse::<u32>().ok())
    .unwrap_or(0);
    // Windows 11 empezó en la compilación 22000.
    if build >= 22000 { 11 } else { 10 }
}

pub fn os_description() -> String {
    let version = os_version();
    let build = registry_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    );
    match (version.is_empty(), build) {
        (false, Some(build)) => format!("Windows {version} ({build})"),
        (false, None) => format!("Windows {version}"),
        (true, Some(build)) => format!("Windows ({build})"),
        (true, None) => "Windows".to_string(),
    }
}

pub fn cpu_brand() -> String {
    registry_string(
        HKEY_LOCAL_MACHINE,
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    )
    .map(|brand| brand.trim().to_string())
    .unwrap_or_default()
}

fn physical_cores() -> u32 {
    let mut len = 0u32;
    // SAFETY: con un puntero nulo la llamada sólo devuelve el tamaño necesario.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return 0;
    }
    // Los registros son de tamaño variable; el búfer es de bytes.
    let mut buffer = vec![0u8; len as usize];
    // SAFETY: el búfer mide exactamente lo que pidió el sistema.
    if unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buffer.as_mut_ptr().cast()), &mut len)
    }
    .is_err()
    {
        return 0;
    }
    let mut offset = 0usize;
    let mut count = 0u32;
    while offset + 8 <= len as usize {
        let size = u32::from_ne_bytes([buffer[offset], buffer[offset + 1], buffer[offset + 2], buffer[offset + 3]]);
        let size = size as usize;
        if size < 8 || offset + size > len as usize {
            break;
        }
        count += 1;
        offset += size;
    }
    count
}

pub fn hardware_info() -> HardwareInfo {
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: estructura local con `dwLength` relleno.
    let _ = unsafe { GlobalMemoryStatusEx(&mut memory) };
    let mut info = SYSTEM_INFO::default();
    // SAFETY: estructura local de salida.
    unsafe { GetSystemInfo(&mut info) };
    let logical = info.dwNumberOfProcessors.max(1);
    let physical = physical_cores();
    HardwareInfo {
        model: cpu_brand(),
        cpu_cores: if physical == 0 { logical } else { physical },
        logical_cores: logical,
        memory_bytes: memory.ullTotalPhys,
        memory_free_bytes: memory.ullAvailPhys,
    }
}

pub fn thermal_state() -> Thermal {
    Thermal::Nominal
}

/// Ahorro de energía activo (modo batería de Windows).
pub fn low_power_mode() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: estructura local de salida.
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    ok.is_ok() && status.SystemStatusFlag == 1
}

/// Uso de la GPU: llega con la fase 3 (contadores PDH).
pub fn gpu_utilization(_registry_id: Option<u64>) -> Option<f32> {
    None
}

/// Mantiene el equipo (y la pantalla) despiertos mientras se emite.
pub struct KeepAwake;

impl KeepAwake {
    pub fn begin(_reason: &str, keep_display: bool) -> Self {
        let mut flags = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
        if keep_display {
            flags |= ES_DISPLAY_REQUIRED;
        }
        // SAFETY: sólo ajusta el estado de energía del hilo que llama.
        unsafe { SetThreadExecutionState(flags) };
        Self
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: vuelve al comportamiento normal del sistema.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Idioma de la interfaz de usuario (el primero de la lista del sistema).
pub fn preferred_languages() -> Vec<String> {
    let mut buffer = [0u16; 85];
    // SAFETY: búfer local con el tamaño que espera la llamada.
    let len = unsafe { GetUserDefaultLocaleName(&mut buffer) };
    if len <= 1 {
        return Vec::new();
    }
    let locale = String::from_utf16_lossy(&buffer[..(len - 1) as usize]);
    let language = locale.split('-').next().unwrap_or(&locale).to_string();
    vec![language]
}

pub fn display_ids() -> Vec<u32> {
    crate::windows::capture::monitors().into_iter().map(|m| m.id).collect()
}

pub fn displays() -> Vec<Display> {
    crate::windows::capture::monitors()
        .into_iter()
        .map(|m| Display { id: m.id, uuid: m.name, width: m.width, height: m.height, refresh_hz: m.refresh_hz })
        .collect()
}

/// Sin bucle de eventos que atender (la app usa GPUI): espera indefinida.
pub fn run_headless() -> ! {
    loop {
        std::thread::park();
    }
}

pub fn log_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Midulive").join("Logs"))
}

pub fn available_space(dir: &Path) -> Option<u64> {
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: ruta terminada en NUL y salida local.
    let ok = unsafe { GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut free), None, None) };
    ok.ok().map(|()| free)
}

/// ¿Hay otra instancia de Midulive (la app, no esta orden) en marcha?
pub fn app_running() -> bool {
    let own = std::process::id();
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: instantánea del sistema; se cierra y sólo se lee.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut running = false;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let name: Vec<u16> = entry.szExeFile.iter().copied().take_while(|&c| c != 0).collect();
                if String::from_utf16_lossy(&name).eq_ignore_ascii_case("midulive.exe")
                    && entry.th32ProcessID != own
                {
                    running = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snapshot);
        running
    }
}

/// Abre cada URL en el navegador por defecto del sistema.
pub fn open_urls(urls: &[String]) -> Result<(), String> {
    for url in urls {
        let target = wide(url);
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        // SAFETY: cadenas terminadas en NUL y handles nulos; sólo lanza el shell.
        let result = unsafe {
            ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(target.as_ptr()), None, None, SW_SHOWNORMAL)
        };
        if result.0 as isize <= 32 {
            return Err(format!("el navegador devolvió {}", result.0 as isize));
        }
    }
    Ok(())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_system_it_runs_on() {
        let version = os_version();
        assert!(version.starts_with("11") || version.starts_with("10") || version.starts_with("Server"), "{version}");
        assert!(os_major_version() >= 10);
        assert!(os_description().starts_with("Windows"));
        assert!(!cpu_brand().is_empty(), "Windows publica el modelo del procesador");
    }

    #[test]
    fn hardware_totals_are_plausible() {
        let hardware = hardware_info();
        assert!(hardware.logical_cores >= 1);
        assert!(hardware.cpu_cores >= 1 && hardware.cpu_cores <= hardware.logical_cores);
        assert!(hardware.memory_bytes > 1 << 30, "un PC con Windows tiene más de 1 GiB");
        assert!(hardware.memory_free_bytes <= hardware.memory_bytes);
    }

    #[test]
    fn process_metrics_are_available() {
        assert!(cpu_time_secs() >= 0.0);
        assert!(memory_footprint().is_some_and(|bytes| bytes > 1 << 20));
        assert!(available_space(Path::new(".")).is_some_and(|bytes| bytes > 1 << 20));
    }

    #[test]
    fn language_and_displays() {
        assert!(!preferred_languages().is_empty());
        assert_eq!(displays().len(), display_ids().len());
        assert!(display_ids().contains(&crate::windows::capture::main_display_id()));
        let display = &displays()[0];
        assert!(!display.uuid.is_empty());
        assert!(display.refresh_hz >= 0.0);
    }

    #[test]
    fn log_dir_lives_under_local_appdata() {
        let dir = log_dir().expect("LOCALAPPDATA");
        assert!(dir.ends_with(r"Midulive\Logs"));
    }

    #[test]
    fn thread_priority_changes() {
        assert!(set_thread_qos(ThreadQos::UserInteractive));
        assert!(set_thread_qos(ThreadQos::Background));
        assert!(set_thread_qos(ThreadQos::Utility));
    }

    #[test]
    fn keep_awake_is_scoped() {
        {
            let _awake = KeepAwake::begin("prueba", true);
        }
        let _awake = KeepAwake::begin("prueba", false);
    }

    #[test]
    fn pool_runs_inline() {
        assert_eq!(with_pool(|| 7), 7);
    }
}
