//! Codificación sin implementación: las sesiones no existen (los tipos no
//! tienen valores) y los constructores devuelven error, así que nada entra en pánico.

pub use crate::types::{
    Codec, EncodeError, EncodedFrame, H264Profile, HardwarePreference, RateControl, VideoSessionConfig,
};
use super::frame::PixelBuffer;

/// Sesión de vídeo. Sin valores: este sistema no codifica.
pub enum VideoSession {}

impl VideoSession {
    pub fn new(
        _cfg: &VideoSessionConfig,
        _on_output: impl Fn(Result<EncodedFrame, EncodeError>) + Send + Sync + 'static,
    ) -> Result<Self, EncodeError> {
        Err(EncodeError::Unsupported)
    }

    pub fn is_hardware(&self) -> Option<bool> {
        match *self {}
    }

    pub fn set_bitrate(&self, _kbps: u32) -> bool {
        match *self {}
    }

    pub fn encode(
        &self,
        _frame: &PixelBuffer,
        _pts_ms: u64,
        _duration_ms: u64,
        _force_keyframe: bool,
    ) -> Result<(), EncodeError> {
        match *self {}
    }

    pub fn warm_up(&self, _frame: &PixelBuffer) -> Result<(), EncodeError> {
        match *self {}
    }

    pub fn flush(&self) {
        match *self {}
    }

    pub fn invalidate(&self) {
        match *self {}
    }
}

/// Codificador AAC. Sin valores: este sistema no codifica.
pub enum AacEncoder {}

impl AacEncoder {
    /// Siempre falla con `unimpErr` (-4), el código «sin implementación» del
    /// sistema de errores clásico (el mismo tipo de código que devuelve macOS).
    pub fn new(
        _sample_rate: u32,
        _output_rate: u32,
        _channels: u32,
        _frames_per_packet: u32,
        _bitrate_bps: u32,
    ) -> Result<Self, i32> {
        Err(-4)
    }

    pub fn leading_frames(&self) -> u32 {
        match *self {}
    }

    pub fn encode(&mut self, _pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        match *self {}
    }

    pub fn reset(&mut self) {
        match *self {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoders_are_unsupported_and_never_panic() {
        let cfg = VideoSessionConfig {
            codec: Codec::H264,
            width: 1280,
            height: 720,
            input_size: (1280, 720),
            input_format: crate::types::PixelFormat::Nv12Video,
            fps: 30,
            bitrate_kbps: 2500,
            keyframe_interval_secs: 2,
            hardware: HardwarePreference::Software,
            h264_profile: H264Profile::High,
            rate_control: RateControl::Cbr,
            real_time: true,
            quality: None,
        };
        assert!(matches!(VideoSession::new(&cfg, |_| {}), Err(EncodeError::Unsupported)));
        assert!(matches!(AacEncoder::new(48_000, 48_000, 2, 1024, 160_000), Err(-4)));
    }
}
