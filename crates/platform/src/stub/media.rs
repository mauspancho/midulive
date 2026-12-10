//! Lectura de archivos de vídeo sin soporte: abrir devuelve `Unsupported`.

use super::frame::PixelBuffer;
use crate::types::{MediaError, VideoGeometry};
use std::time::Duration;

/// Archivo de vídeo (nunca se llega a crear en este sistema).
pub struct VideoFile(());

impl VideoFile {
    pub fn open(_path: &str) -> Result<Self, MediaError> {
        Err(MediaError::Unsupported)
    }

    pub fn duration_secs(&self) -> f64 {
        0.0
    }

    pub fn has_audio(&self) -> bool {
        false
    }

    pub fn geometry(&self) -> Option<VideoGeometry> {
        None
    }

    pub fn reader(&self, _start: Duration, _with_video: bool, _audio_rate: u32, _channels: u32) -> Result<VideoReader, MediaError> {
        Err(MediaError::Unsupported)
    }
}

/// Una pasada de lectura (nunca se llega a crear en este sistema).
pub struct VideoReader(());

impl VideoReader {
    pub fn has_audio(&self) -> bool {
        false
    }

    pub fn has_video(&self) -> bool {
        false
    }

    pub fn next_video(&self) -> Option<(Option<PixelBuffer>, Duration)> {
        None
    }

    pub fn next_audio(&self) -> Option<AudioChunk> {
        None
    }

    pub fn finish(&self) -> Option<String> {
        None
    }
}

/// Un bloque de audio (nunca se llega a crear en este sistema).
pub struct AudioChunk(());

impl AudioChunk {
    pub fn pts(&self) -> Duration {
        Duration::ZERO
    }

    pub fn frames(&self) -> usize {
        0
    }

    pub fn copy_into(&self, into: &mut Vec<f32>) {
        into.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_files_are_unsupported_and_never_panic() {
        assert!(matches!(VideoFile::open("/tmp/clip.mp4"), Err(MediaError::Unsupported)));
        let reader = VideoReader(());
        assert!(!reader.has_audio() && !reader.has_video());
        assert!(reader.next_video().is_none());
        assert!(reader.next_audio().is_none());
        assert!(reader.finish().is_none());
    }
}
