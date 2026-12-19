#[cfg(target_os = "macos")]\n//! Fuente de vÃ­deo: decodifica un archivo con AVAssetReader (VideoToolbox por
//! hardware) en su propio hilo y publica cada fotograma a su hora. El audio
//! entra en el mezclador como una entrada mÃ¡s, al mismo reloj que la imagen.

use super::audio::{AudioInput, BLOCK_FRAMES, SAMPLE_RATE};
use super::capture::FrameSlot;
use objc2::rc::autoreleasepool;
use objc2_core_media::CMSampleBuffer;
use platform::av::{Asset, Reader};
use platform::cm::{SampleBufferExt, seconds};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Margen de decodificaciÃ³n. Ambas pistas conservan su hora de presentaciÃ³n.
const VIDEO_LEAD: Duration = Duration::from_millis(45);
const AUDIO_LEAD: Duration = Duration::from_millis(110);
/// Margen de audio entregado por debajo del cual se vuelve a rellenar.
const AUDIO_REFILL: Duration = Duration::from_millis(80);
/// Espera mÃ¡xima entre vueltas del bucle (para atender a la cancelaciÃ³n).
const MAX_WAIT: Duration = Duration::from_millis(20);
/// MÃ¡s que esto (unos 115 dÃ­as) sÃ³lo lo declara un archivo daÃ±ado.
const MAX_DURATION_SECS: f64 = 1.0e7;
const CHANNELS: usize = 2;

/// Ajustes que cambian sin reiniciar la reproducciÃ³n.
pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
}

impl Default for VideoControl {
    fn default() -> Self {
        Self { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(true) }
    }
}

/// Reproduce mientras existe; al soltarlo se detiene.
pub struct VideoPlayer {
    cancelled: Arc<AtomicBool>,
    control: Arc<VideoControl>,
}

impl VideoPlayer {
    /// `active`: si alguien usa los frames. Mientras no (ventana oculta y sin
    /// emisiÃ³n ni grabaciÃ³n) el reloj y el audio siguen, pero no se decodifica la
    /// imagen; al volver, se retoma en el punto en que va la reproducciÃ³n.
    pub fn start(path: &str, slot: Arc<FrameSlot>, control: Arc<VideoControl>, active: Arc<AtomicBool>, fps: u32) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (path, stop, ctl) = (path.to_string(), cancelled.clone(), control.clone());
        let spawned = std::thread::Builder::new()
            .name("midulive-video".into())
            .spawn(move || {
                platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
                play(&path, &slot, &ctl, &stop, &active, fps)
            });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de vÃ­deo: {e}");
        }
        Self { cancelled, control }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.control.audio.clear();
    }
}

/// Una pasada por el archivo (cada vuelta del bucle crea un lector nuevo).
type Pass = Reader;

/// CÃ³mo acabÃ³ (un tramo de) una pasada.
enum PassEnd {
    /// LlegÃ³ al final del archivo. `produced`: saliÃ³ imagen o audio.
    Finished { produced: bool },
    /// CambiÃ³ si se usan los frames: la pasada sigue en `at` (posiciÃ³n en el
    /// archivo) con o sin imagen. `audio_at`: hasta dÃ³nde ya se entregÃ³ el audio.
    Switch { at: Duration, audio_at: Duration },
}

fn play(path: &str, slot: &FrameSlot, control: &VideoControl, cancelled: &AtomicBool, active: &AtomicBool, fps: u32) {
    if path.is_empty() {
        return;
    }
    // Un disco externo que aÃºn no se ha montado (o iCloud descargando el
    // archivo) no deja la fuente vacÃ­a para siempre: se espera a que aparezca.
    let mut warned = false;
    while !std::path::Path::new(path).is_file() {
        if !warned {
            warned = true;
            log::warn!("VÃ­deo no encontrado: {path}; se esperarÃ¡ a que aparezca");
        }
        if !super::sys::sleep_unless(cancelled, Duration::from_secs(2)) {
            return;
        }
    }
    let asset = Asset::open(path);
    let duration = asset.duration_secs();
    // Una duraciÃ³n absurda (archivo daÃ±ado) desbordarÃ­a `origin + duration`: se
    // trata como desconocida.
    let known = duration.is_finite() && duration > 0.0 && duration < MAX_DURATION_SECS;
    let duration = Duration::from_secs_f64(if known { duration } else { 0.0 });
    // Con duraciÃ³n desconocida no se puede retomar a mitad: siempre con imagen,
    // y la pasada no se corta aunque nadie use los frames.
    let has_audio = asset.has_audio();
    let mut origin = super::sys::video_ticks(Instant::now(), fps).2;
    let mut failures = 0;
    // DÃ³nde sigue la pasada en curso tras un cambio (posiciÃ³n y audio entregado).
    let mut resume: Option<(Duration, Duration)> = None;
    while !cancelled.load(Ordering::Relaxed) {
        if let Some(ahead) = origin.checked_duration_since(Instant::now())
            && ahead > VIDEO_LEAD
        {
            std::thread::sleep((ahead - VIDEO_LEAD).min(MAX_WAIT));
            continue;
        }
        // Se obtiene el primer frame para el tamaÃ±o nativo y se conserva
        // el Ãºltimo en vÃ­deos sin bucle. Al ocultarse sÃ³lo cambia la pista
        // de imagen: el reloj y el cursor del audio siguen avanzando.
        let needs_image = || duration.is_zero() || (active.load(Ordering::Relaxed)
            && (slot.generation() == 0 || slot.video_users.load(Ordering::Relaxed) > 0
                || (!control.looping.load(Ordering::Relaxed)
                    && duration.saturating_sub(origin.elapsed()) <= Duration::from_millis(300))));
        let with_video = needs_image();
        let (start, audio_from) = resume.take().unwrap_or_default();
        let end = if !start.is_zero() && start >= duration {
            PassEnd::Finished { produced: true }
        } else if !with_video && !has_audio {
            wait_inactive(origin, duration, &needs_image, cancelled)
        } else {
            autoreleasepool(|_| match open(&asset, start, with_video) {
                Some(pass) => run_pass(&pass, origin, audio_from, slot, control, cancelled, &needs_image, with_video),
                None => PassEnd::Finished { produced: false },
            })
        };
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        match end {
            PassEnd::Switch { at, audio_at } => {
                let now = if needs_image() { "se retoma" } else { "deja de decodificarse" };
                log::info!("VÃ­deo: la imagen {now} en {:.2} s", at.as_secs_f64());
                resume = Some((at, audio_at));
                continue;
            }
            // Retomada a mitad, puede no quedar nada que leer: no es un fallo.
            PassEnd::Finished { produced: false } if start.is_zero() => {
                // Un archivo que no se puede leer ahora (disco externo dormido, iCloud
                // descargÃ¡ndolo) puede volver: se reintenta cada vez mÃ¡s espaciado
                // (hasta 30 s) en vez de dejar la fuente congelada para siempre.
                failures += 1;
                if failures == 3 {
                    log::warn!("No se pudo reproducir el vÃ­deo {path}; se seguirÃ¡ reintentando");
                }
                if failures >= 3 {
                    let wait = Duration::from_secs((1u64 << (failures - 3).min(5)).min(30));
                    if !super::sys::sleep_unless(cancelled, wait) {
                        return;
                    }
                    origin = super::sys::video_ticks(Instant::now(), fps).2;
                    continue;
                }
            }
            PassEnd::Finished { produced: true } if failures >= 3 => {
                log::info!("VÃ­deo {path}: reproducciÃ³n recuperada");
                failures = 0;
            }
            PassEnd::Finished { .. } => failures = 0,
        }
        // Sin bucle: se queda el Ãºltimo fotograma hasta que se active o se quite la fuente.
        let paused = !control.looping.load(Ordering::Relaxed);
        while !control.looping.load(Ordering::Relaxed) {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // La vuelta empieza justo donde acaba la anterior; si ya vamos tarde, desde ahora.
        let next = origin + duration;
        let now = Instant::now();
        origin = if paused || duration.is_zero() || now.saturating_duration_since(next) > Duration::from_millis(250) {
            super::sys::video_ticks(now, fps).2
        } else {
            next
        };
    }
}

/// Sin imagen que decodificar ni audio: sÃ³lo corre el reloj hasta el final de
/// la pasada o hasta que vuelvan a usarse los frames.
fn wait_inactive(origin: Instant, duration: Duration, needs_image: &impl Fn() -> bool, cancelled: &AtomicBool) -> PassEnd {
    while !cancelled.load(Ordering::Relaxed) {
        let elapsed = origin.elapsed();
        if needs_image() {
            return PassEnd::Switch { at: elapsed, audio_at: elapsed };
        }
        if elapsed >= duration {
            break;
        }
        std::thread::sleep(MAX_WAIT);
    }
    PassEnd::Finished { produced: true }
}

/// Lector desde `start` (posiciÃ³n en el archivo), con imagen sÃ³lo si `with_video`.
fn open(asset: &Asset, start: Duration, with_video: bool) -> Option<Pass> {
    // PCM float32 intercalado a 48 kHz estÃ©reo: el formato del mezclador.
    match asset.reader(start, with_video, SAMPLE_RATE, CHANNELS as u32) {
        Ok(pass) => Some(pass),
        Err(error) => {
            log::warn!("{error}");
            None
        }
    }
}

/// Segundos de presentaciÃ³n de una muestra (0 si no lo trae o estÃ¡ daÃ±ado).
fn pts(sample: &CMSampleBuffer) -> Duration {
    let secs = seconds(sample.pts());
    let valid = secs.is_finite() && (0.0..MAX_DURATION_SECS).contains(&secs);
    Duration::from_secs_f64(if valid { secs } else { 0.0 })
}

/// PCM float32 intercalado de una muestra de audio, en `data` (se reutiliza
/// su memoria de una muestra a la siguiente).
fn pcm_into(sample: &CMSampleBuffer, data: &mut Vec<f32>) {
    sample.copy_f32(data);
}

/// Reproduce (lo que queda de) una pasada con el reloj empezando en `origin`.
/// El audio anterior a `audio_from` ya se entregÃ³ y se salta. Si cambia si se
/// usan los frames (`active` distinto de `with_video`), se para para seguir en
/// otro lector (ver `PassEnd::Switch`).
#[allow(clippy::too_many_arguments)]
fn run_pass(
    pass: &Pass,
    origin: Instant,
    audio_from: Duration,
    slot: &FrameSlot,
    control: &VideoControl,
    cancelled: &AtomicBool,
    needs_image: &impl Fn() -> bool,
    with_video: bool,
) -> PassEnd {
    let mut next_frame = pass.next_video();
    let mut audio: Vec<f32> = Vec::new();
    let mut audio_pos = 0usize; // muestras (no fotogramas) ya entregadas de `audio`
    let mut audio_at = audio_from; // instante del primer fotograma pendiente de `audio`
    let mut audio_done = !pass.has_audio();
    let mut produced = false;
    let frame_secs = 1.0 / SAMPLE_RATE as f64;
    while !cancelled.load(Ordering::Relaxed) {
        if needs_image() != with_video {
            let at = origin.elapsed();
            return PassEnd::Switch { at, audio_at: audio_at.max(at) };
        }
        // Un pool por vuelta: lo que AVFoundation autolibera al leer muestras se
        // suelta enseguida y no se acumula durante toda la pasada (vÃ­deos largos).
        let Some(wake) = autoreleasepool(|_| {
            let elapsed = origin.elapsed();
            // Audio: se entrega lo que cae antes de `elapsed + AUDIO_LEAD`.
            let horizon = elapsed + AUDIO_LEAD;
            while !audio_done {
                if audio_pos >= audio.len() {
                    match pass.next_audio() {
                        Some(sample) => {
                            audio_at = pts(&sample);
                            let keep_from = elapsed.saturating_sub(Duration::from_secs_f64(BLOCK_FRAMES as f64 * frame_secs))
                                .max(audio_from);
                            let length = (sample.sample_count() as f64 * frame_secs).min(MAX_DURATION_SECS);
                            if audio_at.saturating_add(Duration::from_secs_f64(length)) <= keep_from {
                                continue;
                            }
                            pcm_into(&sample, &mut audio);
                            audio_pos = 0;
                            if audio_at < keep_from {
                                let frames = ((keep_from - audio_at).as_secs_f64() / frame_secs) as usize;
                                audio_pos = (frames * CHANNELS).min(audio.len()) & !1;
                                audio_at += Duration::from_secs_f64((audio_pos / CHANNELS) as f64 * frame_secs);
                            }
                            continue;
                        }
                        None => {
                            audio_done = true;
                            break;
                        }
                    }
                }
                if audio_at >= horizon {
                    break;
                }
                let frames_due = ((horizon - audio_at).as_secs_f64() / frame_secs).ceil() as usize;
                let take = (frames_due * CHANNELS).min(audio.len() - audio_pos) & !1;
                if take == 0 {
                    break;
                }
                control.audio.push_interleaved(&audio[audio_pos..audio_pos + take], CHANNELS, origin.checked_add(audio_at));
                audio_pos += take;
                audio_at = audio_at.saturating_add(Duration::from_secs_f64((take / CHANNELS) as f64 * frame_secs));
                produced = true;
            }
            // Si el lector se atasca, sirve primero el PCM y salta imÃ¡genes ya
            // sustituidas. Acota el trabajo de vÃ­deo entre dos entregas de audio.
            let video_budget = Instant::now() + Duration::from_millis(5);
            while let Some(sample) = next_frame.take() {
                let time = pts(&sample);
                let elapsed = origin.elapsed();
                if time > elapsed + VIDEO_LEAD {
                    next_frame = Some(sample);
                    break;
                }
                next_frame = pass.next_video();
                if next_frame.as_ref().is_none_or(|next| pts(next) > origin.elapsed())
                    && let Some(image) = sample.image()
                    && let Some(when) = origin.checked_add(time)
                {
                    slot.schedule(when, image);
                    produced = true;
                }
                if Instant::now() >= video_budget {
                    break;
                }
            }
            if next_frame.is_none() && audio_done {
                return None;
            }
            // Duerme hasta lo siguiente que toque (fotograma o bloque de audio).
            let mut wake = MAX_WAIT;
            if let Some(sample) = &next_frame {
                wake = wake.min(pts(sample).saturating_sub(elapsed + VIDEO_LEAD));
            }
            if !audio_done {
                // Se rellena cuando el audio entregado baja de `AUDIO_REFILL` por
                // delante (se entrega hasta `AUDIO_LEAD`): unos 30 ms de sueÃ±o en
                // vez de despertar cada 10 ms con el mismo margen de seguridad.
                wake = wake.min(audio_at.saturating_sub(origin.elapsed() + AUDIO_REFILL));
            }
            Some(wake)
        }) else {
            break;
        };
        std::thread::sleep(wake.max(Duration::from_millis(1)));
    }
    if let Some(error) = pass.finish() {
        log::warn!("Error leyendo el vÃ­deo: {error}");
    }
    PassEnd::Finished { produced }
}
