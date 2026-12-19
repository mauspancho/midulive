//! Stub de platform para Windows.
//! Proporciona implementaciones mínimas de las funciones que Midulive usa
//! desde `crates/platform`, sin depender de frameworks de Apple.

pub mod system {
    use std::path::PathBuf;

    /// Carpeta de registros: %LOCALAPPDATA%\Midulive\Logs
    pub fn log_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join("Midulive").join("Logs"))
    }

    /// IDs de pantallas conectadas (stub: vacío en Windows).
    pub fn display_ids() -> Vec<u32> {
        Vec::new()
    }

    /// Información de pantallas (stub: vacío en Windows).
    pub fn displays() -> Vec<super::DisplayInfo> {
        Vec::new()
    }

    /// Versión del sistema operativo (stub).
    pub fn os_version() -> String {
        "Windows".to_string()
    }

    /// Marca de CPU (stub).
    pub fn cpu_brand() -> String {
        "Unknown CPU".to_string()
    }

    /// Cambiar QoS del hilo (stub: siempre true).
    pub fn set_thread_qos(_qos: super::ThreadQos) -> bool {
        true
    }

    /// Ejecutar sin interfaz gráfica (stub: no-op).
    pub fn run_headless() -> ! {
        std::process::exit(0)
    }

    /// Ejecutar una función dentro de un pool del sistema (stub: ejecuta directamente).
    pub fn with_pool<F, R>(f: F) -> R
    where
        F: FnOnce() -> R,
    {
        f()
    }

    /// Spawn detached thread (stub).
    pub fn spawn_detached(_name: &str, _f: impl FnOnce() + Send + 'static) {}
}

pub mod process {
    /// Spawn detached (stub).
    pub fn spawn_detached(_name: &str, _f: impl FnOnce() + Send + 'static) {}

    /// Set thread QoS (stub).
    pub fn set_thread_qos(_qos: super::ThreadQos) -> bool {
        true
    }

    /// Is thread alive? (stub).
    pub fn is_alive(_tid: u64) -> bool {
        true
    }

    /// Sysctl string (stub).
    pub fn sysctl_string(_key: &str) -> Option<String> {
        None
    }
}

pub mod fs {
    /// List directory (stub).
    pub fn list_dir(_path: &std::path::Path) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    /// Is path writable? (stub).
    pub fn is_writable(_path: &std::path::Path) -> bool {
        true
    }

    /// Swap file? (stub).
    pub fn swap(_path: &std::path::Path) -> std::io::Result<()> {
        Ok(())
    }
}

pub mod ci {
    /// Is CI environment? (stub).
    pub fn is_ci() -> bool {
        false
    }

    /// Write PNG (stub).
    pub fn write_png(_path: &std::path::Path, _pixels: &[u8], _width: u32, _height: u32) -> std::io::Result<()> {
        Ok(())
    }
}

pub mod cg {
    /// Pantallas activas (stub: vacío en Windows).
    pub fn active_displays() -> Vec<u32> {
        Vec::new()
    }

    /// UUID de una pantalla (stub: vacío en Windows).
    pub fn display_uuid(_id: u32) -> Option<String> {
        None
    }
}

pub mod input {
    /// Gancho de botones del ratón (stub: no disponible en Windows).
    pub struct MouseButtonHook;

    impl MouseButtonHook {
        pub fn new() -> Option<Self> {
            None
        }
    }

    /// Permiso de accesibilidad (stub: siempre true en Windows).
    pub fn has_permission() -> bool {
        true
    }

    /// Request permission (stub: always granted).
    pub fn request_permission(_permission: &str) -> bool {
        true
    }

    /// Permission settings URL (stub).
    pub const PERMISSION_SETTINGS_URL: &str = "";
}

pub mod render {
    /// Tipos de render (stubs vacíos para Windows).
    pub struct PendingRender;
    pub struct Batch;
    pub struct DrawQuad;
    pub struct Gpu;
    pub struct GpuImage;
    pub struct QuadSource;
    pub struct QuadUniforms;
    pub struct Renderer;
    pub struct TargetFormat;
    pub struct TargetPlanes;
    pub enum CanvasFormat {}
    pub enum FontDesign {}
    pub enum FontWeight {}
    pub enum Interpolation {}
    pub enum LineFont {}
    pub enum Painter {}
    pub enum Rect {}
    pub enum TextFont {}
    pub enum TextLayout {}

    impl Renderer {
        pub fn new(_gpu: Gpu) -> Self {
            Self
        }
        pub fn renderer(&self) -> Self {
            Self
        }
        pub fn clear_images(&mut self, _a: bool, _b: bool) {}
        pub fn release_unused_pools(&mut self, _a: bool, _b: bool) {}
        pub fn set_clock(&mut self, _tick: u64) {}
        pub fn retain_sources(&mut self, _keep: &std::collections::HashMap<u64, bool>, _chat: super::ChatHighlight) {}
        pub fn set_twitch_alert(&mut self, _alert: super::TwitchAlert) {}
        pub fn take_twitch_layers(&self) -> Option<super::TwitchLayers> {
            None
        }
        pub fn take_sizes_changed(&mut self) -> bool {
            false
        }
        pub fn submit_frame(&self, _layers: &[super::Layer], _target: super::Target, _preview_size: Option<(u32, u32)>) -> Option<super::PendingRender> {
            None
        }
        pub fn submit_transition(&self, _first: &super::RenderScene, _second: Option<&super::RenderScene>, _opacity: f32, _target: super::Target, _preview: Option<(u32, u32)>) -> Option<super::PendingRender> {
            None
        }
        pub fn compose_at(&self, _layout: &super::Scene, _now_ms: u64, _get_frame: impl Fn(usize) -> Option<super::PixelBuffer>) -> Vec<super::Layer> {
            Vec::new()
        }
    }
}

// Re-exportar tipos que se esperan en platform::render
pub use render::*;

// Tipos que se esperan en platform::system
pub use system::*;

// Tipos que se esperan en platform::input
pub use input::*;

// Tipos adicionales esperados por midulive
pub struct DisplayInfo;
pub struct ThreadQos;
pub struct ChatHighlight;
pub struct TwitchAlert;
pub struct TwitchLayers;
pub struct Layer;
pub struct Target;
pub struct PixelBuffer;
pub struct Scene;
pub struct RenderScene;
