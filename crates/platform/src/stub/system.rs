// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Sistema (reserva): valores vacíos o por defecto, sin entrar nunca en pánico.

pub use crate::types::{Display, HardwareInfo, Thermal, ThreadQos};
use std::path::{Path, PathBuf};

/// Ejecuta `f` (este sistema no tiene `autoreleasepool`).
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

pub fn set_thread_qos(_qos: ThreadQos) -> bool {
    false
}

pub fn cpu_time_secs() -> f64 {
    0.0
}

pub fn memory_footprint() -> Option<u64> {
    None
}

pub fn os_version() -> String {
    String::new()
}

pub fn os_major_version() -> u32 {
    0
}

pub fn os_description() -> String {
    String::new()
}

pub fn cpu_brand() -> String {
    String::new()
}

pub fn hardware_info() -> HardwareInfo {
    HardwareInfo::default()
}

pub fn thermal_state() -> Thermal {
    Thermal::Nominal
}

pub fn low_power_mode() -> bool {
    false
}

pub fn gpu_utilization(_registry_id: Option<u64>) -> Option<f32> {
    None
}

/// Sin efecto en este sistema.
pub struct KeepAwake;

impl KeepAwake {
    pub fn begin(_reason: &str, _keep_display: bool) -> Self {
        Self
    }
}

pub fn preferred_languages() -> Vec<String> {
    Vec::new()
}

pub fn display_ids() -> Vec<u32> {
    Vec::new()
}

pub fn displays() -> Vec<Display> {
    Vec::new()
}

/// Espera sin hacer nada (no hay bucle de eventos que atender).
pub fn run_headless() -> ! {
    loop {
        std::thread::park();
    }
}

pub fn log_dir() -> Option<PathBuf> {
    // %LOCALAPPDATA%\Midulive\Logs en Windows y, en Linux,
    // $XDG_STATE_HOME/midulive/logs (o ~/.local/state/midulive/logs).
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Midulive").join("Logs"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))?;
        Some(base.join("midulive").join("logs"))
    }
}

pub fn available_space(_dir: &Path) -> Option<u64> {
    None
}

/// ¿Hay otra instancia de Midulive (la app, no esta orden) en marcha?
pub fn app_running() -> bool {
    let own = std::process::id().to_string();
    #[cfg(target_os = "windows")]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq midulive.exe", "/FO", "CSV", "/NH"])
            .output();
        out.map(|out| {
            String::from_utf8_lossy(&out.stdout).lines().any(|line| {
                let mut fields = line.split("\",\"");
                fields.next();
                fields.next().is_some_and(|pid| pid.trim_matches('"').trim() != own)
            })
        })
        .unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("pgrep")
            .args(["-x", "midulive"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).lines().any(|pid| pid.trim() != own))
            .unwrap_or(false)
    }
}

/// Abre cada URL en el navegador por defecto del sistema.
pub fn open_urls(urls: &[String]) -> Result<(), String> {
    for url in urls {
        #[cfg(target_os = "windows")]
        let status = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .status();
        #[cfg(not(target_os = "windows"))]
        let status = std::process::Command::new("xdg-open").arg(url).status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => return Err(format!("el navegador terminó con {status}")),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_displays() {
        assert!(displays().is_empty());
        assert!(display_ids().is_empty());
    }

    #[test]
    fn no_available_space() {
        assert!(available_space(Path::new(".")).is_none());
    }

    #[test]
    fn pool_returns_value() {
        assert_eq!(with_pool(|| 7), 7);
    }
}
