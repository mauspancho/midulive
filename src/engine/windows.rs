//! Stub del engine para Windows.
//! Proporciona estructuras y funciones dummy para compilar en Windows.
#[cfg(target_os = "macos")]

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// EstadÃ­sticas del motor (stub).
pub struct Stats {
    pub streaming: bool,
    pub recording: bool,
    pub frames_failed: u64,
    pub frames_lagged: u64,
    pub dests: Vec<DestStats>,
    pub bitrates: Vec<CanvasBitrate>,
    pub encoders: Vec<EncoderStatus>,
}

/// EstadÃ­sticas de un destino (stub).
pub struct DestStats {
    pub id: u64,
    pub dropped_frames: u64,
    pub total_frames: u64,
}

/// Bitrate de un lienzo (stub).
pub struct CanvasBitrate {
    pub canvas: u8,
    pub bitrate_kbps: u32,
}

/// Estado de un codificador (stub).
pub struct EncoderStatus {
    pub canvas: u8,
    pub hardware: bool,
    pub fps: f32,
    pub dropped_frames: u64,
}

/// Estado de salud de un frame (stub).
pub struct FrameHealth {
    pub healthy: bool,
    pub reason: Option<String>,
}

/// Estado de un destino (stub).
pub struct DestState {
    pub id: u64,
    pub enabled: bool,
}

/// Motor (stub para Windows).
pub struct Engine;

impl Engine {
    pub fn set_preview_canvases(&mut self, _canvases: &[super::Canvas]) {}
    pub fn stats(&self) -> Stats {
        Stats {
            streaming: false,
            recording: false,
            frames_failed: 0,
            frames_lagged: 0,
            dests: Vec::new(),
            bitrates: Vec::new(),
            encoders: Vec::new(),
        }
    }
    pub fn set_vertical(&mut self, _sizes: Option<(u32, u32)>) {}
    pub fn set_scene(&mut self, _id: u64) {}
    pub fn is_streaming(&self) -> bool { false }
    pub fn is_recording(&self) -> bool { false }
    pub fn add_destination(&mut self, _dest: &crate::config::Destination) -> Result<(), anyhow::Error> {
        Ok(())
    }
    pub fn remove_destination(&mut self, _id: u64) {}
    pub fn set_transition(&mut self, _transition: crate::config::TransitionSettings) {}
    pub fn set_chat_highlight(&mut self, _highlight: Option<crate::config::ChatHighlight>) {}
    pub fn set_scenes(&mut self, _scenes: &[crate::config::Scene]) {}
    pub fn apply_audio(&mut self, _audio: &crate::config::AudioSettings) {}
    pub fn set_hide_notifications(&mut self, _hide: bool) {}
    pub fn restart_capture(&mut self, _kind: &crate::config::SourceKind) {}
    pub fn native_size(&self, _source_id: u64) -> Option<(f32, f32)> { None }
    pub fn set_video(&mut self, _video: &crate::config::VideoSettings) {}
}

/// Clave de captura (stub).
pub struct CaptureKey;

/// Slot de frame (stub).
pub struct FrameSlot;

impl FrameSlot {
    pub fn generation(&self) -> u64 { 0 }
    pub fn get(&self) -> Option<super::PixelBuffer> { None }
}

/// Canal de captura (stub).
pub struct ScreenCapture;
impl ScreenCapture {
    pub fn start(_target: crate::config::Canvas, _slot: Arc<FrameSlot>, _control: Option<Arc<super::media::VideoControl>>, _video: &crate::config::VideoSettings, _consuming: Option<Arc<AtomicBool>>) -> Arc<dyn Any + Send + Sync> {
        Arc::new(Self)
    }
}

/// Captura AV (stub).
pub struct AvCapture;
impl AvCapture {
    pub fn camera(_device: &str, _slot: Arc<FrameSlot>, _size: (u32, u32), _consuming: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self)
    }
    pub fn microphone(_device: Option<&str>, _input: Arc<crate::engine::audio::AudioInput>) -> Arc<Self> {
        Arc::new(Self)
    }
}

/// Target de captura (stub).
pub struct ScreenTarget;

/// PixelBuffer (stub).
pub struct PixelBuffer;
