//! Captura (reserva): ni pantallas ni dispositivos; nunca entra en pánico.

use std::collections::HashMap;
use std::sync::Arc;

pub use crate::types::{
    AudioBlock, AudioSamples, DeviceInfo, DisplayInfo, FrameInterval, Permission, SampleHandler, ShareDisplay,
    ShareWindow, ShareableContent, StopReason, StreamOptions, StreamTarget, WindowInfo,
};
use crate::types::PixelFormat;

/// Contenido capturable: aquí siempre vacío.
pub struct Shareable;

impl Shareable {
    pub fn displays(&self) -> Vec<ShareDisplay> {
        Vec::new()
    }

    pub fn windows(&self) -> Vec<ShareWindow> {
        Vec::new()
    }
}

/// Sin contenido capturable: `then` se llama una vez con `None`.
pub fn fetch_shareable(_on_screen_only: bool, then: impl Fn(Option<&Shareable>) + Send + 'static) {
    then(None);
}

/// Sin Centro de notificaciones: no hay procesos que ocultar.
pub fn notification_center_pids() -> Vec<i32> {
    Vec::new()
}

/// Captura de pantalla: no se puede crear.
pub struct ScreenStream;

impl ScreenStream {
    pub fn build(
        _content: &Shareable,
        _target: &StreamTarget,
        _options: StreamOptions,
        _handler: Arc<dyn SampleHandler>,
    ) -> Option<Self> {
        None
    }

    pub fn start(&self) {}

    pub fn display_id(&self) -> Option<u32> {
        None
    }

    pub fn stopped_by_system(&self) -> Option<StopReason> {
        None
    }

    pub fn stop(&self) {}

    pub fn set_frame_interval(&self, _interval: FrameInterval) {}
}

pub fn screen_permission() -> bool {
    false
}

pub fn request_screen_permission() -> bool {
    false
}

pub fn permission(_video: bool) -> Permission {
    Permission::Denied
}

/// Sin diálogo que mostrar: responde que no.
pub fn request_permission(_video: bool, then: impl Fn(bool) + Send + 'static) {
    then(false);
}

pub fn list_devices(_video: bool) -> Vec<DeviceInfo> {
    Vec::new()
}

pub fn default_device(_video: bool) -> Option<DeviceInfo> {
    None
}

pub fn connected_device_id(_video: bool, _id: Option<&str>) -> Option<String> {
    None
}

pub fn display_uuid(_id: u32) -> String {
    String::new()
}

pub fn display_names() -> HashMap<u32, String> {
    HashMap::new()
}

pub fn main_display_id() -> u32 {
    0
}

/// Sesión de cámara o micrófono: no se puede crear.
pub struct CaptureSession;

impl CaptureSession {
    pub fn build(
        _video: bool,
        _canvas: Option<(u32, u32)>,
        _device_id: Option<&str>,
        _pixel_format: PixelFormat,
        _audio_rate: u32,
        _handler: Arc<dyn SampleHandler>,
        _debug: bool,
    ) -> Option<Self> {
        None
    }

    pub fn start(&self) {}

    pub fn stop(&self) {}

    pub fn is_running(&self) -> bool {
        false
    }

    pub fn device_connected(&self) -> bool {
        false
    }

    pub fn device_id(&self) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_to_capture_and_nothing_panics() {
        let (tx, rx) = std::sync::mpsc::channel();
        fetch_shareable(true, move |content| tx.send(content.is_none()).unwrap());
        assert!(rx.recv().unwrap());
        assert!(list_devices(true).is_empty() && list_devices(false).is_empty());
        assert!(default_device(false).is_none() && connected_device_id(true, Some("x")).is_none());
        assert_eq!(permission(true), Permission::Denied);
        assert!(!screen_permission() && !request_screen_permission());
        let (tx, rx) = std::sync::mpsc::channel();
        request_permission(false, move |granted| tx.send(granted).unwrap());
        assert!(!rx.recv().unwrap());
        assert!(display_names().is_empty() && display_uuid(1).is_empty());
    }
}
