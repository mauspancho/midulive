# Port a Windows, fase 0: capa de plataforma neutral — Plan de implementación

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Que el crate de la app (`midulive`) deje de depender de macOS y compile para Windows con un backend vacío, sin cambiar nada de lo que hace hoy en macOS.

**Architecture:** `crates/platform` pasa a ser la única frontera con el sistema. Expone una API neutral (tipos y funciones sin `objc2`, `CF*`, `CM*`, `MTL*`) y la implementa con módulos elegidos en compilación: `macos/` (el código actual, movido) y `stub/` (para cualquier otro sistema: devuelve `None`/`Err(Unsupported)`). No hay `dyn Trait` para elegir backend: se resuelve con `#[cfg(target_os = …)]`, como ya hace GPUI. Los dos backends exponen exactamente las mismas rutas y firmas, y el CI compila ambos (macOS con tests, Windows con `cargo check`), así que una divergencia rompe el build. La fase 1 añadirá `windows/` sustituyendo a `stub/` en ese sistema.

**Tech Stack:** Rust 2024, `objc2` 0.6 (sólo en `crates/platform/src/macos`), GPUI (`vendor/gpui-pre`), GitHub Actions (`macos-latest`, `windows-latest`).

**Spec:** [issue #1](https://github.com/midudev/midulive/issues/1) y el análisis previo: el FFI de macOS vive en `crates/platform` (~3.800 líneas), pero el motor también lo usa directamente: `compositor.rs` (Metal, 164 referencias), `devices.rs`, `core.rs`, `video_encoder.rs`, `chat_feed.rs`, `twitch_alerts.rs`, `browser.rs`, `media.rs`, `segment.rs`, `gpu.rs`, `main.rs`, `i18n.rs`, `obs_import.rs`, `enhanced.rs`, `logging.rs`, `ui/main_view.rs`, `twitch/chat.rs` y `recorder.rs` (`rustix`).

## Global Constraints

- Sin cambios de comportamiento en macOS: los 202 tests de `cargo test --locked` siguen pasando, y las capturas de la referencia (Task 0) salen idénticas byte a byte.
- `src/main.rs` mantiene `#![forbid(unsafe_code)]`; todo `unsafe` nuevo va en `crates/platform` con su comentario `SAFETY` (`cargo clippy -p midulive-platform -- -W clippy::undocumented_unsafe_blocks` sin avisos).
- Al terminar, `src/` no contiene `objc2`, `dispatch2`, `rustix`, `CVPixelBuffer`, `CMSampleBuffer`, `IOSurface`, `MTL` ni `kCVPixelFormatType` (lo comprueba el CI, Task 11).
- Las dependencias `objc2*`, `block2`, `dispatch2` pasan a `[target.'cfg(target_os = "macos")'.dependencies]`, tanto en `Cargo.toml` como en `crates/platform/Cargo.toml`.
- El backend `stub` nunca hace `panic!`/`unimplemented!`: devuelve `None`, una lista vacía o `Err(platform::Unsupported)`. La app arrancada en Windows con el stub debe abrir la ventana y no capturar nada.
- Textos visibles con `tr("…", "…")` como el resto de la app. Comentarios en español, como el código existente.
- Commits con Conventional Commits (`refactor(platform): …`), un commit por tarea. Rama `chore/windows-fase0` desde `main`.
- No se borra ni se reescribe lógica del motor: se mueve. Si un movimiento obliga a cambiar un algoritmo, se para y se consulta.

## Review Focus

1. **Liberación de buffers fuera de cerrojos.** `FrameSlot::publish` suelta el frame anterior fuera del mutex porque liberar una IOSurface es una llamada al kernel. Si el nuevo `PixelBuffer` neutral añade un `Drop` o un envoltorio con un cerrojo, la captura puede atascarse en emisiones largas. Test en Task 3: `pixel_buffer_drop_does_not_take_slot_lock`.
2. **Callbacks del sistema en hilos ajenos.** Las muestras de captura y del codificador llegan en colas de GCD con `autoreleasepool` y `catch_unwind` (`from_system_or`). Al cambiar `SampleHandler` a tipos neutrales, ningún pánico de la app puede atravesar la frontera. Test en Task 5: `panicking_handler_does_not_unwind_into_system`.
3. **Marcas de tiempo.** Hoy el PTS viene de `CMClock`/`CMTime` y se convierte a `Instant` en la app. Un error de un frame en esa conversión desincroniza audio y vídeo tras horas. Test en Task 5: `host_time_maps_to_instant_monotonically`.
4. **Bitstream del codificador.** RTMP y MP4 esperan AVCC (longitud + NAL) y las cabeceras SPS/PPS(/VPS) aparte. El nuevo `EncodedFrame` debe dar exactamente los mismos bytes que hoy. Test en Task 4: `encoded_frames_match_previous_packets` con la referencia de Task 0.
5. **Orden de cierre.** `spawn_detached("midulive-close-capture", …)` existe porque cerrar una captura puede bloquear. Si los nuevos tipos de captura hacen trabajo en `Drop` en el hilo de composición, el preview se congela al quitar una fuente. Test en Task 5: `dropping_capture_on_compositor_thread_returns_fast`.

---

## Mapa de archivos

```
crates/platform/
  Cargo.toml                 deps de macOS pasan a target-specific
  src/lib.rs                 API neutral: re-exporta el backend, tipos comunes, Unsupported
  src/types.rs   (nuevo)     PixelFormat, ColorMatrix, ThreadQos, Thermal, EncodedFrame, AudioBlock…
  src/macos/mod.rs (nuevo)   el código actual, movido: aac, av, capture, cf, cg, ci, cm, consts,
  src/macos/*.rs             cv, input, iokit, metal, process, text, vision, vt, web
                             + render.rs (Metal del compositor), draw.rs (texto/tarjetas), system.rs
  src/stub/mod.rs  (nuevo)   misma API, sin hacer nada
  src/stub/*.rs
src/engine/compositor.rs     se queda con la escena, el layout, la caché y las transiciones
src/engine/compositor/
  cards.rs        (nuevo)    descripción neutral de tarjetas de texto/chat/cuenta atrás (antes en compositor.rs 1669-2214)
.github/workflows/ci.yml (nuevo)  tests en macOS, check en Windows, guardia de símbolos
docs/DEVELOPMENT.md          sección «Platforms»
```

La API neutral que ve la app es (rutas finales):

| Ruta | Sustituye a |
|---|---|
| `platform::frame::{PixelBuffer, PixelBufferMut, BufferPool, PixelFormat, ColorMatrix}` | `platform::cv::*`, `kCVPixelFormatType_*` |
| `platform::system::*` | `process`, `iokit`, `NSProcessInfo`, `NSLocale`, `NSApplication`, `CFRunLoop`, `cg::active_displays/display_uuid`, rutas `~/Library` |
| `platform::encode::{VideoSession, VideoSessionConfig, EncodedFrame, AacEncoder}` | `vt::CompressionSession`, `CMSampleBuffer` en `video_encoder.rs` |
| `platform::capture::*` | `capture::*` con `CMSampleBuffer`/`CMClock` |
| `platform::media::{VideoFile, VideoReader}` | `av::{Asset, Reader}` |
| `platform::web::WebPage`, `platform::segment::PersonSegmenter` | `web`, `vision` |
| `platform::draw::*` | `cg`, `ci`, `text`, `consts`, `NSFont`, `CGImage` en el compositor |
| `platform::render::*` | Metal en `compositor.rs` |
| `platform::input::*` | sin cambios de API |
| `platform::exec::{spawn_on_background, Qos}` | `dispatch2` en `browser.rs`, `chat_feed.rs`, `compositor.rs` |

---

### Task 0: Referencia de comportamiento

Sin cambios de código: guarda la salida actual para comparar en cada tarea.

**Files:**
- Create: `scripts/phase0-golden.sh`
- Create: `tests/golden/` (en `.gitignore`: se genera en cada máquina, no se sube)

**Interfaces:**
- Produces: `scripts/phase0-golden.sh <dir>` escribe en `<dir>` los PNG y `packets.txt`; `scripts/phase0-golden.sh --compare <a> <b>` sale con 0 si son idénticos.

- [ ] **Step 1: Crear la rama** — `git switch -c chore/windows-fase0 main`
- [ ] **Step 2: Escribir el script.** Ejecuta `cargo run --release -- --selftest --demo-config --secs 3 --snapshot <dir>/X.png` con estas variantes: `main` (sin flags), `vertical` (`--vertical --preview-vertical`), `effects` (`--effects`), `countdown` (`--countdown`), `chat` (`--chat 500`), `hevc` (`--hevc`). Para `packets.txt`, `--flv` graba en `<dir>`; guarda el `sha256` de cada archivo FLV. `--compare` hace `cmp` de cada PNG y `diff` de `packets.txt`.
- [ ] **Step 3: Generar la referencia** — `scripts/phase0-golden.sh tests/golden/base`. Expected: 6 PNG y `packets.txt` no vacíos.
- [ ] **Step 4: Comprobar que es determinista** — `scripts/phase0-golden.sh tests/golden/again && scripts/phase0-golden.sh --compare tests/golden/base tests/golden/again`. Si algún PNG o FLV varía entre dos ejecuciones sin cambios (por ejemplo, el FLV por los tiempos), sácalo de la comparación byte a byte y compáralo sólo por tamaño y número de paquetes; apúntalo en el script.
- [ ] **Step 5: Línea base de tests** — `cargo test --locked 2>&1 | tail -3`. Expected: `test result: ok`, con 202 tests o más.
- [ ] **Step 6: Commit** — `chore(scripts): add phase 0 golden snapshots`

---

### Task 1: Reorganizar `crates/platform` en backends

**Files:**
- Move: `crates/platform/src/{aac,av,capture,cf,cg,ci,cm,consts,cv,input,iokit,metal,process,text,vision,vt,web}.rs` → `crates/platform/src/macos/`
- Create: `crates/platform/src/macos/mod.rs`, `crates/platform/src/stub/mod.rs`, `crates/platform/src/types.rs`
- Modify: `crates/platform/src/lib.rs`, `crates/platform/Cargo.toml`
- Create: `.github/workflows/ci.yml`

**Interfaces:**
- Produces: `platform::Unsupported` (`#[derive(Debug, Clone, Copy, PartialEq, Eq)]`, implementa `std::error::Error` con el mensaje `"not supported on this platform"`). En `lib.rs`:
  ```rust
  #[cfg(target_os = "macos")] mod macos;
  #[cfg(target_os = "macos")] use macos as backend;
  #[cfg(not(target_os = "macos"))] mod stub;
  #[cfg(not(target_os = "macos"))] use stub as backend;
  ```
  En esta tarea, `lib.rs` re-exporta con `pub use backend::{aac, av, …}` los módulos con su nombre actual, así que la app no cambia. Las tareas siguientes sustituyen cada re-export por su módulo neutral. `from_system_or`/`from_system` pasan a `macos/mod.rs`.

- [ ] **Step 1: Mover los archivos con `git mv`** para conservar el historial, y ajustar las rutas `crate::` → `crate::macos::` dentro de ellos.
- [ ] **Step 2: Deps target-specific** en `crates/platform/Cargo.toml`: todo salvo `log` va bajo `[target.'cfg(target_os = "macos")'.dependencies]`.
- [ ] **Step 3: Escribir el test del stub** en `crates/platform/src/stub/mod.rs`, compilado en todos los sistemas con `#[cfg(test)] #[path = "stub/mod.rs"] mod stub_on_host;` desde `lib.rs`, para que también corra en macOS:
  ```rust
  #[test]
  fn unsupported_reads_as_error() {
      let e: Box<dyn std::error::Error> = Box::new(crate::Unsupported);
      assert_eq!(e.to_string(), "not supported on this platform");
  }
  ```
- [ ] **Step 4: Ejecutar** — `cargo test -p midulive-platform`. Expected: PASS.
- [ ] **Step 5: CI.** Crear `.github/workflows/ci.yml`, que se lanza en `pull_request` y `push` a `main`:
  - Job `macos` (`macos-latest`): `cargo test --locked` y `cargo clippy -p midulive-platform -- -W clippy::undocumented_unsafe_blocks -D warnings`.
  - Job `windows-platform` (`windows-latest`): `cargo check --locked -p midulive-platform`. El job `windows-app` (Task 11) se añade al final.
- [ ] **Step 6: Verificar** — `cargo test --locked` (todo verde) y `scripts/phase0-golden.sh tests/golden/t1 && scripts/phase0-golden.sh --compare tests/golden/base tests/golden/t1`. Expected: idénticos.
- [ ] **Step 7: Commit** — `refactor(platform): split into macos and stub backends`

---

### Task 2: Sistema, proceso, pantallas y rutas

**Files:**
- Create: `crates/platform/src/macos/system.rs`, `crates/platform/src/stub/system.rs`
- Modify: `crates/platform/src/types.rs`, `src/main.rs:38-54`, `src/i18n.rs:81`, `src/logging.rs:64,122`, `src/engine/enhanced.rs:96,356-360`, `src/engine/core.rs:1723-1742,2495-2503`, `src/engine/gpu.rs`, `src/engine/output.rs:269`, `src/engine/audio.rs:718`, `src/obs_import.rs:75-94`, `src/ui/main_view.rs:328,644-648`, `src/ui/twitch.rs:435`, `src/ui/youtube.rs:333`, `src/engine/recorder.rs:182`

**Interfaces:**
- Produces, en `platform::system`:
  - `spawn_detached(name: &str, work: impl FnOnce() + Send + 'static)` (movida desde `process`)
  - `enum ThreadQos { UserInteractive, UserInitiated, Utility, Background }`; `set_thread_qos(ThreadQos) -> bool`
  - `cpu_time_secs() -> f64`; `memory_footprint() -> Option<u64>` (antes `phys_footprint`)
  - `os_version() -> String` (antes `sysctl_string("kern.osproductversion")`); `cpu_brand() -> String`; `struct HardwareInfo { model: String, cpu_cores: u32, memory_bytes: u64 }` y `hardware_info() -> HardwareInfo`, con los mismos `sysctl` que usa hoy `enhanced.rs`
  - `enum Thermal { Nominal, Fair, Serious, Critical }`; `thermal_state() -> Thermal`. Sustituye al `NSProcessInfoThermalState` de `gpu.rs`. Si `gpu::Thermal` es equivalente, se queda como alias
  - `gpu_utilization() -> Option<f32>` (antes `iokit::accelerator_utilization`)
  - `struct KeepAwake`; `KeepAwake::begin(reason: &str, keep_display: bool) -> KeepAwake` (antes `Activity` con `NSActivityOptions`; las opciones exactas se deciden dentro de `macos/system.rs` igual que en `core.rs:1729`)
  - `preferred_languages() -> Vec<String>`
  - `struct Display { id: u32, uuid: String, width: u32, height: u32, refresh_hz: f64 }`; `displays() -> Vec<Display>` (antes `cg::active_displays` + `display_uuid` + `CGDisplayCopyDisplayMode`)
  - `run_headless() -> !`: política `Accessory` y `CFRunLoop::run()`, como en `main.rs:50-54`
  - `with_pool<R>(f: impl FnOnce() -> R) -> R`: `autoreleasepool` en macOS; en el stub, llama a `f()`
  - `log_dir() -> Option<PathBuf>` (`~/Library/Logs/Midulive` en macOS, `None` en el stub; `MIDULIVE_LOG_DIR` se sigue resolviendo en `logging.rs`)
  - `available_space(dir: &Path) -> Option<u64>` (antes `rustix::fs::statvfs`)
- Todos los `objc2::rc::autoreleasepool(|_| …)` de `src/` pasan a `platform::system::with_pool(|| …)`.

- [ ] **Step 1: Escribir los tests** en `crates/platform/src/macos/system.rs`:
  ```rust
  #[test] fn os_version_looks_like_macos() { assert!(os_version().starts_with(|c: char| c.is_ascii_digit())); }
  #[test] fn main_display_is_listed() { assert!(displays().iter().any(|d| d.width > 0 && d.height > 0)); }
  #[test] fn available_space_of_tmp_is_positive() { assert!(available_space(&std::env::temp_dir()).unwrap() > 0); }
  #[test] fn preferred_languages_not_empty() { assert!(!preferred_languages().is_empty()); }
  ```
  En el stub, el test compilado en macOS (como en Task 1): `displays().is_empty()`, `available_space(..).is_none()` y `with_pool(|| 7) == 7`.
- [ ] **Step 2: Ejecutar** — `cargo test -p midulive-platform system`. Expected: FAIL (no existe `system`).
- [ ] **Step 3: Implementar** `macos/system.rs` moviendo el código de `process.rs` e `iokit.rs` y las llamadas sueltas de la app. El stub devuelve valores vacíos (`String::new()`, `Thermal::Nominal`, `None`), y su `run_headless` hace `loop { std::thread::park() }`.
- [ ] **Step 4: Cambiar los usos de la app** listados en *Files*. Quitar los módulos `process` e `iokit` del re-export de `lib.rs`.
- [ ] **Step 5: Verificar** — `cargo test --locked`, golden idénticos y `grep -rnE "objc2_(foundation|app_kit|core_foundation)|rustix::fs|sysctl" src` sin resultados.
- [ ] **Step 6: Commit** — `refactor(platform): move system and process queries behind a neutral API`

---

### Task 3: Frames y formatos de píxel neutrales

**Files:**
- Create: `crates/platform/src/macos/frame.rs` (desde `cv.rs`), `crates/platform/src/stub/frame.rs`
- Modify: `crates/platform/src/types.rs`, `src/engine/sys.rs`, `src/engine/capture.rs` (tests), `src/engine/core.rs:2279-2324`, `src/engine/recorder.rs:1125`, `src/engine/compositor/chat_feed.rs:284`, y cada `kCVPixelFormatType_*` de `src/`

**Interfaces:**
- Produces, en `platform::types` (re-exportado como `platform::frame`):
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)] enum PixelFormat { Bgra8, Nv12Video, Nv12Full, OneComponent8 }`. Hay que añadir una variante por cada `kCVPixelFormatType_*` que use hoy `src/` o `crates/platform`; `OneComponent8` es la máscara de segmentación. Lo confirma `grep -rhoE "kCVPixelFormatType_\w+" src crates | sort -u`.
  - `enum ColorMatrix` (movido tal cual)
- En `platform::frame`:
  - `PixelBuffer`: `Clone + Send + Sync + PartialEq + Debug`, con `width()`, `height()`, `pixel_format() -> PixelFormat` (antes `u32`), `is_planar()`, `is_bt601()`, `is_p3()`, `lock_read()`, sin campo público. El `.0` público desaparece; lo usan `ui/main_view.rs:2480` (Task 10) y el backend de render (Task 9) mediante `pub(crate)`.
  - `PixelBufferMut`: los mismos métodos más `lock()`, `into_shared()`. `draw_image` pasa a Task 8.
  - `BufferPool::new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<BufferPool>`, `next()`, `next_mut()`, `release_unused()`
  - `Plane { data: &[u8], stride: usize }`, `ReadLock::plane(i)`, `WriteLock::plane_mut(i)`, como ahora
- En el stub, `BufferPool::new` devuelve `None`, y `PixelBuffer` es un enum vacío (`enum PixelBuffer {}`) cuyos métodos hacen `match *self {}`. Así no hay valores falsos.

- [ ] **Step 1: Escribir los tests** en `crates/platform/src/macos/frame.rs`:
  ```rust
  #[test]
  fn pixel_format_round_trips_through_core_video() {
      for f in [PixelFormat::Bgra8, PixelFormat::Nv12Video, PixelFormat::Nv12Full, PixelFormat::OneComponent8] {
          let pool = BufferPool::new(16, 16, f, ColorMatrix::Bt709).unwrap();
          assert_eq!(pool.next().unwrap().pixel_format(), f);
      }
  }
  ```
  En `src/engine/capture.rs` (Review Focus 1):
  ```rust
  #[test]
  fn pixel_buffer_drop_does_not_take_slot_lock() {
      // publish() desde otro hilo mientras se mantiene un clon del frame anterior:
      // soltar ese clon con el cerrojo de `frame` tomado no debe bloquear.
      let pool = BufferPool::new(16, 16, PixelFormat::Bgra8, ColorMatrix::Bt709).unwrap();
      let slot = std::sync::Arc::new(FrameSlot::default());
      slot.publish(pool.next().unwrap());
      let held = slot.get().unwrap();
      let s = slot.clone();
      let t = std::thread::spawn(move || s.publish(pool.next().unwrap()));
      drop(held);
      t.join().unwrap();
      assert_eq!(slot.generation(), 2);
  }
  ```
- [ ] **Step 2: Ejecutar** — `cargo test -p midulive-platform frame` y `cargo test --locked pixel_buffer_drop`. Expected: FAIL de compilación (`PixelFormat` no existe).
- [ ] **Step 3: Implementar.** El mapeo `PixelFormat` ↔ `u32` de CoreVideo vive sólo en `macos/frame.rs` (`fn to_cv(self) -> u32`, `fn from_cv(u32) -> Option<Self>`, ambas `pub(crate)`). `sys::is_black` compara con `PixelFormat::Bgra8`.
- [ ] **Step 4: Verificar** — tests verdes, golden idénticos y `grep -rn "kCVPixelFormatType\|objc2_core_video" src` sin resultados.
- [ ] **Step 5: Commit** — `refactor(platform): neutral pixel buffers and pixel formats`

---

### Task 4: Codificación (vídeo y AAC)

**Files:**
- Create: `crates/platform/src/macos/encode.rs` (desde `vt.rs` y la parte de `video_encoder.rs` que lee `CMSampleBuffer`), `crates/platform/src/stub/encode.rs`
- Modify: `src/engine/video_encoder.rs`, `src/engine/audio.rs:559`, `src/engine/recorder.rs`

**Interfaces:**
- Consumes: `PixelBuffer` (Task 3)
- Produces, en `platform::encode`:
  - `enum Codec { H264, Hevc }`
  - `struct VideoSessionConfig { codec: Codec, width: u32, height: u32, fps: u32, bitrate_kbps: u32, keyframe_interval_secs: u32, hardware: HardwarePreference, low_latency: bool, quality: Option<f32> }`. Los campos que sobren o falten respecto a lo que configura hoy `video_encoder.rs` (perfil, B-frames, `MaxKeyFrameInterval`, `RealTime`, `DataRateLimits`) se añaden con el mismo nombre de concepto. Ninguna clave `kVTCompressionProperty*` sale de `macos/encode.rs`.
  - `enum HardwarePreference { Require, Prefer, Software }`
  - `struct EncodedFrame { data: bytes::Bytes /* AVCC, longitud de 4 bytes */, keyframe: bool, pts_ms: u64, dts_ms: u64, parameter_sets: Option<ParameterSets> }`
  - `struct ParameterSets { vps: Option<Bytes>, sps: Vec<Bytes>, pps: Vec<Bytes> }`
  - `struct VideoSession`: `VideoSession::new(cfg: &VideoSessionConfig, on_frame: Box<dyn Fn(EncodedFrame) + Send + Sync>) -> Result<VideoSession, EncodeError>`, `encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, force_keyframe: bool) -> bool`, `warm_up(&self, frame: &PixelBuffer)`, `set_bitrate(&self, kbps: u32) -> bool`, `is_hardware(&self) -> Option<bool>`, `flush(&self)`
  - `enum EncodeError { Unsupported, Os(i32) }`
  - `AacEncoder`: la API actual sin cambios (`new`, `leading_frames`, `encode(&mut self, &[f32])`, `reset`), re-exportada desde aquí
- `video_encoder.rs` se queda con `KeyframeClock`, `FrameTick`, `KeyframeNeed`, los grupos y la conversión `EncodedFrame` → `MediaPacket` (FLV), que es neutral.

- [ ] **Step 1: Escribir el test** (Review Focus 4) en `src/engine/video_encoder.rs`, `#[cfg(target_os = "macos")]`:
  ```rust
  #[test]
  fn encoded_frames_match_previous_packets() {
      // 30 frames NV12 de un degradado fijo, H.264 software 320x180 a 500 kbps:
      // primer paquete header=true con avcC; luego keyframe en el frame 0,
      // y cada dato empieza por una longitud de 4 bytes que cuadra con su NAL.
  }
  ```
  Asserts: `packets[0].header`; `packets[1].keyframe`; para cada paquete de vídeo no-header, recorrer el cuerpo (tras los 5 bytes de cabecera FLV) en bloques `[len u32 BE][len bytes]` hasta consumirlo exactamente.
- [ ] **Step 2: Ejecutar** — `cargo test --locked encoded_frames_match`. Debería pasar ya antes del cambio; si no pasa, corregir el test hasta que describa el comportamiento actual.
- [ ] **Step 3: Implementar** `macos/encode.rs` moviendo `CompressionSession`, la configuración de VT y la lectura de `CMSampleBuffer` (`SampleBufferExt`, `cm.rs`) que hoy está en `video_encoder.rs`. Stub: `VideoSession::new` devuelve `Err(EncodeError::Unsupported)`; `AacEncoder::new` devuelve `Err` con el mismo tipo que hoy.
- [ ] **Step 4: Verificar** — el test sigue en verde; `scripts/phase0-golden.sh` compara `packets.txt` (main y `hevc`) idénticos; `grep -rn "CMSampleBuffer\|objc2_core_media\|kCMVideoCodecType" src/engine/video_encoder.rs src/engine/recorder.rs` sin resultados.
- [ ] **Step 5: Commit** — `refactor(platform): neutral video and AAC encoder API`

---

### Task 5: Captura (pantalla, ventana, audio del sistema, cámara, micro)

**Files:**
- Modify: `crates/platform/src/macos/capture.rs`, `crates/platform/src/macos/cm.rs`; create `crates/platform/src/stub/capture.rs`
- Modify: `src/engine/devices.rs`, `src/engine/mod.rs`

**Interfaces:**
- Consumes: `PixelBuffer`, `PixelFormat` (Task 3)
- Produces, en `platform::capture`:
  - `trait SampleHandler: Send + Sync + 'static { fn video(&self, frame: PixelBuffer, at: Option<Instant>); fn audio(&self, block: AudioBlock<'_>); }`. Es el único trait de la fase: lo implementa la app (`devices::Sink`), no el backend.
  - `struct AudioBlock<'a> { channels: &'a [&'a [f32]], rate: u32, at: Option<Instant> }`. El backend convierte de `CMSampleBuffer` a planos `f32`, el formato que ya consume `AudioInput::push_planar/push_resampled`. Si hoy el micro llega en `i16`, la conversión a `f32` se hace en el backend y `AudioInput::push_i16_interleaved` queda sólo para los tests.
  - `fn host_time_to_instant(host_ns: u64) -> Instant`, `pub(crate)` en el backend: la conversión de `CMClock` que hoy hace la app.
  - Listados: `list_shareable() -> ShareableContent`, `list_devices(kind: DeviceKind) -> Vec<DeviceInfo>`, `default_device(kind) -> Option<DeviceInfo>`, `connected_device_id(...)`. `DisplayInfo`, `WindowInfo`, `DeviceInfo` y `ShareableContent` se mueven de `devices.rs` a `platform::types` sin cambios.
  - `permission(kind: PermissionKind) -> bool`, `request_permission(kind) -> bool`, con `enum PermissionKind { Screen, Camera, Microphone }`
  - `CaptureSession`: la API actual, con `SampleHandler` neutral; `USER_STOPPED` pasa a `StopReason::User` en un callback `on_stop`.
- `devices.rs` conserva `ScreenHealth`, `PeriodicGaps`, `ScreenCapture`, `AvCapture` y la lógica de reapertura y fallos simulados (`MIDULIVE_FAULTS`).

- [ ] **Step 1: Escribir los tests** (Review Focus 2, 3 y 5) en `crates/platform/src/macos/capture.rs`:
  ```rust
  #[test] fn host_time_maps_to_instant_monotonically() {
      let a = host_time_to_instant(1_000_000_000); let b = host_time_to_instant(1_000_000_001);
      assert!(b >= a); assert!(b.duration_since(a) <= Duration::from_micros(1));
  }
  #[test] fn panicking_handler_does_not_unwind_into_system() {
      struct Boom; impl SampleHandler for Boom { fn video(&self, _: PixelBuffer, _: Option<Instant>) { panic!("x") } fn audio(&self, _: AudioBlock<'_>) {} }
      // deliver_video_for_test llama al mismo camino que el delegado de SCStream.
      deliver_video_for_test(&Boom, test_frame()); // no debe propagar el pánico
  }
  ```
  En `src/engine/devices.rs`, `#[cfg(target_os = "macos")]`:
  ```rust
  #[test] fn dropping_capture_on_compositor_thread_returns_fast() {
      // AvCapture::microphone(None, input) y drop en el hilo del test: < 50 ms.
  }
  ```
  Si no hay permiso de micro en CI, se marca `#[ignore]` con el motivo y se ejecuta en local.
- [ ] **Step 2: Ejecutar** — `cargo test -p midulive-platform capture` → FAIL de compilación (`deliver_video_for_test` no existe).
- [ ] **Step 3: Implementar.** `deliver_video_for_test` es `#[cfg(test)] pub(crate)` y entra por `from_system`. Mover a `macos/capture.rs` la lectura de `CMSampleBuffer` que hoy está en `devices.rs:184-270`. El stub devuelve listas vacías y `permission == false`; `CaptureSession::start` devuelve `Err(Unsupported)`.
- [ ] **Step 4: Verificar** — `cargo test --locked`; `cargo run -- --selftest --list` lista lo mismo que antes; `cargo run -- --selftest --display --mic --secs 3` sin errores en el log; `grep -rn "CMSampleBuffer\|CMClock\|objc2" src/engine/devices.rs` sin resultados.
- [ ] **Step 5: Commit** — `refactor(platform): neutral capture samples and device listing`

---

### Task 6: Archivos de vídeo

**Files:**
- Create: `crates/platform/src/macos/media.rs` (desde `av.rs`), `crates/platform/src/stub/media.rs`
- Modify: `src/engine/media.rs`, `src/obs_import.rs:75-80`

**Interfaces:**
- Consumes: `PixelBuffer` (Task 3)
- Produces, en `platform::media`:
  - `VideoFile::open(path: &str) -> Result<VideoFile, MediaError>`, `duration_secs()`, `has_audio()`, `geometry() -> Option<VideoGeometry>`
  - `struct VideoGeometry { width: f64, height: f64, rotation_degrees: i32 }`. Hoy se devuelve un `CGAffineTransform`; `obs_import.rs` sólo necesita el giro, así que la conversión va al backend.
  - `VideoFile::reader(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<VideoReader, MediaError>`
  - `VideoReader::next_video(&self) -> Option<(PixelBuffer, Duration /* pts */)>`, `next_audio(&self) -> Option<(Vec<f32> /* entrelazado */, Duration)>`, `finish(&self) -> Option<String>`
  - `enum MediaError { Unsupported, Open(String) }`

- [ ] **Step 1: Escribir el test** en `src/obs_import.rs` (o en el test que ya mire la geometría): un vídeo vertical grabado con giro de 90° da `rotation_degrees == 90` y el tamaño mostrado intercambiado. Si no hay fixture, generar en el test un MP4 de 2 frames con el propio recorder y comprobar `geometry()` y que `next_video` devuelve 2 frames con PTS crecientes.
- [ ] **Step 2: Ejecutar** → FAIL de compilación.
- [ ] **Step 3: Implementar**, moviendo a `macos/media.rs` la lectura de `CMSampleBuffer` de `src/engine/media.rs`.
- [ ] **Step 4: Verificar** — tests; `cargo run -- --selftest --video <mp4 de prueba> --secs 3 --snapshot /tmp/v.png` igual que con `main`; `grep -rn "CMSampleBuffer\|CGAffineTransform" src` sin resultados en estos archivos.
- [ ] **Step 5: Commit** — `refactor(platform): neutral video file reader`

---

### Task 7: Página web, segmentación y ejecución en segundo plano

**Files:**
- Modify: `crates/platform/src/macos/web.rs`, `crates/platform/src/macos/vision.rs`; create `crates/platform/src/macos/exec.rs` y sus stubs
- Modify: `src/engine/browser.rs`, `src/engine/segment.rs`, `src/engine/compositor/chat_feed.rs:13,138`, `src/engine/compositor.rs:48`

**Interfaces:**
- Produces:
  - `platform::web::WebPage`: la API actual (`open`, `load`, `set_awake`, `snapshot`, `terminated_flag`, `close`), revisando que `open` no reciba ni devuelva tipos de AppKit/WebKit (los parámetros pasan a `&str`, `(u32, u32)`, `f64` y callbacks con `PixelBuffer`). En el stub, `open` devuelve `Err(Unsupported)`.
  - `platform::segment::PersonSegmenter { new(fast: bool), segment(&self, frame: &PixelBuffer) -> Result<Option<PixelBuffer>, String> }`. Antes recibía `&CVPixelBuffer` y devolvía `NSError`.
  - `platform::exec::{Qos, spawn_on_background(qos: Qos, work: impl FnOnce() + Send + 'static), MainQueue}`: sustituye a los usos de `dispatch2` en la app. El stub usa `std::thread::spawn`.

- [ ] **Step 1: Escribir el test** en `src/engine/segment.rs`, `#[cfg(target_os = "macos")]`: `PersonSegmenter::new(true).segment(&frame_bgra_256)` devuelve `Ok(Some(mask))` con `mask.pixel_format() == PixelFormat::OneComponent8`.
- [ ] **Step 2: Ejecutar** → FAIL de compilación por la firma.
- [ ] **Step 3: Implementar** y cambiar los usos.
- [ ] **Step 4: Verificar** — golden `effects` idéntico; `cargo run -- --selftest --browser https://example.com --secs 3 --snapshot /tmp/b.png` produce imagen; `--remove-bg` sin errores; `grep -rn "dispatch2\|NSError" src` sin resultados.
- [ ] **Step 5: Commit** — `refactor(platform): neutral web page, segmenter and background queues`

---

### Task 8: Texto, imágenes y tarjetas (`platform::draw`)

**Files:**
- Create: `src/engine/compositor/cards.rs` (con la parte neutral de `compositor.rs:1669-2214`), `crates/platform/src/macos/draw.rs` (desde `cg.rs`, `ci.rs`, `text.rs`, `consts.rs` y las funciones `appkit_text`, `attributed`, `bgra_context`, `draw_text`, `text_bitmap`, `paint_card`, `rasterize_card*` de `compositor.rs`), `crates/platform/src/stub/draw.rs`
- Modify: `src/engine/compositor.rs`, `src/engine/compositor/chat_feed.rs`, `src/engine/compositor/twitch_alerts.rs`, `src/selftest.rs:360-366`

**Interfaces:**
- Consumes: `PixelBuffer`, `BufferPool` (Task 3)
- Produces, en `platform::draw`:
  - `struct Font { family: FontFamily, size: f64, weight: FontWeight, tabular_digits: bool }`, `enum FontFamily { System, SystemMonospaced, Named(String) }`, `enum FontWeight { Regular, Medium, Semibold, Bold, Heavy }`. Cubre todos los `NSFont` que crea hoy `compositor.rs`, `chat_feed.rs` y `twitch_alerts.rs`. Si alguno no cabe, se añade la variante, no un escape a AppKit.
  - `struct Image` (opaco, `Clone + Send + Sync`): `Image::load(path: &str) -> Option<Image>`, `Image::decode(bytes: &[u8]) -> Option<Image>`, `size() -> (f64, f64)`
  - `measure(text: &str, font: &Font) -> f64` (ancho en puntos), usado por `wrap_lines`
  - `struct Card { size: (f64, f64), fills: Vec<Fill>, texts: Vec<TextRun>, images: Vec<PlacedImage> }`, con `Fill`, `TextRun { text, font, rgb, origin }` y `PlacedImage { image, rect }`. Son los datos que hoy pinta `paint_card`.
  - `rasterize(card: &Card, pool: &mut Option<BufferPool>) -> Option<PixelBuffer>`
  - `write_png(frame: &PixelBuffer, path: &str) -> Result<(), String>`
  - `image_size(path: &str) -> Option<(f32, f32)>`
- `cards.rs` construye `Card` desde `ChatHighlight`, `Countdown` y los textos. Quedan aquí `wrap_lines`, `chat_lines`, `ChatPose`, `chat_size` y `countdown_size`, y los tests `chat_tests` se mueven con ellos.

- [ ] **Step 1: Escribir los tests** en `cards.rs` (neutrales, sin GPU):
  ```rust
  #[test] fn wrap_lines_respects_max_width() { /* measure = |s| s.len() as f64; "aa bb cc", max 5 → ["aa bb", "cc"] */ }
  #[test] fn countdown_card_has_one_text_run() { /* countdown_card("05:00", &style).texts.len() == 1 */ }
  ```
  Y en `macos/draw.rs`: `rasterize(&card_with_text, &mut None)` devuelve un `PixelBuffer` `Bgra8` del tamaño de `card.size` redondeado hacia arriba.
- [ ] **Step 2: Ejecutar** → FAIL de compilación.
- [ ] **Step 3: Implementar el movimiento.** Lo que se mueve del renderizado no cambia de algoritmo (orden de pintado, redondeos, espacios de color `srgb`/`extended_linear_srgb`).
- [ ] **Step 4: Verificar** — golden `countdown`, `chat` y `main` idénticos byte a byte (la referencia de esta tarea); `cargo test --locked chat_tests`; `grep -rn "NSFont\|CGImage\|CGContext\|CIImage\|NSAttributedString" src` sin resultados.
- [ ] **Step 5: Commit** — `refactor(platform): move text and card rasterization behind platform::draw`

---

### Task 9: Backend de render (Metal fuera del compositor)

La tarea de más riesgo. Si el diff pasa de ~1.500 líneas, se parte en 9a (texturas y caché) y 9b (pases y envío).

**Files:**
- Create: `crates/platform/src/macos/render.rs` (con `SHADERS`, `build_pipeline`, `build_reduce_pipeline`, `MetalResources`, `nv12_textures`, `plane_texture`, `uncached_plane_texture`, la parte GPU de `draw`, `reduce_strong_downscales`, `commit_frame` y `complete_render`), `crates/platform/src/stub/render.rs`
- Modify: `src/engine/compositor.rs`, `src/engine/core.rs:10,1645,1744-1750,1926-1940`, `src/engine/compositor/twitch_alerts.rs:255-293`, `src/engine/gpu.rs` (`Renderer`)

**Interfaces:**
- Consumes: `PixelBuffer`, `BufferPool`, `PixelFormat` (Task 3); `Image` (Task 8)
- Produces, en `platform::render`:
  - `struct Gpu` (antes `MetalResources`): `Gpu::prepare() -> Option<Gpu>`, `name() -> String`, `Clone` (compartido entre lienzos, como ahora)
  - `#[repr(C)] struct QuadUniforms`: el `Uniforms` actual de `compositor.rs:306`, movido tal cual, con el mismo layout y el método `set_nv12`. El layout es contrato con el shader y el HLSL de la fase 1 lo copiará.
  - `struct GpuImage` (opaco): la textura de una imagen estática. `Gpu::upload(&self, image: &Image) -> Option<GpuImage>`, `GpuImage::bytes() -> u64` para el presupuesto `HIDDEN_IMAGES_BYTES`.
  - `enum QuadSource<'a> { Frame(&'a PixelBuffer), Image(&'a GpuImage), None }`
  - `struct DrawQuad<'a> { uniforms: QuadUniforms, source: QuadSource<'a>, mask: Option<&'a PixelBuffer>, extra: Option<QuadSource<'a>> }`: los hasta 3 texturas de `PreparedLayer`
  - `enum TargetFormat { Nv12 { bt601: bool }, Bgra }`: lo que hoy deriva `Target::format()`
  - `struct Renderer`: `Renderer::new(gpu: &Gpu) -> Renderer`, `submit(&mut self, quads: &[DrawQuad], output: &PixelBuffer, format: TargetFormat, preview: Option<&PixelBuffer>) -> Option<PendingRender>`, `complete(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)>`, `release_unused(&mut self)`. La reducción de downscales fuertes (`REDUCED_POOL_MAX`, `reduction_factor`) vive dentro de `submit`, porque es una optimización de GPU.
  - `struct PendingRender` (opaco, `Send`)
- `compositor.rs` se queda con `Layer`, `LayerFx`, `Shape`, `compose_at`, la caché de imágenes (por `GpuImage`), transiciones y feeds. Pasa `Layer` → `DrawQuad` y llama a `Renderer`. Las funciones neutrales de `Uniforms` (posición, recorte, máscara) se quedan en la app y escriben en `QuadUniforms`.
- `gpu::Renderer` (estado para la barra) toma el nombre de `Gpu::name()`.

- [ ] **Step 1: Escribir el test de contrato** en `crates/platform/src/macos/render.rs`:
  ```rust
  #[test]
  fn uniforms_layout_is_stable() {
      assert_eq!(std::mem::size_of::<QuadUniforms>(), EXPECTED_SIZE);
      assert_eq!(std::mem::align_of::<QuadUniforms>(), 16);
  }
  ```
  `EXPECTED_SIZE` es `size_of::<Uniforms>()` medido antes del cambio. Medirlo con un test temporal y escribir el número literal.
  Y en `src/engine/compositor.rs`, `#[cfg(target_os = "macos")]`: `compose_and_render_solid_color_matches_golden`, que compone una escena con un solo color de fondo en `Target::Program` NV12 de 64×36 y comprueba que el plano Y es uniforme e igual al valor de hoy (medirlo antes).
- [ ] **Step 2: Ejecutar** → FAIL de compilación (`QuadUniforms` no existe).
- [ ] **Step 3: Implementar el movimiento** sin tocar el shader MSL ni el orden de los pases.
- [ ] **Step 4: Verificar** — los 6 golden idénticos byte a byte; `cargo test --locked`; `MIDULIVE_FRAME_TIMINGS=1 cargo run --release -- --selftest --1080p60 --secs 10` con tiempos medios por frame en ±5 % de los de `main` (anotar ambos en el PR); `cargo test --release ui_frame_costs -- --ignored --nocapture` sin regresión; `grep -rn "objc2_metal\|MTL\|IOSurface" src` sin resultados, salvo textos de `ui/gpu.rs` (Task 10).
- [ ] **Step 5: Commit** — `refactor(platform): move Metal rendering out of the compositor`

---

### Task 10: Interfaz y restos (preview, ratón, chat de Twitch)

**Files:**
- Modify: `src/ui/main_view.rs:192,328,956,2412-2480`, `src/ui/settings.rs:1182`, `src/ui/gpu.rs:132-133`, `src/twitch/chat.rs:317`
- Modify: `crates/platform/src/macos/frame.rs` (helper para GPUI)

**Interfaces:**
- Consumes: `PixelBuffer` (Task 3)
- Produces:
  - `platform::frame::PixelBuffer::as_gpui_surface(&self) -> CFRetained<CVPixelBuffer>` sólo en `cfg(target_os = "macos")`. En la app, el `paint_surface` va en un bloque `#[cfg(target_os = "macos")]`. En otros sistemas, el preview pinta el fondo `palette::stage()` y el texto `tr("Vista previa no disponible en este sistema", "Preview not available on this system")`. Es una decisión explícita de la fase 0: el preview de Windows se resuelve en la fase 1.
  - `platform::input::MouseButtonHook` y `has_permission`: misma API; en el stub, `start` devuelve un hook inerte y `has_permission() == false`.
  - `twitch/chat.rs`: el `rustix::event::poll` sobre el socket pasa a `TcpStream::set_read_timeout` con el mismo plazo, más el bucle de reintento ante `WouldBlock`/`TimedOut`. `rustix` desaparece de `Cargo.toml` de la app.
  - Texto de `ui/gpu.rs`: «IOSurface» → «buffers de GPU compartidos» / «shared GPU buffers».

- [ ] **Step 1: Escribir el test** en `src/twitch/chat.rs`: `read_line_times_out_without_data`. Un `TcpListener` local que acepta y no escribe; la lectura con plazo de 100 ms devuelve el mismo resultado que hoy (`Ok(None)` o el que corresponda) en menos de 300 ms.
- [ ] **Step 2: Ejecutar** contra el código actual: debe pasar, porque describe el comportamiento de hoy.
- [ ] **Step 3: Implementar** los cambios.
- [ ] **Step 4: Verificar** — `cargo test --locked` (incluidos `ui_tests` y `mouse_tests`); abrir la app con `cargo run --release` y comprobar a mano el preview, el chat de Twitch conectado unos minutos y los botones extra del ratón asignados; `grep -rn "rustix\|objc2" src` sin resultados.
- [ ] **Step 5: Commit** — `refactor(ui): isolate the native preview surface and drop rustix`

---

### Task 11: Cerrar la frontera: deps, CI de Windows y documentación

**Files:**
- Modify: `Cargo.toml`, `.github/workflows/ci.yml`, `docs/DEVELOPMENT.md`, `crates/platform/Cargo.toml` (`description`), `crates/platform/src/lib.rs` (doc del crate)

**Interfaces:**
- Consumes: todo lo anterior

- [ ] **Step 1: Deps de la app.** En `Cargo.toml`, `objc2*` y `dispatch2` salen de `[dependencies]` (la app ya no los usa). En `[dev-dependencies]`, lo que necesiten los tests de macOS va en `[target.'cfg(target_os = "macos")'.dev-dependencies]`.
- [ ] **Step 2: Guardia de símbolos** en `ci.yml`, job `macos`:
  ```sh
  ! grep -rnE 'objc2|dispatch2|rustix|CVPixelBuffer|CMSampleBuffer|IOSurface|\bMTL|kCVPixelFormatType' src
  ```
- [ ] **Step 3: Job `windows-app`** (`windows-latest`): `cargo check --locked --bins` y `cargo clippy --locked --bins -- -D warnings`. Los tests que necesitan GPU o dispositivos llevan `#[cfg(target_os = "macos")]`; los neutrales (`flv`, `rtmp`, `config`, `obs_import`, `cards`, `capture::tests`) corren también en Windows: añadir `cargo test --locked --lib` en este job, excluyendo con `--skip` sólo lo que falle por depender de un backend real, con un comentario por cada exclusión.
- [ ] **Step 4: Ejecutar el CI** en un PR borrador y dejarlo verde en los tres jobs. Si GPUI no compila en Windows por el parche de `vendor/gpui-pre`, se anota en el PR y se para: es una decisión para el mantenedor.
- [ ] **Step 5: Documentación.** `docs/DEVELOPMENT.md`: en «Architecture», `crates/platform/` pasa a ser «platform layer: neutral API, `macos/` backend (all `unsafe` FFI) and `stub/` for other systems». Nueva sección «Platforms» de 5 líneas: cómo se elige el backend, que la app no puede usar tipos del sistema (lo comprueba el CI) y que un sistema nuevo se añade como `src/<os>/` con la misma API que `stub/`.
- [ ] **Step 6: Comprobación final** — `scripts/phase0-golden.sh tests/golden/final && scripts/phase0-golden.sh --compare tests/golden/base tests/golden/final`, `cargo test --locked`, las dos pruebas largas de `docs/DEVELOPMENT.md` (`day_long_recording`, `repeated_publications_release_native_sessions`) y `./scripts/bundle.sh` con una emisión real de 10 minutos a un servidor RTMP local.
- [ ] **Step 7: Commit** — `ci: check the app on Windows and guard the platform boundary`

---

## Fuera de alcance (fase 1 y siguientes)

Backend `windows/` real (Windows.Graphics.Capture, WASAPI, D3D11, Media Foundation, WebView2, DirectWrite), preview en GPUI para Windows, instalador, firma y actualizaciones automáticas.
