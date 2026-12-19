//! Stub del engine para Windows (solo compilaciÃ³n, sin funcionalidad de captura real).
#[cfg(target_os = "macos")]

#[cfg(target_os = "macos")]
pub mod audio;
#[cfg(target_os = "macos")]
pub mod browser;
#[cfg(target_os = "macos")]
pub mod capture;
#[cfg(target_os = "macos")]
pub mod compositor;
#[cfg(target_os = "macos")]
pub mod core;
#[cfg(target_os = "macos")]
pub mod devices;
#[cfg(target_os = "macos")]
pub mod enhanced;
#[cfg(target_os = "macos")]
pub mod flv;
#[cfg(target_os = "macos")]
pub mod gpu;
#[cfg(target_os = "macos")]
pub mod media;
#[cfg(target_os = "macos")]
pub mod output;
#[cfg(target_os = "macos")]
pub mod recorder;
#[cfg(target_os = "macos")]
pub mod rtmp;
#[cfg(target_os = "macos")]
pub mod segment;
#[cfg(target_os = "macos")]
pub mod sys;
#[cfg(target_os = "macos")]
pub mod video_encoder;
#[cfg(target_os = "macos")]
pub mod voice;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "macos")]
pub use self::core::{DestStats, Engine, FrameHealth, Stats};
#[cfg(target_os = "macos")]
pub use self::output::DestState;

#[cfg(target_os = "windows")]
pub use self::windows::*;

#[cfg(target_os = "macos")]
use self::audio::AudioInput;
#[cfg(target_os = "macos")]
use self::capture::{CaptureKey, FrameSlot};
#[cfg(target_os = "macos")]
use crate::config::VideoSettings;

#[cfg(target_os = "macos")]
pub(super) fn frame_timings_enabled() -> bool {
    std::env::var_os("MIDULIVE_FRAME_TIMINGS").is_some_and(|v| v == "1")
}

#[cfg(target_os = "windows")]
pub(super) fn frame_timings_enabled() -> bool {
    false
}

#[cfg(target_os = "macos")]
pub fn start_capture(
    key: &CaptureKey,
    slot: Arc<FrameSlot>,
    video: &VideoSettings,
    control: Option<Arc<media::VideoControl>>,
    consuming: &Arc<AtomicBool>,
) -> Arc<dyn Any + Send + Sync> {
    use devices::{AvCapture, ScreenCapture, ScreenTarget};
    match key {
        CaptureKey::Display { display, cursor } => {
            let target = ScreenTarget::Display { display: display.clone(), cursor: *cursor };
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(consuming.clone())))
        }
        CaptureKey::Window(id) => {
            let target = ScreenTarget::Window(*id);
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(consuming.clone())))
        }
        CaptureKey::Camera(device) => {
            Arc::new(AvCapture::camera(device, slot, (video.height.min(video.width), video.fps), consuming.clone()))
        }
        CaptureKey::Video(path) => {
            Arc::new(media::VideoPlayer::start(path, slot, control.unwrap_or_default(), consuming.clone(), video.fps))
        }
        CaptureKey::Browser(source) => Arc::new(browser::BrowserCapture::start(source, slot, consuming.clone())),
    }
}

#[cfg(target_os = "macos")]
pub fn start_mic(device: Option<&str>, input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    Some(Arc::new(devices::AvCapture::microphone(device, input)))
}

#[cfg(target_os = "macos")]
pub fn start_system_audio(input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    let video = VideoSettings::default();
    Some(Arc::new(devices::ScreenCapture::start(devices::ScreenTarget::SystemAudio, None, Some(input), &video, None)))
}
