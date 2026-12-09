//! Codificación de vídeo (VideoToolbox) y de audio (AAC) detrás de una API
//! neutral: ninguna clave ni tipo de CoreMedia sale de este módulo.

use crate::macos::cf::{as_cfdict, dict, set_bool};
use crate::macos::cm::SampleBufferExt;
use crate::macos::consts::*;
use crate::macos::frame::PixelBuffer;
use crate::macos::vt::CompressionSession;
use bytes::Bytes;
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFType};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC};

pub use crate::macos::aac::AacEncoder;
pub use crate::types::{
    Codec, EncodeError, EncodedFrame, H264Profile, HardwarePreference, RateControl, VideoSessionConfig,
};

/// `kVTInvalidSessionErr`.
const INVALID_SESSION: i32 = -12903;
/// `kVTVideoEncoderMalfunctionErr`.
const ENCODER_MALFUNCTION: i32 = -12911;

fn error_from_status(status: i32) -> EncodeError {
    match status {
        INVALID_SESSION => EncodeError::SessionInvalid,
        ENCODER_MALFUNCTION => EncodeError::Malfunction,
        other => EncodeError::Os(other),
    }
}

fn check(status: i32) -> Result<(), EncodeError> {
    if status == 0 { Ok(()) } else { Err(error_from_status(status)) }
}

/// Sesión de codificación de vídeo. Al soltarla se drenan los frames pendientes
/// (salvo que esté invalidada o colgada).
pub struct VideoSession {
    session: CompressionSession,
    /// La sesión acepta `ConstantBitRate` (si no, va por bitrate medio con límites).
    cbr: bool,
    rate_control: RateControl,
    real_time: bool,
    fps: i32,
}

/// Bitrate medio con un límite duro por ventana de 1 s.
fn set_average(s: &CompressionSession, bps: i32, rate_control: RateControl, real_time: bool) -> bool {
    let ok = s.set(kVTCompressionPropertyKey_AverageBitRate(), &CFNumber::new_i32(bps)) == 0;
    let factor = match (rate_control, real_time) {
        (RateControl::Cbr, _) => 1.15,
        (RateControl::Abr, true) => 1.5,
        (RateControl::Abr, false) => 2.0,
    };
    let bytes = CFNumber::new_i64(((bps as f64 * factor / 8.0).max(1.0)) as i64);
    let secs = CFNumber::new_f64(1.0);
    let limits = CFArray::<CFType>::from_objects(&[&**bytes, &**secs]);
    s.set(kVTCompressionPropertyKey_DataRateLimits(), &limits);
    ok
}

fn bits_per_second(kbps: u32) -> i32 {
    (u64::from(kbps.clamp(100, 500_000)) * 1000).min(i32::MAX as u64) as i32
}

impl VideoSession {
    /// Crea y configura la sesión. `on_output` se llama (en un hilo del sistema)
    /// con cada muestra codificada o con el error si un frame falla.
    pub fn new(
        cfg: &VideoSessionConfig,
        on_output: impl Fn(Result<EncodedFrame, EncodeError>) + Send + Sync + 'static,
    ) -> Result<Self, EncodeError> {
        let hevc = cfg.codec == Codec::Hevc;
        let codec = if hevc { kCMVideoCodecType_HEVC } else { kCMVideoCodecType_H264 };
        let spec = dict();
        match cfg.hardware {
            HardwarePreference::Require => {
                set_bool(&spec, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder(), true);
                set_bool(&spec, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder(), true);
            }
            HardwarePreference::Software => {
                set_bool(&spec, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder(), false);
            }
        }
        let session = CompressionSession::new(
            cfg.width as i32,
            cfg.height as i32,
            codec,
            Some(as_cfdict(&spec)),
            // Los frames salen del pool del compositor con este tamaño y formato.
            Some((cfg.input_size.0, cfg.input_size.1, cfg.input_format)),
            move |sample| match sample {
                Ok(sample) => on_output(Ok(encoded_frame(sample, hevc))),
                Err(status) => on_output(Err(error_from_status(status))),
            },
        )
        .map_err(error_from_status)?;
        let s = &session;
        let bps = bits_per_second(cfg.bitrate_kbps);
        let fps = cfg.fps.clamp(1, 1000) as i32;
        s.set(kVTCompressionPropertyKey_RealTime(), CFBoolean::new(cfg.real_time));
        // Evita que VideoToolbox sacrifique nitidez por velocidad o ahorro de energía.
        s.set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality(), CFBoolean::new(false));
        s.set(kVTCompressionPropertyKey_MaximizePowerEfficiency(), CFBoolean::new(false));
        s.set(kVTCompressionPropertyKey_AllowFrameReordering(), CFBoolean::new(false));
        let profile = if hevc {
            kVTProfileLevel_HEVC_Main_AutoLevel()
        } else {
            match cfg.h264_profile {
                H264Profile::Baseline => kVTProfileLevel_H264_Baseline_AutoLevel(),
                H264Profile::Main => kVTProfileLevel_H264_Main_AutoLevel(),
                H264Profile::High => kVTProfileLevel_H264_High_AutoLevel(),
            }
        };
        s.set(kVTCompressionPropertyKey_ProfileLevel(), profile);
        if !hevc && cfg.h264_profile != H264Profile::Baseline {
            s.set(kVTCompressionPropertyKey_H264EntropyMode(), kVTH264EntropyMode_CABAC());
        }
        s.set(kVTCompressionPropertyKey_ExpectedFrameRate(), &CFNumber::new_i32(fps));
        // Los keyframes los pide la app en ticks del lienzo.
        // VideoToolbox sólo pone uno si pasa un segundo más sin ninguno (p. ej. si
        // el lienzo deja de componer un rato): con su propia cuenta, cada calidad
        // lo pondría en un frame distinto o repetiría el nuestro un frame antes.
        let key_sec = cfg.keyframe_interval_secs.clamp(1, 10) as i32 + 1;
        s.set(kVTCompressionPropertyKey_MaxKeyFrameInterval(), &CFNumber::new_i32(fps * key_sec));
        s.set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration(), &CFNumber::new_f64(key_sec as f64));
        s.set(kVTCompressionPropertyKey_ColorPrimaries(), kCVImageBufferColorPrimaries_ITU_R_709_2());
        // Coincide con los buffers del compositor (sRGB) para que VideoToolbox no
        // aplique una conversión de transferencia y QuickTime conserve el contraste original.
        s.set(kVTCompressionPropertyKey_TransferFunction(), kCVImageBufferTransferFunction_sRGB());
        s.set(kVTCompressionPropertyKey_YCbCrMatrix(), kCVImageBufferYCbCrMatrix_ITU_R_709_2());

        let quality_ok = cfg.quality.is_some_and(|q| {
            s.set(kVTCompressionPropertyKey_Quality(), &CFNumber::new_f32(q.clamp(0.1, 1.0))) == 0
        });
        let cbr = !quality_ok
            && cfg.rate_control == RateControl::Cbr
            && s.set(kVTCompressionPropertyKey_ConstantBitRate(), &CFNumber::new_i32(bps)) == 0;
        if !quality_ok && !cbr {
            set_average(s, bps, cfg.rate_control, cfg.real_time);
        }
        s.prepare();
        Ok(Self { session, cbr, rate_control: cfg.rate_control, real_time: cfg.real_time, fps })
    }

    /// Lo que el sistema dice que usa de verdad la sesión (`None`: no lo informa).
    pub fn is_hardware(&self) -> Option<bool> {
        let value = self.session.get(kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder())?;
        value.downcast_ref::<CFBoolean>().map(|b| b.as_bool())
    }

    /// Cambia el bitrate sin reiniciar la sesión.
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let bps = bits_per_second(kbps);
        if self.cbr {
            self.session.set(kVTCompressionPropertyKey_ConstantBitRate(), &CFNumber::new_i32(bps)) == 0
        } else {
            set_average(&self.session, bps, self.rate_control, self.real_time)
        }
    }

    /// Envía un frame; su resultado llega a `on_output`.
    pub fn encode(
        &self,
        frame: &PixelBuffer,
        pts_ms: u64,
        duration_ms: u64,
        force_keyframe: bool,
    ) -> Result<(), EncodeError> {
        let pts = CMTime { value: pts_ms as i64, timescale: 1000, flags: CMTimeFlags::Valid, epoch: 0 };
        let duration = CMTime { value: duration_ms as i64, timescale: 1000, flags: CMTimeFlags::Valid, epoch: 0 };
        let props = force_keyframe.then(|| {
            let d = dict();
            set_bool(&d, kVTEncodeFrameOptionKey_ForceKeyFrame(), true);
            d
        });
        check(self.session.encode(&frame.0, pts, duration, props.as_ref().map(as_cfdict)))
    }

    /// El primer envío puede inicializar el Media Engine incluso después de
    /// preparar la sesión: se hace antes de usarla. Su salida no llega a
    /// `on_output` y no consume el primer keyframe.
    pub fn warm_up(&self, frame: &PixelBuffer) -> Result<(), EncodeError> {
        // Precede a cualquier PTS real.
        let pts = CMTime { value: -1, timescale: self.fps, flags: CMTimeFlags::Valid, epoch: 0 };
        let duration = CMTime { value: 1, ..pts };
        check(self.session.warm_up(&frame.0, pts, duration))
    }

    /// Espera a que terminen todos los frames pendientes.
    pub fn flush(&self) {
        let all = CMTime { value: 0, timescale: 0, flags: CMTimeFlags(0), epoch: 0 };
        self.session.complete(all);
    }

    /// Invalida la sesión sin esperar a los frames pendientes (como cuando el
    /// codificador por hardware se cuelga o el sistema la pierde).
    pub fn invalidate(&self) {
        self.session.invalidate();
    }
}

/// La muestra de VideoToolbox como `EncodedFrame`.
fn encoded_frame(sample: &CMSampleBuffer, hevc: bool) -> EncodedFrame {
    let len = sample.data_len();
    let pts_ms = time_ms(sample.pts());
    let dts = sample.dts();
    let dts_ms = dts.flags.contains(CMTimeFlags::Valid).then(|| time_ms(dts));
    let keyframe = sample.is_keyframe();
    let config = if keyframe {
        sample.format_atom(if hevc { "hvcC" } else { "avcC" }).map(Bytes::from)
    } else {
        None
    };
    let mut data = Vec::new();
    if len > 0 && !sample.append_data(&mut data, len) {
        data.clear();
    }
    EncodedFrame { data: data.into(), keyframe, pts_ms, dts_ms, config }
}

fn time_ms(t: CMTime) -> i64 {
    if t.timescale <= 0 {
        return 0;
    }
    (t.value as i128 * 1000 / t.timescale as i128) as i64
}
