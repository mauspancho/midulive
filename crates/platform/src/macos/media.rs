//! AVFoundation: lectura de archivos de vídeo y audio (AVAssetReader).

/// Más que esto (unos 115 días) sólo lo declara un archivo dañado.
const MAX_DURATION_SECS: f64 = 1.0e7;

use crate::macos::capture::pcm_settings;
use crate::macos::cf::{ns, nsdict};
use crate::macos::cm::{SampleBufferExt, seconds};
use crate::frame::PixelBuffer;
use crate::types::{MediaError, VideoGeometry};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAsset, AVAssetReader, AVAssetReaderAudioMixOutput, AVAssetReaderOutput, AVAssetReaderStatus,
    AVAssetReaderTrackOutput, AVAssetReaderVideoCompositionOutput, AVAssetTrack, AVMediaTypeAudio, AVMediaTypeVideo,
    AVURLAsset, AVVideoComposition,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags, CMTimeRange, kCMTimePositiveInfinity};
use crate::types::PixelFormat;
use objc2_core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL, ns_string};
use std::time::Duration;

fn file_url(path: &str) -> Option<Retained<NSURL>> {
    if path.is_empty() {
        return None;
    }
    Some(NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), false))
}

/// Archivo audiovisual abierto.
pub struct VideoFile(Retained<AVURLAsset>);

impl VideoFile {
    /// Nunca falla: una ruta inválida sólo se nota al pedir el lector.
    pub fn open(path: &str) -> Result<Self, MediaError> {
        Ok(objc2::rc::autoreleasepool(|_| {
            let url = file_url(path)
                .or_else(|| NSURL::URLWithString(ns_string!("about:blank")))
                .unwrap_or_else(|| NSURL::fileURLWithPath_isDirectory(ns_string!("/"), true));
            // SAFETY: URL no nula; sin opciones.
            Self(unsafe { AVURLAsset::URLAssetWithURL_options(&url, None) })
        }))
    }

    /// Duración en segundos (NaN o 0 si no se conoce).
    pub fn duration_secs(&self) -> f64 {
        // SAFETY: recurso válido; sólo lee.
        objc2::rc::autoreleasepool(|_| seconds(unsafe { self.0.duration() }))
    }

    fn tracks(&self, video: bool) -> Option<Retained<NSArray<AVAssetTrack>>> {
        // SAFETY: constantes inmutables del framework.
        let media = unsafe { if video { AVMediaTypeVideo } else { AVMediaTypeAudio } }?;
        #[allow(deprecated)] // La variante asíncrona no aporta nada en un hilo propio.
        // SAFETY: recurso y tipo de medio válidos.
        let tracks = unsafe { self.0.tracksWithMediaType(media) };
        Some(tracks)
    }

    pub fn has_audio(&self) -> bool {
        objc2::rc::autoreleasepool(|_| self.tracks(false).is_some_and(|t| t.count() > 0))
    }

    /// Tamaño mostrado y giro de la primera pista de vídeo.
    pub fn geometry(&self) -> Option<VideoGeometry> {
        objc2::rc::autoreleasepool(|_| {
            let track = self.tracks(true)?.firstObject()?;
            // SAFETY: pista válida; sólo lee.
            let (size, t) = unsafe { (track.naturalSize(), track.preferredTransform()) };
            Some(geometry_from((size.width, size.height), [t.a, t.b, t.c, t.d, t.tx, t.ty]))
        })
    }

    /// Lector desde `start` (posición en el archivo), con imagen sólo si
    /// `with_video` y con el audio en PCM float32 intercalado a `audio_rate`
    /// con `channels` canales. El error explica por qué no se pudo abrir.
    pub fn reader(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<VideoReader, MediaError> {
        self.read(start, with_video, audio_rate, channels).map_err(MediaError::Open)
    }

    fn read(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<VideoReader, String> {
        if !(8_000..=384_000).contains(&audio_rate) || !(1..=32).contains(&channels) {
            return Err("Formato PCM fuera de rango".into());
        }
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: objetos de AVFoundation válidos y recién creados; las claves de
            // los ajustes son las documentadas.
            unsafe {
                let asset: &AVAsset = &self.0;
                let reader = AVAssetReader::assetReaderWithAsset_error(asset)
                    .map_err(|e| format!("AVAssetReader: {}", e.localizedDescription()))?;
                if !start.is_zero() {
                    let micros = i64::try_from(start.as_micros()).map_err(|_| String::from("Posición fuera de rango"))?;
                    let start = CMTime { value: micros, timescale: 1_000_000, flags: CMTimeFlags::Valid, epoch: 0 };
                    reader.setTimeRange(CMTimeRange { start, duration: kCMTimePositiveInfinity });
                }
                let video_tracks = self.tracks(true).ok_or("Sin tipo de medio de vídeo")?;
                let audio_tracks = self.tracks(false).ok_or("Sin tipo de medio de audio")?;

                let video = video_tracks.firstObject().filter(|_| with_video).map(|track| -> Retained<AVAssetReaderOutput> {
                    let surface = NSDictionary::<NSString, AnyObject>::new();
                    let settings = |format: u32| {
                        nsdict(&[
                            (ns(kCVPixelBufferPixelFormatTypeKey), &NSNumber::new_u32(format)),
                            (ns(kCVPixelBufferIOSurfacePropertiesKey), &surface),
                            (ns(kCVPixelBufferMetalCompatibilityKey), &NSNumber::new_bool(true)),
                        ])
                    };
                    let t = track.preferredTransform();
                    let rotated = (t.a, t.b, t.c, t.d) != (1.0, 0.0, 0.0, 1.0);
                    // `setVideoComposition` lanza una excepción (y la app se cierra) si
                    // la composición no tiene tamaño finito o duración de frame positiva,
                    // como en un archivo dañado: entonces se lee la pista sin girar.
                    #[allow(deprecated)]
                    let composition = rotated
                        .then(|| AVVideoComposition::videoCompositionWithPropertiesOfAsset(asset))
                        .filter(|c| {
                            let (size, frame) = (c.renderSize(), c.frameDuration());
                            size.width.is_finite()
                                && size.height.is_finite()
                                && (1.0..=16384.0).contains(&size.width)
                                && (1.0..=16384.0).contains(&size.height)
                                && frame.flags.contains(CMTimeFlags::Valid)
                                && frame.value > 0
                                && frame.timescale > 0
                        });
                    if let Some(composition) = composition {
                        // Vídeo girado (móvil en vertical): la composición aplica la
                        // orientación. Sale en BGRA, el formato que admite sin sorpresas.
                        let output = AVAssetReaderVideoCompositionOutput::assetReaderVideoCompositionOutputWithVideoTracks_videoSettings(
                            &video_tracks,
                            Some(&settings(PixelFormat::Bgra8.to_cv())),
                        );
                        output.setVideoComposition(Some(&composition));
                        output.setAlwaysCopiesSampleData(false);
                        Retained::into_super(output)
                    } else {
                        // NV12 directo del decodificador: el compositor lo lee sin conversiones.
                        let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                            &track,
                            Some(&settings(PixelFormat::Nv12Video.to_cv())),
                        );
                        output.setAlwaysCopiesSampleData(false);
                        Retained::into_super(output)
                    }
                });
                let audio = (audio_tracks.count() > 0).then(|| -> Retained<AVAssetReaderOutput> {
                    let output = AVAssetReaderAudioMixOutput::assetReaderAudioMixOutputWithAudioTracks_audioSettings(
                        &audio_tracks,
                        Some(&pcm_settings(audio_rate, channels)),
                    );
                    output.setAlwaysCopiesSampleData(false);
                    Retained::into_super(output)
                });
                if video.is_none() && audio.is_none() {
                    return Err("El archivo no tiene pistas de vídeo ni de audio".into());
                }
                for output in video.iter().chain(audio.iter()) {
                    if !reader.canAddOutput(output) {
                        return Err(format!("AVAssetReader no admite la salida de {}", output.mediaType()));
                    }
                    reader.addOutput(output);
                }
                if !reader.startReading() {
                    let error = reader.error().map(|e| e.localizedDescription().to_string()).unwrap_or_default();
                    return Err(format!("No se pudo leer el vídeo: {error}"));
                }
                Ok(VideoReader { reader, video, audio })
            }
        })
    }
}

/// Una pasada de lectura por el archivo.
pub struct VideoReader {
    reader: Retained<AVAssetReader>,
    video: Option<Retained<AVAssetReaderOutput>>,
    audio: Option<Retained<AVAssetReaderOutput>>,
}

/// Un bloque de audio leído del archivo.
pub struct AudioChunk(Retained<CMSampleBuffer>);

impl AudioChunk {
    /// Hora de presentación.
    pub fn pts(&self) -> Duration {
        pts(&self.0)
    }

    /// Número de fotogramas de audio del bloque.
    pub fn frames(&self) -> usize {
        self.0.sample_count()
    }

    /// PCM float32 intercalado, en `into` (se reutiliza su memoria).
    pub fn copy_into(&self, into: &mut Vec<f32>) {
        self.0.copy_f32(into);
    }
}

fn next(reader: &AVAssetReader, output: &Option<Retained<AVAssetReaderOutput>>) -> Option<Retained<CMSampleBuffer>> {
    // SAFETY: `copyNextSampleBuffer` lanza NSInternalInconsistencyException si el
    // lector ya se canceló o falló; se comprueba antes que sigue en `Reading`.
    unsafe {
        if reader.status() != AVAssetReaderStatus::Reading {
            return None;
        }
        output.as_ref()?.copyNextSampleBuffer()
    }
}

impl VideoReader {
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    /// Siguiente fotograma con su hora de presentación (`None` al acabar o sin
    /// vídeo). La imagen es `None` si la muestra no la trae.
    pub fn next_video(&self) -> Option<(Option<PixelBuffer>, Duration)> {
        let sample = next(&self.reader, &self.video)?;
        Some((sample.image(), pts(&sample)))
    }

    /// Siguiente bloque de audio (`None` al acabar o sin audio).
    pub fn next_audio(&self) -> Option<AudioChunk> {
        next(&self.reader, &self.audio).map(AudioChunk)
    }

    /// Termina la pasada: cancela la lectura si sigue en curso y devuelve el
    /// error si falló.
    pub fn finish(&self) -> Option<String> {
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: lector válido.
            let status = unsafe { self.reader.status() };
            if status == AVAssetReaderStatus::Failed {
                // SAFETY: lector válido.
                let error = unsafe { self.reader.error() };
                return Some(error.map(|e| e.localizedDescription().to_string()).unwrap_or_default());
            }
            if status == AVAssetReaderStatus::Reading {
                // SAFETY: lector válido.
                unsafe { self.reader.cancelReading() };
            }
            None
        })
    }
}

/// Segundos de presentación de una muestra (0 si no lo trae o está dañado).
fn pts(sample: &CMSampleBuffer) -> Duration {
    let secs = seconds(sample.pts());
    let valid = secs.is_finite() && (0.0..MAX_DURATION_SECS).contains(&secs);
    Duration::from_secs_f64(if valid { secs } else { 0.0 })
}

/// Tamaño mostrado y giro a partir del tamaño natural de la pista y de su
/// transformación `[a, b, c, d, tx, ty]`.
fn geometry_from(size: (f64, f64), transform: [f64; 6]) -> VideoGeometry {
    let [a, b, c, _, ..] = transform;
    // Vídeos grabados en vertical: la transformación gira 90°.
    let rotated = b.abs() > 0.5 && c.abs() > 0.5;
    let (width, height) = if rotated { (size.1, size.0) } else { size };
    let degrees = b.atan2(a).to_degrees().round() as i32;
    VideoGeometry { width, height, rotation_degrees: degrees.rem_euclid(360) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo(transform: [f64; 6]) -> VideoGeometry {
        geometry_from((1920.0, 1080.0), transform)
    }

    #[test]
    fn upright_keeps_size() {
        let g = geo([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        assert_eq!((g.width, g.height, g.rotation_degrees), (1920.0, 1080.0, 0));
    }

    #[test]
    fn quarter_turns_swap_size() {
        let g = geo([0.0, 1.0, -1.0, 0.0, 1080.0, 0.0]);
        assert_eq!((g.width, g.height, g.rotation_degrees), (1080.0, 1920.0, 90));
        let g = geo([0.0, -1.0, 1.0, 0.0, 0.0, 1920.0]);
        assert_eq!((g.width, g.height, g.rotation_degrees), (1080.0, 1920.0, 270));
    }

    #[test]
    fn half_turn_keeps_size() {
        let g = geo([-1.0, 0.0, 0.0, -1.0, 1920.0, 1080.0]);
        assert_eq!((g.width, g.height, g.rotation_degrees), (1920.0, 1080.0, 180));
    }

    #[test]
    fn bad_path_opens_and_fails_at_reader() {
        let file = VideoFile::open("/nonexistent/clip.mp4").unwrap();
        assert!(file.reader(Duration::ZERO, true, 48_000, 2).is_err());
        assert!(file.geometry().is_none());
    }
}
