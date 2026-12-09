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
    None
}

pub fn available_space(_dir: &Path) -> Option<u64> {
    None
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
