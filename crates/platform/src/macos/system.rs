// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Sistema: proceso, hilos, energía, GPU, pantallas, idioma y rutas.

pub use crate::types::{Display, HardwareInfo, Thermal, ThreadQos};

use crate::macos::cf::string_keyed;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_foundation::{NSActivityOptions, NSLocale, NSProcessInfo, NSProcessInfoThermalState, NSString};
use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};

/// Ejecuta `f` dentro de un `autoreleasepool`.
pub fn with_pool<R>(f: impl FnOnce() -> R) -> R {
    objc2::rc::autoreleasepool(|_| f())
}

/// Ejecuta `work` en un hilo propio llamado `name` (con `autoreleasepool` y
/// captura de pánicos). Si el sistema no puede crear más hilos, delega en la
/// cola global de GCD para no perder el cierre de sesiones nativas ni bloquear
/// un callback en curso.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
    use std::sync::{Arc, Mutex};
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    let slot = Arc::new(Mutex::new(Some(work)));
    let inner = slot.clone();
    let spawned = std::thread::Builder::new().name(clean).spawn(move || {
        let work = inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(work) = work {
            crate::macos::from_system(work);
        }
    });
    if let Err(e) = spawned {
        log::error!("No se pudo crear el hilo {name}: {e}; se ejecuta en la cola global");
        let work = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(work) = work {
            DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(DispatchQoS::Utility))
                .exec_async(move || crate::macos::from_system(work));
        }
    }
}

/// Segundos de CPU (usuario + sistema) que lleva consumidos el proceso.
pub fn cpu_time_secs() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` es una estructura rusage que getrusage rellena.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return 0.0;
    }
    // SAFETY: estructura de enteros: inicializada a cero y rellenada por el sistema.
    let usage = unsafe { usage.assume_init() };
    let secs = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    secs(usage.ru_utime) + secs(usage.ru_stime)
}

/// Fija la QoS del hilo actual. Devuelve `false` si el sistema la rechaza.
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    let class = match qos {
        ThreadQos::UserInteractive => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
        ThreadQos::UserInitiated => libc::qos_class_t::QOS_CLASS_USER_INITIATED,
        ThreadQos::Utility => libc::qos_class_t::QOS_CLASS_UTILITY,
        ThreadQos::Background => libc::qos_class_t::QOS_CLASS_BACKGROUND,
    };
    // SAFETY: sólo cambia la QoS del hilo que llama; no recibe punteros.
    unsafe { libc::pthread_set_qos_class_self_np(class, 0) == 0 }
}

/// Memoria física del proceso («Memoria» del Monitor de Actividad), en bytes.
pub fn memory_footprint() -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: `info` tiene el tamaño de rusage_info_v2, el formato pedido.
    let rc = unsafe {
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast::<libc::rusage_info_t>())
    };
    // SAFETY: estructura de enteros: inicializada a cero y rellenada por el sistema.
    (rc == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

fn sysctl_raw(name: &str, buf: Option<&mut [u8]>) -> Option<usize> {
    let name = CString::new(name).ok()?;
    let (ptr, mut size) = match buf {
        Some(buf) => (buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()),
        None => (std::ptr::null_mut(), 0),
    };
    // SAFETY: nombre terminado en nulo; `ptr` es nulo (consulta de tamaño) o
    // apunta a `size` bytes escribibles.
    let rc = unsafe { libc::sysctlbyname(name.as_ptr(), ptr, &mut size, std::ptr::null_mut(), 0) };
    (rc == 0).then_some(size)
}

/// Valor de texto de `sysctl` (`machdep.cpu.brand_string`…).
fn sysctl_string(name: &str) -> Option<String> {
    let size = sysctl_raw(name, None)?;
    let mut buf = vec![0u8; size];
    let size = sysctl_raw(name, Some(&mut buf))?;
    buf.truncate(buf.iter().position(|&b| b == 0).unwrap_or(size.min(buf.len())));
    String::from_utf8(buf).ok()
}

/// Valor numérico de `sysctl` (de 4 u 8 bytes).
fn sysctl_u64(name: &str) -> Option<u64> {
    let mut value = [0u8; 8];
    match sysctl_raw(name, Some(&mut value))? {
        8 => Some(u64::from_ne_bytes(value)),
        4 => Some(u32::from_ne_bytes(value[..4].try_into().ok()?) as u64),
        _ => None,
    }
}

/// Versión del sistema (`15.1`).
pub fn os_version() -> String {
    sysctl_string("kern.osproductversion").unwrap_or_default()
}

/// Versión mayor del sistema (`15`).
pub fn os_major_version() -> u32 {
    with_pool(|| NSProcessInfo::processInfo().operatingSystemVersion().majorVersion.max(0) as u32)
}

/// Descripción de la versión del sistema, tal como la da `NSProcessInfo`
/// (`Version 15.1 (Build 24B83)`).
pub fn os_description() -> String {
    with_pool(|| NSProcessInfo::processInfo().operatingSystemVersionString().to_string())
}

/// Nombre del procesador (vacío si no se conoce).
pub fn cpu_brand() -> String {
    sysctl_string("machdep.cpu.brand_string").unwrap_or_default()
}

/// Procesador, núcleos y memoria del equipo.
pub fn hardware_info() -> HardwareInfo {
    HardwareInfo {
        model: cpu_brand(),
        cpu_cores: sysctl_u64("hw.physicalcpu").unwrap_or(1) as u32,
        logical_cores: sysctl_u64("hw.logicalcpu").unwrap_or(1) as u32,
        memory_bytes: sysctl_u64("hw.memsize").unwrap_or(0),
        memory_free_bytes: sysctl_u64("vm.page_free_count")
            .unwrap_or(0)
            .saturating_mul(sysctl_u64("hw.pagesize").unwrap_or(16384)),
    }
}

/// Estado térmico del sistema.
pub fn thermal_state() -> Thermal {
    with_pool(|| match NSProcessInfo::processInfo().thermalState() {
        NSProcessInfoThermalState::Fair => Thermal::Fair,
        NSProcessInfoThermalState::Serious => Thermal::Serious,
        NSProcessInfoThermalState::Critical => Thermal::Critical,
        _ => Thermal::Nominal,
    })
}

/// Si el usuario tiene activado el modo de bajo consumo.
pub fn low_power_mode() -> bool {
    with_pool(|| NSProcessInfo::processInfo().isLowPowerModeEnabled())
}

/// Mientras viva, impide el reposo del sistema por inactividad (y, si se
/// pide, el apagado de la pantalla) y marca el proceso como crítico en latencia.
pub struct KeepAwake {
    _activity: Activity,
}

impl KeepAwake {
    pub fn begin(reason: &str, keep_display: bool) -> Self {
        let mut options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
        if keep_display {
            options |= NSActivityOptions::IdleDisplaySleepDisabled;
        }
        Self { _activity: Activity::begin(options, &NSString::from_str(reason)) }
    }
}

/// Actividad de `NSProcessInfo`: dura lo que el valor.
struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Activity {
    fn begin(options: NSActivityOptions, reason: &NSString) -> Self {
        with_pool(|| Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, reason)))
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        // SAFETY: es el token que devolvió beginActivityWithOptions:reason:, y se termina una vez.
        with_pool(|| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
    }
}

/// Idiomas preferidos del usuario, por orden (`es-ES`, `en-US`…).
pub fn preferred_languages() -> Vec<String> {
    with_pool(|| NSLocale::preferredLanguages().iter().map(|l| l.to_string()).collect())
}

/// Identificadores de las pantallas activas: una consulta barata para detectar
/// cambios sin resolver UUID ni modo (ver `displays`).
pub fn display_ids() -> Vec<u32> {
    crate::macos::cg::active_displays()
}

/// Pantallas activas con su UUID, tamaño en píxeles y frecuencia.
pub fn displays() -> Vec<Display> {
    use objc2_core_graphics::{CGDisplayCopyDisplayMode, CGDisplayMode};

    crate::macos::cg::active_displays()
        .into_iter()
        .map(|id| {
            let uuid = crate::macos::cg::display_uuid(id);
            let mode = CGDisplayCopyDisplayMode(id);
            Display {
                id,
                uuid,
                width: CGDisplayMode::pixel_width(mode.as_deref()) as u32,
                height: CGDisplayMode::pixel_height(mode.as_deref()) as u32,
                refresh_hz: CGDisplayMode::refresh_rate(mode.as_deref()),
            }
        })
        .collect()
}

/// Atiende el bucle de eventos del hilo principal sin icono en el Dock (las
/// fuentes de navegador necesitan `NSApplication`). Si el bucle acaba, cierra el proceso.
pub fn run_headless() -> ! {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Accessory);
    }
    objc2_core_foundation::CFRunLoop::run();
    std::process::exit(0)
}

/// Carpeta de registros de la app (`~/Library/Logs/Midulive`).
pub fn log_dir() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join("Library/Logs/Midulive"))
}

/// ¿Hay otra instancia de Midulive (la app, no esta orden) en marcha?
pub fn app_running() -> bool {
    let own = std::process::id().to_string();
    std::process::Command::new("pgrep")
        .args(["-x", "midulive"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).lines().any(|pid| pid.trim() != own))
        .unwrap_or(false)
}

/// Bytes disponibles para el usuario en el volumen de `dir`.
pub fn available_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: ruta terminada en nulo y `stats` es una estructura statvfs que se rellena.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: estructura de enteros: inicializada a cero y rellenada por el sistema.
    let stats = unsafe { stats.assume_init() };
    Some((stats.f_bavail as u64).saturating_mul(stats.f_frsize))
}

/// Abre `urls` en una ventana nueva de Helium (el navegador que usa la app).
pub fn open_urls(urls: &[String]) -> Result<(), String> {
    if urls.is_empty() {
        return Ok(());
    }
    let mut open = std::process::Command::new("/usr/bin/open");
    // `-n`: con Helium ya abierto, `open` ignoraría los argumentos; Helium los
    // pasa a su instancia.
    open.args(["-n", "-a", "Helium", "--args", "--new-window"]).args(urls);
    let out = open.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

// ---------- IOKit ----------

type IoObject = u32;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(main_port: u32, matching: *mut c_void, existing: *mut IoObject) -> i32;
    fn IOIteratorNext(iterator: IoObject) -> IoObject;
    fn IORegistryEntryCreateCFProperty(entry: IoObject, key: &CFString, allocator: *const c_void, options: u32)
    -> *mut CFType;
    fn IORegistryEntryGetRegistryEntryID(entry: IoObject, id: *mut u64) -> i32;
    fn IOObjectRelease(object: IoObject) -> i32;
}

/// Objeto de IOKit que se suelta al salir de ámbito.
struct Object(IoObject);

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: objeto propio (devuelto con +1 por IOKit), que se suelta una vez.
        unsafe { IOObjectRelease(self.0) };
    }
}

/// «Device Utilization %» de las estadísticas del acelerador (IOAccelerator).
/// Con varias GPU se queda con la de `registry_id`; si no la encuentra, la más usada.
pub fn gpu_utilization(registry_id: Option<u64>) -> Option<f32> {
    let key = CFString::from_static_str("PerformanceStatistics");
    let util_key = CFString::from_static_str("Device Utilization %");
    let mut matched = None;
    let mut highest: Option<f32> = None;
    // SAFETY: nombre de clase terminado en nulo.
    let matching = unsafe { IOServiceMatching(c"IOAccelerator".as_ptr()) };
    if matching.is_null() {
        return None;
    }
    let mut iter: IoObject = 0;
    // SAFETY: consume `matching` (siempre, también si falla) y rellena `iter`.
    if unsafe { IOServiceGetMatchingServices(0, matching, &mut iter) } != 0 || iter == 0 {
        return None;
    }
    let iter = Object(iter);
    loop {
        // SAFETY: iterador válido; devuelve cada entrada con +1 (0 al acabar).
        let entry = unsafe { IOIteratorNext(iter.0) };
        if entry == 0 {
            break;
        }
        let entry = Object(entry);
        // SAFETY: entrada y clave válidas; la propiedad se devuelve con +1 (o nula).
        let raw = unsafe { IORegistryEntryCreateCFProperty(entry.0, &key, std::ptr::null(), 0) };
        let util = std::ptr::NonNull::new(raw)
            // SAFETY: propiedad con +1 que pasa a CFRetained.
            .map(|p| unsafe { CFRetained::from_raw(p) })
            .and_then(|v| v.downcast::<CFDictionary>().ok())
            .and_then(|d| string_keyed(&d).get(&util_key)?.downcast::<CFNumber>().ok()?.as_i64())
            .map(|u| u.clamp(0, 100) as f32);
        if let Some(util) = util {
            let mut id = 0u64;
            if registry_id.is_some()
                // SAFETY: entrada válida y salida a una variable local.
                && unsafe { IORegistryEntryGetRegistryEntryID(entry.0, &mut id) } == 0
                && Some(id) == registry_id
            {
                matched = Some(util);
            }
            highest = Some(highest.map_or(util, |h| h.max(util)));
        }
    }
    matched.or(highest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_version_looks_like_macos() {
        assert!(os_version().starts_with(|c: char| c.is_ascii_digit()));
    }

    #[test]
    fn display_ids_match_displays() {
        let ids: Vec<u32> = displays().iter().map(|d| d.id).collect();
        assert_eq!(display_ids(), ids);
    }

    #[test]
    fn main_display_is_listed() {
        assert!(displays().iter().any(|d| d.width > 0 && d.height > 0));
    }

    #[test]
    fn available_space_of_tmp_is_positive() {
        assert!(available_space(&std::env::temp_dir()).unwrap() > 0);
    }

    #[test]
    fn preferred_languages_not_empty() {
        assert!(!preferred_languages().is_empty());
    }
}
