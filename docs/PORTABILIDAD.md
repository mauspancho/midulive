# Revisión de portabilidad: macOS → Windows y Linux

> **Estado (2026-12-10):** fase 0 en marcha en la rama `feat/portabilidad-fase-0`.
> Integra la rama comunitaria `rodrigobustamante/chore/windows-phase-0` sobre
> `main` v0.2.0, conserva la función de ocultar notificaciones de macOS y añade
> correcciones multiplataforma. El detalle está en §15.

> Revisión técnica de `midudev/midulive` (v0.2.0, `main` del 2026-12-10) para llevar la app a
> Windows y Linux sin reescribir el producto. No es una promesa de fechas: son órdenes de
> magnitud para planificar. La primera revisión se hizo sobre una copia ZIP; la copia de
> trabajo ya es un repositorio Git, así que las líneas pueden haberse movido.

## 1. Resumen ejecutivo

Midulive es una app nativa de Rust de ~38.000 líneas en `src/` más ~3.600 en
`crates/platform`, con una arquitectura muy cuidada: todo el `unsafe` está aislado en
`crates/platform` y el resto del código usa APIs seguras. Eso **ya es media portabilidad**:
el núcleo de red y muxing (RTMP/RTMPS, FLV/AMF0, MP4, reconexión, multistream), la
configuración, los OAuth de Twitch/YouTube, el chat IRC, la importación de OBS y casi toda
la interfaz GPUI son portables.

Lo que no es portable es justo lo que define al producto: **captura, composición GPU,
codificación, audio, cámara, texto, web y segmentación**. Hoy están escritos directamente
contra frameworks de Apple y, además, el acoplamiento se sale de `crates/platform`:

- `src/engine/compositor.rs`, `devices.rs`, `browser.rs`, `media.rs`, `segment.rs`,
  `video_encoder.rs` y `sys.rs` importan `objc2*` directamente.
- `build.rs` añade un flag de enlazador exclusivo de macOS.
- Hay usos de `std::os::unix`, `rustix::event` y `statvfs` en rutas calientes.
- La preview se pinta como `IOSurface`/`CVPixelBuffer` con `window.paint_surface`, que en
  GPUI **solo existe en macOS/iOS** (`vendor/gpui-pre/src/elements/surface.rs`).

Conclusión: **no es un `cargo build --target windows`; es un port por backends**. La ruta
más corta y menos arriesgada es:

1. **Fase 0 (1–2 semanas):** API de plataforma neutral con backend `macos` y `stub` para el
   resto. La app compila y abre en Windows/Linux sin vídeo, y un guardia de CI impide que
   vuelva a entrar código de macOS en `src/`. Sin cambios de comportamiento en macOS.
2. **Windows (5–8 semanas):** WGC/DXGI → D3D11 → Media Foundation → WASAPI → DirectWrite →
   WebView2 → ONNX/Windows ML, más empaquetado e instalador.
3. **Linux (8–12 semanas):** X11/PipeWire → Vulkan/wgpu → VAAPI/NVENC/x264 → PipeWire/Pulse →
   Pango/cosmic-text → WebKitGTK → ONNX Runtime, más AppImage/deb/rpm/Flatpak.
4. **Endurecimiento (2–4 semanas):** latencia, directos largos, matriz de hardware, CI de
   release y documentación.

El trabajo de Windows ya tiene **tres ramas comunitarias** con bastante código (ver §5).
Recomendación: **no empezar de cero**; adoptar la fase 0 de `rodrigobustamante` como base y
reutilizar el backend de `jonathanmanchego`, validándolo. Aun así, la fase 0 debe entrar
primero y sola: mezclar “mover código” con “portar Windows” en un mismo PR es la forma más
rápida de romper macOS sin poder verificarlo.

## 2. Lo que ya es portable (y no hay que tocar)

| Área | Archivos | Por qué es portable |
| --- | --- | --- |
| RTMP/RTMPS, FLV/AMF0, colas y reconexión | `src/engine/rtmp.rs`, `flv.rs`, `output.rs`, `core/enhanced_session.rs` | `TcpStream` + `rustls` + buffers propios |
| Grabación MP4/FLV | `src/engine/recorder.rs`, `recorder/index.rs` | muxer y writer propios; solo `statvfs` es Unix |
| Multistream, ABR, estadísticas | `src/engine/output.rs`, `core.rs` | lógica pura + hilos/channels |
| Twitch/YouTube: OAuth, Helix/Data API, chat, comandos | `src/twitch/*`, `src/youtube/*` | HTTP propio + TLS; solo el self-pipe del chat es Unix |
| Configuración, escenas, fuentes, i18n | `src/config.rs`, `i18n.rs` | serde + `dirs`; permisos 0600 y `/tmp` son detalles |
| Importación de OBS | `src/obs_import.rs` | lógica portable salvo resolución de pantallas vía CG |
| UI, menús, diálogos, portapapeles interno | `src/ui/*` | GPUI 0.3.12 soporta macOS, Linux (X11/Wayland) y Windows |
| Tests de lógica y de UI sin hardware | `#[cfg(test)]` | GPUI trae backend de test headless |

**GPUI sí es multiplataforma.** El `Cargo.toml` vendorizado de `gpui-pre` 0.3.12 ya trae
dependencias de `windows` (Win32, DirectX vía wgpu), `wayland`/`x11`, `scap` y manifiesto de
Windows. Lo que falta no es la UI: es el contenido GPU de la preview y todo el motor.

## 3. Mapa de acoplamiento actual

| Subsistema | Dónde vive | API de Apple | LOC aprox. | Windows | Linux |
| --- | --- | --- | --- | --- | --- |
| Captura pantalla/ventana/audio sistema | `platform/capture.rs` + `engine/devices.rs` | ScreenCaptureKit | 964 + núcleo | Windows.Graphics.Capture (WGC) + DXGI Desktop Duplication; WASAPI loopback | PipeWire vía xdg-desktop-portal (Wayland), XComposite/XShm (X11); monitor PipeWire/Pulse |
| Cámara y micrófono | `platform/capture.rs` + `engine/devices.rs` | AVFoundation | — | Media Foundation Source Reader + WASAPI capture | V4L2 + PipeWire (portal) / ALSA-Pulse |
| Composición y preview | `engine/compositor.rs` (+ `chat_feed`, `twitch_alerts`) | Metal, CoreImage, CoreGraphics | ~1.500 | Direct3D 11/12 + Direct2D/DirectWrite | Vulkan (wgpu o ash) + rasterizado |
| Codificación vídeo | `platform/vt.rs` + `engine/video_encoder.rs` | VideoToolbox | ~740 | Media Foundation (NVENC/QSV/AMF) o SDKs; fallback x264 | VAAPI / NVENC / Vulkan Video; fallback x264/x265 |
| Mezcla y AAC | `engine/audio.rs` + `platform/aac.rs` | AudioToolbox | ~800 | WASAPI + MF AAC | PipeWire/Pulse + FFmpeg/fdk-aac |
| Texto, títulos, cuenta atrás, chat, alertas | `platform/text.rs`, `ci.rs`, `cg.rs` + compositor | CoreText/CoreGraphics | ~400 | DirectWrite | Pango/HarfBuzz + fontconfig, o `cosmic-text` |
| Fuente de navegador | `platform/web.rs` + `engine/browser.rs` | WKWebView | ~470 | WebView2 (captura offscreen) | WebKitGTK (snapshot) |
| Quitar fondo | `platform/vision.rs` + `engine/segment.rs` | Vision / Neural Engine | ~300 | Windows ML / ONNX Runtime con PP-HumanSeg | ONNX Runtime / MediaPipe |
| Reproducir archivos de vídeo | `platform/av.rs` + `engine/media.rs` | AVAssetReader | ~500 | MF Source Reader | FFmpeg o GStreamer |
| Estado GPU/térmico | `engine/gpu.rs`, `platform/iokit.rs`, `ui/gpu.rs` | IOKit, NSProcessInfo | ~450 | PDH GPU Engine, DXGI, `GetSystemPowerStatus` | NVML, sysfs amdgpu/thermal, power-profiles-daemon |
| Botones extra del ratón | `platform/input.rs` | CGEventTap | 153 | `WH_MOUSE_LL` | evdev/libinput o XInput2 |
| QoS, energía, hardware | `platform/process.rs` | `pthread_set_qos`, NSActivity, sysctl | 115 | `SetThreadExecutionState`, prioridades, WMI/`GetSystemInfo` | D-Bus inhibit, `sched`, `/proc` y sysfs |
| Preview en la UI | `compositor` → `gpui::surface` | IOSurface + `CVPixelBuffer` | — | **No existe en GPUI**: copia BGRA a imagen o parche del renderer D3D | **No existe**: copia BGRA o parche del renderer Vulkan |

## 4. Bloqueantes concretos (con archivo y línea)

### 4.1 Compilación y arranque

- `build.rs:13` añade `-Wl,-sectcreate,__TEXT,__info_plist`: **rompe cualquier build no Apple**
  antes de compilar código. Debe ir bajo `cfg(target_os = "macos")`.
- `Cargo.toml:16-28` declara `objc2*`, `dispatch2` y `gpui-kit` como dependencias
  incondicionales. Hay que mover las de Apple a `[target.'cfg(target_os = "macos")'.dependencies]`
  y añadir las de Windows/Linux por target.
- `src/main.rs:31-33`: relanza el proceso con `Malloc=1` (workaround de WebKit macOS) y
  `main.rs:62-68` usa `std::os::unix::process::CommandExt::exec`. En Windows no existe ni el
  problema ni `exec`; debe quedar tras `cfg`.
- `src/main.rs:49-54`: el `--selftest` monta `NSApplication` y `CFRunLoop`. En Windows hará
  falta `CoInitializeEx` + bomba de mensajes (WebView2) o un bucle propio; en Linux, GTK/GLib
  si se usa WebKitGTK.
- `src/twitch/chat.rs:11,90,116,131,316-328`: self-pipe con `UnixStream` + `rustix::event::poll`.
  En Windows: `TcpStream` a loopback, `event`/`WaitForMultipleObjects` o simplemente
  `Condvar`/`mpsc` con timeout. En Linux funciona, pero `rustix::event` no compila en Windows.

### 4.2 GPU, composición y preview

`engine/compositor.rs` es el corazón y el mayor coste:

- Shaders Metal embebidos (`SHADERS`, línea 51) que escriben directamente en los planos Y y
  CbCr del buffer NV12. Es una idea **muy reutilizable**: el mismo esquema se puede hacer en
  D3D11 (dos render targets R8/R8G8) o en Vulkan/wgpu (dos texturas).
- Usa `IOSurface`/`CVPixelBuffer` como memoria compartida entre captura, compositor, preview
  y codificador. En Windows el equivalente es una textura D3D11 compartida que Media
  Foundation acepta; en Linux, superficies VAAPI/DMA-BUF. **Es el punto donde se gana o se
  pierde el rendimiento.**
- La preview usa `gpui::surface`, que **solo compila en macOS/iOS**. En Windows/Linux hay dos
  opciones:
  1. Rápida y fea: leer BGRA en CPU y pintarlo como imagen GPUI (una copia por frame; válido
     a 1080p30/60, es lo que hizo el port de Windows de la comunidad).
  2. Correcta: extender GPUI para aceptar una textura D3D11/Vulkan externa (parche del
     renderer). Es trabajo de GPUI, no de Midulive, pero es la única forma de mantener
     zero-copy en la preview.
- `ui/gpu.rs` y `engine/gpu.rs` hablan de “Metal” en textos y tipos (`Renderer::Metal`). Hay que
  neutralizar el modelo (`Renderer::Gpu { name, backend }`) y adaptar los diagnósticos.

### 4.3 Captura

`platform/capture.rs` (964 líneas) mezcla ScreenCaptureKit + AVFoundation y expone ya una API
razonable (`CaptureSession`, `ScreenStream`, `SampleHandler`, `Shareable`). El trabajo es
**implementar el mismo contrato** para:

- **Windows:** WGC para ventanas/pantalla (Win10 1903+) con DXGI Desktop Duplication como
  fallback; `CreateForWindow`/`CreateFreeThreaded`; audio del sistema con WASAPI loopback
  (process loopback en Win10 2004+ para excluir el propio audio). Enumeración de ventanas y
  monitores con `EnumWindows`/`EnumDisplayMonitors`.
- **Linux:** Wayland exige `xdg-desktop-portal` + PipeWire (`org.freedesktop.portal.ScreenCast`)
  y el usuario elige la fuente en un diálogo del sistema; guardar el *restore token*. X11
  puede usar XComposite + XShm o XDamage. El audio del sistema sale del monitor PipeWire/Pulse.
  **Aviso de producto:** en Wayland no se pueden enumerar ventanas libremente; la UX de
  “elige esta ventana” cambia y hay que asumirlo en la UI.
- La captura de cámara/micrófono en Linux también pasa por portal o V4L2 directo; en Windows,
  Media Foundation y WASAPI.

### 4.4 Codificación y muxing

- `platform/vt.rs` + `engine/video_encoder.rs`: reemplazar `CompressionSession` por una
  abstracción `VideoEncoder` con backends:
  - Windows: MFT asíncrono de Media Foundation con superficies DXGI (NVENC, Quick Sync, AMF
    suelen aparecer como MFTs de hardware); fallback H.264 software (MFT o x264).
  - Linux: VAAPI (Intel/AMD), NVENC (NVIDIA), Vulkan Video (futuro); fallback x264/x265.
  - Mantener el contrato actual: NV12, CBR/ABR, GOP alineado, keyframe bajo demanda, perfil
    H.264 y “hardware o software” (útil para Twitch Enhanced Broadcasting).
- El muxing FLV/MP4 ya es propio y portable. La única dependencia Unix es
  `recorder.rs:182` (`rustix::fs::statvfs`): en Windows usar `GetDiskFreeSpaceExW`.
- **Licencias:** x264/x265 son GPL (compatibles con este proyecto GPL-3), pero conviene
  documentarlo. AAC: Media Foundation en Windows, FFmpeg/fdk-aac en Linux; revisar patentes y
  avisos de terceros.

### 4.5 Audio

`engine/audio.rs` ya separa mezcla, resampling, limiter, voice chain y AAC. La parte de mezcla
es portable; solo cambian las entradas y el codificador:

- Windows: WASAPI (micrófono y loopback) + MFT AAC.
- Linux: PipeWire o PulseAudio (recomendado `pipewire` con fallback `pulse`), AAC vía FFmpeg
  o `fdk-aac`.
- `platform/aac.rs` expone `AacEncoder`; convertir eso en trait/backend es sencillo comparado
  con el vídeo.

### 4.6 Texto y rasterizado

`platform/text.rs` usa CoreText y `platform/ci.rs` CoreImage para rasterizar texto, imágenes,
chat y alertas. Hay dos caminos:

- **Por plataforma:** DirectWrite en Windows; Pango/HarfBuzz + fontconfig en Linux. Mantiene
  la calidad y el aspecto nativo, pero duplica rasterizado.
- **Común:** `cosmic-text` + `tiny-skia` (o Skia) para los tres sistemas, dejando macOS con su
  backend actual. Reduce trabajo futuro y unifica tests, pero cambia píxeles en macOS si se
  migra; se puede usar solo en Windows/Linux.

Recomendación: empezar por backend por plataforma (menos riesgo de regresión en macOS) y
evaluar `cosmic-text` cuando Linux esté en marcha.

### 4.7 Fuente de navegador

`platform/web.rs` envuelve WKWebView con snapshot + evaluación de JS + transparencia.

- Windows: WebView2. Para capturar sin ventana visible, hospedar el control en una ventana
  oculta y usar `CapturePreviewAsync`; inyectar CSS con `AddScriptToExecuteOnDocumentCreated`.
  Ojo: WebView2 necesita `CoInitializeEx`, un `DispatcherQueue` y el runtime instalado.
- Linux: WebKitGTK. `webkit_web_view_get_snapshot` (WebKitGTK 2.46+) o render offscreen con
  Xvfb; la transparencia y el ciclo de vida del proceso web son distintos. Alternativa:
  CEF, pero añade un Chromium enorme y rompe la filosofía “sin Electron”.
- La lógica de `engine/browser.rs` (recrear página si falla, dormir si nadie consume,
  comparar píxeles) es reutilizable; lo específico es el wrapper.

### 4.8 Segmentación (quitar fondo)

`platform/vision.rs` usa Vision. En Windows/Linux: **ONNX Runtime** (crate `ort`) con un
modelo de segmentación de persona (PP-HumanSeg, MODNet o MediaPipe Selfie Segmentation).
Windows puede usar el provider DirectML; Linux, CUDA/ROCm o CPU. El suavizado temporal de
`engine/segment.rs` es portable y debe compartirse (el port de Windows ya lo extrajo a
`matte.rs`). La máscara puede ser menor resolución; documentar la diferencia.

### 4.9 Sistema, rutas y permisos

- `logging.rs:64` escribe en `~/Library/Logs/Midulive`. Windows:
  `%LOCALAPPDATA%\Midulive\Logs`; Linux: `$XDG_STATE_HOME/midulive` o `~/.local/state/midulive`.
- `config.rs:1798` ya usa `dirs::config_dir()` (en Windows es `%APPDATA%`, en Linux
  `~/.config`); solo hay que revisar el nombre de carpeta y la migración.
- `config.rs:515-517` cae a `/tmp` para grabaciones: usar `dirs::video_dir()` y, si falla,
  `dirs::home_dir()`, nunca una ruta Unix fija.
- `config.rs:1959` crea el archivo de claves con permisos 0600 (`OpenOptionsExt`). En Windows
  no existe; usar ACL del perfil o DPAPI/Credential Manager para las claves OAuth.
- Permisos: macOS pide TCC (pantalla, cámara, micrófono). Windows no tiene prompt equivalente
  (solo Ajustes de privacidad); Linux pide permiso en el portal de pantalla. La UI de
  “conceder permiso” en Ajustes debe ser por backend.
- `ui/settings.rs:733` dice “solo en este Mac” y `:1203` habla de notificaciones de macOS;
  hay que parametrizar los textos con `tr()` o moverlos a i18n por plataforma.
- `ui/dialogs.rs:125` dice “macOS solo reproduce MP4, MOV y M4V”: en Windows/Linux el
  decodificador soporta más formatos; el mensaje debe depender del backend.
- `ui/main_view.rs:1434` lanza `/usr/bin/open -n -a Helium` para las ventanas de chat. En
  Windows: `ShellExecute`/navegador por defecto o WebView2; en Linux: `xdg-open` o el
  navegador configurado.
- `ui/mod.rs:347-351` usa `traffic_light_position` (título de macOS). GPUI lo ignora fuera de
  macOS, pero conviene revisar que no se compile con campos exclusivos y que el título se vea
  bien en Windows/Linux.
- `platform/input.rs` (botones extra del ratón) usa un event tap de CG. En Windows: hook
  `WH_MOUSE_LL`; en Linux: evdev/libinput (permisos) o XInput2. Es una función opcional:
  puede quedar deshabilitada en la primera versión.
- `platform/process.rs`: `pthread_set_qos` y `NSActivity` → `SetThreadExecutionState` y
  prioridades en Windows; D-Bus `Inhibit` en Linux. `sysctl` → WMI/`GetSystemInfo`/
  `GlobalMemoryStatusEx` en Windows y `/proc`/`/sys` en Linux (para Twitch Enhanced
  Broadcasting y diagnósticos).
- `obs_import.rs:89-98` usa `CGDisplayCopyDisplayMode`; sustituir por `EnumDisplaySettings`
  (Windows) / XRandR o `wl_output` (Linux).

## 5. Trabajo previo en la comunidad (leer antes de escribir código)

El issue [#1](https://github.com/midudev/midulive/issues/1) concentra el debate. Hay tres
propuestas y **ninguna está fusionada** (el repo solo acepta PRs de colaboradores):

| Rama | Enfoque | Fortalezas | Riesgos |
| --- | --- | --- | --- |
| [`rodrigobustamante/chore/windows-phase-0`](https://github.com/rodrigobustamante/midulive/tree/chore/windows-phase-0) | `crates/platform` con `macos/`, `stub/` y tipos neutrales; la app compila en Windows sin backend | Base ideal para Windows **y** Linux; guardia de CI; no cambia macOS | Aún sin PR; el stub puede esconder supuestos de macOS |
| [`jonathanmanchego/windows-port`](https://github.com/jonathanmanchego/midulive/tree/windows-port) | Gemelos `src/engine/windows/*` elegidos con `#[cfg_attr(windows, path = ...)]` + `crates/platform/src/windows/` | Port completo: WGC, D3D11, MF, WASAPI, DirectWrite, WebView2, segmentación, instalador y CI; 253 tests reportados en Windows 11 | Duplica módulos del motor; API paralela a la de macOS; falta validar macOS; no cubre Linux |
| [`LiliumFra/AetherCast`](https://github.com/LiliumFra/AetherCast/tree/upstream/windows-backend) | Crates independientes `windows-platform` + `portable-core` | Componentes reutilizables y pruebas parciales | No integrado con la app/GPUI; estado experimental |

Recomendación de coordinación:

1. Comentar en el issue #1 que se adopta la **fase 0 de rodrigobustamante** como base, para no
   partir el proyecto en tres.
2. Pedir a jonathanmanchego que reescriba su backend sobre esa API neutral (o hacerlo entre
   ambos). Su código es la referencia más completa de Windows.
3. Abrir issues de seguimiento por subsistema (captura, compositor, encoder, audio…) enlazando
   este documento, para que Linux no quede fuera otra vez.

**Licencia y marca:** GPL-3 con términos adicionales (`NOTICE.md`): cualquier fork debe decir
“Based on Midulive by midudev” en Acerca de y usar nombre/icono propios (`TRADEMARKS.md`). Los
ports comunitarios no deben distribuir binarios con la marca original sin permiso. Las
credenciales OAuth son de cada fork (`.env.local`), no del proyecto.

## 6. Estrategias evaluadas

| Estrategia | Qué implica | Veredicto |
| --- | --- | --- |
| **A. Backends por SO dentro de `crates/platform`** (recomendada) | Mantener el motor y la UI; implementar captura/composición/encode/audio/texto/web/segmentación por plataforma detrás de una API neutral | Mejor equilibrio: reutiliza el 60 % del código, mantiene rendimiento y no rompe macOS |
| B. Stack común `wgpu` + FFmpeg | Reescribir compositor en wgpu y usar FFmpeg para captura/encode/decode en los tres sistemas | Rápido para Linux, pero cambia el modelo zero-copy, añade FFmpeg (rompe la filosofía del README) y arriesga regresiones en macOS |
| C. Envolver libobs/OBS | Usar las librerías de OBS | GPL-2-only incompatible con GPL-3, reescritura de UI y productos; descartado |
| D. Tauri/Electron para la UI | Reutilizar web | Pierde el rendimiento nativo que es la propuesta de valor; descartado |

Dentro de A hay una decisión temprana: **¿se comparte el compositor o se hace uno por
plataforma?** El shader actual (dos planos NV12) se traduce bien a D3D11 y a Vulkan. Merece la
pena un `Compositor` neutral con backends `metal`, `d3d11` y `vulkan`, en vez de tres
compositores completos. El resto (captura, encode, audio) sí son backends separados.

## 7. Plan por fases

Las estimaciones suponen **1 persona senior en Rust/gráficos a tiempo completo**, con acceso a
hardware real (Mac Apple Silicon, PC con NVIDIA/Intel/AMD y una distro Linux con Wayland y
X11).

### Fase 0 — API neutral y compilación multiplataforma (1–2 semanas)

- Mover todo `objc2*` que aún vive en `src/` a `crates/platform`; dejar en el motor solo tipos
  neutrales (`PixelBuffer`, `Display`, `VideoSessionConfig`, `GpuImage`…).
- `crates/platform` con `macos/` (código actual reorganizado), `stub/` (devuelve
  `Unsupported`) y `cfg(target_os)` para elegir backend. Tests del stub en macOS (como hace
  la rama de rodrigo) para que no se pudra.
- `build.rs` y flags de enlazador bajo `cfg`; dependencias por target en `Cargo.toml`.
- Rutas de log/config/grabaciones, permisos 0600, `statvfs`, self-pipe del chat y `open` con
  equivalentes por SO.
- CI matrix macOS/Windows/Ubuntu con `cargo check`, `clippy`, `fmt` y tests de lógica; guardia
  que prohíba `objc2`, `std::os::unix` y `rustix::event` en `src/` fuera de `cfg(macos)`.

**Criterio de aceptación:** `cargo check` verde en los tres SO; macOS con tests verdes y mismo
rendimiento; en Windows/Linux la app abre la UI, configura escenas y muestra “captura no
disponible” sin panic.

### Fase 1 — Windows: vídeo (2–3 semanas)

> Captura GDI primero (§16) y WGC después (§21), frames en CPU y H.264 por
> software.

- Tipos de frame respaldados por textura D3D11 + CPU readback para preview.
- Captura WGC (pantalla/ventana) y DXGI fallback; selección de monitores/ventanas.
- Compositor D3D11 con shaders portados de Metal (NV12, máscaras, bordes, sombras, recorte).
- Codificador MF: H.264/HEVC hardware y H.264 software; keyframes, CBR/ABR, perfiles.
- `--selftest` funcionando: compone, codifica, graba y emite a un RTMP local.

**Aceptación:** 1080p30 y 1080p60 estables, preview en vivo, grabación MP4 reproducible,
multistream a dos destinos, uso de GPU visible en la barra de estado.

### Fase 2 — Windows: audio, cámara y archivos (1–2 semanas)

- WASAPI micrófono + loopback del sistema (excluyendo el audio propio).
- AAC con Media Foundation; límites de bitrate reflejados en Ajustes.
- Cámara y archivos de vídeo con Media Foundation Source Reader.
- Mezcla, resampling y voice chain actuales sin cambios.

**Aceptación:** labios sincronizados, sin deriva en 2 h, cambio de dispositivo en caliente.

### Fase 3 — Windows: fuentes y acabado (1–2 semanas)

- DirectWrite para texto, cuenta atrás, chat y alertas.
- WebView2 offscreen con transparencia y CSS inyectado.
- Segmentación con Windows ML/ONNX (PP-HumanSeg) y suavizado compartido.
- Botones extra del ratón, energía, hardware info, instalador Inno Setup, icono y CI de release.

**Aceptación:** paridad funcional con macOS salvo limitaciones documentadas; zip + instalador
por usuario; `cargo test` verde en `windows-latest`.

### Fase 4 — Linux: núcleo (3–4 semanas)

- Captura X11 (XComposite/XShm) y Wayland (portal + PipeWire), con restore token.
- Compositor Vulkan (wgpu o ash) con el mismo shader; preview por readback primero,
  DMA-BUF después.
- VAAPI/NVENC con fallback x264; audio PipeWire/Pulse + AAC.
- `--selftest` y grabación MP4/FLV.

**Aceptación:** X11 y GNOME/KDE Wayland; 1080p30 estable; selección de pantalla/ventana clara.

### Fase 5 — Linux: fuentes y acabado (2–3 semanas)

- Texto con Pango/HarfBuzz (o `cosmic-text`), WebKitGTK, ONNX Runtime, GPU stats, energía.
- Paquetes: AppImage + `.deb` + `.rpm` + Flatpak (portal obligatorio), `.desktop`, iconos.
- Wayland: documentar limitaciones de enumeración de ventanas y audio del sistema.

### Fase 6 — Endurecimiento y release (2–4 semanas)

- Directos de 8 h, recuperación de dispositivos/destinos, fuga de memoria, latencia.
- Matriz de GPU (NVIDIA/AMD/Intel, iGPU), VM sin aceleración, pantallas HDR/4K.
- Documentación de instalación/desarrollo por SO; licencias de terceros regeneradas.
- Firma: macOS ya existe; Windows SmartScreen (certificado opcional); Linux sin firma.

## 8. Diseño propuesto para `crates/platform`

La rama de fase 0 ya propone una forma muy razonable; esta es la versión que recomiendo
consolidar:

```text
crates/platform/src/
  lib.rs            # elige backend; reexporta API neutral
  types.rs          # PixelFormat, ColorMatrix, Display, Codec, VideoSessionConfig…
  frame.rs          # PixelBuffer/GpuImage neutral (textura o buffer CPU)
  capture.rs        # CaptureSession, ScreenStream, SampleHandler, permissions
  encode.rs         # trait VideoEncoder + VideoSession
  audio.rs          # trait AudioCapture/AudioEncoder
  render.rs         # compositor neutral, preview surface, text draw
  draw.rs           # rasterizado (texto/imágenes) y PNG
  media.rs          # decode de archivos de vídeo
  web.rs            # página web offscreen
  segment.rs        # máscara de persona
  input.rs          # botones extra (opcional por SO)
  system.rs         # rutas, energía, QoS, hardware, CPU/mem, disco
  net.rs            # utilidades de sockets (self-pipe del chat)
  macos/            # implementación actual, movida sin cambios
  windows/          # WGC, D3D11, MF, WASAPI, DirectWrite, WebView2, ONNX
  linux/            # X11/PipeWire, Vulkan, VAAPI, PipeWire, Pango, WebKitGTK, ONNX
  stub/             # resto: devuelve Unsupported y permite compilar
```

Reglas:

- Nada de `objc2`, `std::os::unix` ni APIs de un SO en `src/`; solo en el backend.
- `stub` debe implementar **todo** el contrato, aunque devuelva `Unsupported`, y compilarse
  también en macOS bajo test para que no se pudra.
- Los tipos neutrales no deben ser más estrictos en `Send`/`Sync` que el stub (si no, código
  que compila en Windows falla en macOS). La rama de fase 0 ya tiene un test para eso.
- La app sigue con `#![forbid(unsafe_code)]`; todo FFI queda en `crates/platform/<so>/`.
- Efectos medibles: macOS no debe cambiar píxeles ni rendimiento en la fase 0.

## 9. Backend Windows: mapa de APIs

| Necesidad | API recomendada | Crate/notas |
| --- | --- | --- |
| Ventanas y pantallas | `EnumWindows`, `EnumDisplayMonitors`, `GetWindowTextW` | `windows` 0.62 |
| Captura | Windows.Graphics.Capture (`GraphicsCaptureItem`, `Direct3D11CaptureFramePool`) | `windows` con Win32/Graphics/Capture; requiere Win10 1903+ |
| Fallback captura | DXGI Desktop Duplication | `IDXGIOutputDuplication` |
| GPU/composición | Direct3D 11 (o 12) + shaders HLSL | `windows`; MSVC + Windows SDK |
| Texto | DirectWrite + Direct2D | `windows` |
| Vídeo | Media Foundation: `IMFTransform`/MFT asíncrono, `IMFDXGIDeviceManager` | hardware NVENC/QSV/AMF como MFT |
| Fallback vídeo | x264 (GPL) | compilar con NASM; o MFT software |
| Audio | WASAPI (`IAudioClient3`, loopback, process loopback) | `windows` |
| AAC | Media Foundation AAC MFT | límite práctico ~192 kbps |
| Cámara/archivos | MF Source Reader / `IMFSourceReader` | — |
| Web | WebView2 (`ICoreWebView2`, `CapturePreview`) | runtime WebView2; `webview2-com` o `windows` |
| Segmentación | Windows ML / ONNX Runtime con DirectML | modelo PP-HumanSeg (Apache-2.0) |
| GPU stats | PDH `GPU Engine` o contadores DXGI | — |
| Energía | `SetThreadExecutionState` | — |
| Ratón extra | `SetWindowsHookEx(WH_MOUSE_LL)` | — |
| Rutas | `%APPDATA%`, `%LOCALAPPDATA%`, `%USERPROFILE%\Videos` | `dirs` ya lo resuelve |
| Empaquetado | zip portable + Inno Setup (por usuario) o MSIX | `scripts/package.ps1` |

## 10. Backend Linux: mapa de APIs

| Necesidad | API recomendada | Notas |
| --- | --- | --- |
| Captura Wayland | xdg-desktop-portal `ScreenCast` + PipeWire | diálogo del sistema; guardar restore token |
| Captura X11 | XComposite + XShm (o XDamage) | funciona en XWayland con limitaciones |
| Ventanas/monitores | XRandR, `wl_output`; en Wayland no hay enumeración libre | asumir selector del portal |
| GPU/composición | Vulkan (wgpu o ash) | shader portado del Metal; validar en iGPU |
| Preview | readback BGRA → GPUI; después DMA-BUF | GPUI no acepta texturas externas hoy |
| Vídeo | VAAPI (Intel/AMD), NVENC (NVIDIA), Vulkan Video | fallback x264/x265 |
| Audio | PipeWire (recomendado) o PulseAudio | monitor de salida para audio del sistema |
| AAC | FFmpeg (libavcodec) o `fdk-aac` | revisar licencias/patentes |
| Cámara | V4L2 (`v4l`/`nokhwa`) o portal | permisos por sesión |
| Vídeo archivo | FFmpeg o GStreamer | GStreamer encaja con WebKitGTK |
| Texto | Pango/HarfBuzz + fontconfig, o `cosmic-text` | — |
| Web | WebKitGTK 4.1+ (`webkit_web_view_get_snapshot`) | requiere GTK/GLib; Flatpak |
| Segmentación | ONNX Runtime (CUDA/ROCm/CPU) | mismo modelo que Windows |
| GPU stats | NVML, sysfs (`amdgpu`), `intel_gpu_top` | — |
| Energía | D-Bus `org.freedesktop.login1.Manager.Inhibit` | — |
| Ratón extra | evdev/libinput (permisos) o XInput2 | opcional en v1 |
| Paquetes | AppImage, `.deb`, `.rpm`, Flatpak | Flatpak necesita portal y permisos |

## 11. Tareas transversales (no olvidar)

- **Rutas y migración:** conservar compatibilidad con perfiles existentes en macOS; en
  Windows/Linux crear carpeta propia y no mezclar mayúsculas.
- **Secretos:** `.env.local` solo en build; claves OAuth en archivo 0600 (macOS/Linux). En
  Windows, DPAPI/Credential Manager o ACL del perfil.
- **Portapapeles interno** (`ui/clipboard.rs`) es lógica pura: no toca el portapapeles del
  sistema. No hay trabajo.
- **Self-pipe del chat:** sustituir `UnixStream::pair` por una abstracción `Waker` (socket
  loopback o `event`) y `poll`/`WaitForMultipleObjects`; los tests de chat ya existen.
- **Notificaciones y textos:** revisar `settings.rs`, `dialogs.rs`, `gpu.rs`, `live_panel.rs`
  y `about.rs` para no decir “Mac” en Windows/Linux.
- **Atajos:** GPUI usa `Cmd` en macOS; en Windows/Linux deben ser `Ctrl` (el port de Windows
  ya lo hizo). Revisar el mapa de acciones.
- **Tema/ventana:** `TitleBar` y `traffic_light_position`; en Windows/Linux usar decoración
  nativa o el título de GPUI. En Windows, el arrastre y los botones de la barra
  dibujada ya funcionan; ver la sección 22.
- **Tests visuales:** si se añaden snapshots de píxeles, guardar baseline por plataforma; no
  comparar píxeles de Metal con D3D/Vulkan.
- **Rendimiento:** objetivo de paridad: 1080p30 con <10 % de CPU en un equipo medio, 1080p60
  con hardware; la preview puede costar una copia CPU al principio, pero el pipeline de
  emisión no debe pasar por CPU.
- **Licencias:** regenerar `THIRD_PARTY_LICENSES.md` con `cargo-about` al añadir crates y
  modelos; mantener `NOTICE.md`/`TRADEMARKS.md`.
- **CI de release:** macOS sigue firmando/notarizando; Windows y Linux generan artefactos sin
  firma (o con certificado propio) y checksums. Los workflows actuales son bash/macOS.

## 12. Riesgos principales

| Riesgo | Impacto | Mitigación |
| --- | --- | --- |
| Zero-copy distinto en cada SO | El rendimiento se degrada y el objetivo “ligero” se pierde | Empezar con readback solo en preview; mantener emisión en GPU con texturas compartidas |
| Wayland no permite enumerar ventanas | La UX de fuentes de ventana no es igual | Usar el selector del portal y documentarlo; X11 como opción avanzada |
| Fragmentación de codificadores (NVENC/QSV/AMF/VAAPI) | Bugs por driver y por GPU | Matriz de pruebas, detección de capacidades y fallback software |
| GPUI en Windows/Linux es joven | Fallos de UI/teclado/preview | Fijar versión, tests de UI en CI y parches mínimos documentados |
| AAC y códecs con patentes | Distribución legal | Preferir codificadores del sistema; documentar licencias |
| Tres ports comunitarios en paralelo | Trabajo duplicado y conflictos | Acordar fase 0 única en el issue #1; repartir por subsistema |
| Sin hardware de prueba | No se valida de verdad | Exigir pruebas en equipos reales antes de fusionar |
| Regresión en macOS | Se rompe lo que ya funciona | Fase 0 sin cambios de comportamiento; CI macOS obligatorio en cada PR |

## 13. Primeros 10 PRs concretos

1. `build: gate macOS linker args and split dependencies by target` (`build.rs`, `Cargo.toml`).
2. `refactor(platform): neutral types + cfg macos/stub backend` (base de la fase 0).
3. `refactor(engine): move remaining objc2 out of src` (compositor, devices, browser, media,
   segment, video_encoder, sys).
4. `refactor(system): cross-platform paths, logs, 0600, free space, hardware info`.
5. `refactor(net): replace UnixStream self-pipe with a portable waker`.
6. `ci: add windows-latest and ubuntu matrix; forbid Apple APIs outside macos backend`.
7. `feat(platform/windows): WGC + DXGI capture`.
8. `feat(platform/windows): D3D11 NV12 compositor + preview readback`.
9. `feat(platform/windows): Media Foundation H.264/HEVC + WASAPI + AAC`.
10. `feat(platform/windows): DirectWrite + WebView2 + ONNX segmentation + packaging`.
11. (siguiente) `feat(platform/linux): X11/PipeWire capture + Vulkan compositor + VAAPI`.

Cada PR debe compilar en los tres SO y no cambiar la salida de macOS (tests + una captura de
referencia manual).

## 14. Cómo verificar la fase 0

Una vez instalado Rust (en Windows: `winget install Rustlang.Rustup`, toolchain MSVC + Visual
Studio Build Tools con “Desktop development with C++”; en Linux: `rustup` + dependencias de
GPUI: `libxkbcommon`, `libwayland-dev`, `libx11-xcb-dev`, `libvulkan-dev`, `libssl-dev`):

```sh
cargo check --workspace
cargo test --workspace
cargo check --workspace --target x86_64-pc-windows-msvc   # desde Windows
cargo check --workspace --target x86_64-unknown-linux-gnu # desde Linux
```

En Windows sin Visual Studio, el toolchain `stable-x86_64-pc-windows-gnu` basta para la
capa de plataforma y para comprobar el binario. Para compilar el binario completo hacen
falta además gcc y nasm (WinLibs), CMake y `CC=gcc`, porque `aws-lc-sys` compila C; es la
combinación que se usó para verificar esta fase 0.

En macOS, además: `cargo test --workspace` y una emisión de prueba con
`cargo run --release -- --selftest --secs 5 rtmp://127.0.0.1:1935/live` antes y después de
cada PR de la fase 0, comparando CPU y fps.

## Apéndice: inventario de acoplamiento (archivo:línea)

- `build.rs:13` — `-Wl,-sectcreate` (macOS).
- `Cargo.toml:16-28` — dependencias Apple incondicionales.
- `src/main.rs:31-33` — relanzar con `Malloc=1`; `:49-54` `NSApplication`/`CFRunLoop`;
  `:62-68` `CommandExt::exec`.
- `src/logging.rs:64` — `~/Library/Logs`.
- `src/config.rs:515-517` — fallback `/tmp`; `:1798` `dirs::config_dir`; `:1959` permisos 0600.
- `src/twitch/chat.rs:11,90,116,131,316-328` — `UnixStream` + `rustix::event::poll`.
- `src/engine/recorder.rs:182` — `rustix::fs::statvfs`.
- `src/engine/compositor.rs:19-49,51` — Metal/CoreImage/CoreGraphics y shaders.
- `src/engine/video_encoder.rs:7-13` — VideoToolbox/CoreMedia.
- `src/engine/audio.rs:559-581` — AAC de AudioToolbox.
- `src/engine/devices.rs:7-17,273-293,332-403,566` — ScreenCaptureKit/AVFoundation/TCC.
- `src/engine/browser.rs:14-17` — WKWebView.
- `src/engine/media.rs:7-9` — AVAssetReader.
- `src/engine/segment.rs:8-9` — Vision.
- `src/engine/gpu.rs:7,77-86,102-104` — IOKit/NSProcessInfo.
- `src/engine/enhanced.rs:93-95,118-119,355-360` — sysctl.
- `src/engine/core.rs:1737-1742` — NSActivity.
- `src/engine/sys.rs:30-36` — CVPixelBuffer.
- `src/obs_import.rs:89-98` — CGDisplay.
- `src/ui/mod.rs:347-351` — titlebar con traffic lights.
- `src/ui/main_view.rs:1434` — `/usr/bin/open` + Helium.
- `src/ui/settings.rs:733-734,1015-1016,1203-1204` — textos “Mac”.
- `src/ui/dialogs.rs:125-126,200` — textos/formatos macOS y nombres de pantalla.
- `vendor/gpui-pre/src/elements/surface.rs:5-41,106-118` — preview solo macOS/iOS.
- `crates/platform/src/lib.rs:4-33` — crate completa de macOS.

## 15. Fase 0: estado de esta rama

Base: `rodrigobustamante/chore/windows-phase-0` (29 commits, 4 por detrás de `main`)
integrada con un merge real sobre `v0.2.0`. Los conflictos se resolvieron conservando
la función de ocultar notificaciones de macOS.

### Estructura

- `crates/platform/src/macos/` — todo el backend Apple, movido sin cambios funcionales.
- `crates/platform/src/stub/` — contrato completo que devuelve `Unsupported` o vacío.
- `crates/platform/src/types.rs` — tipos neutrales (`PixelFormat`, `StreamOptions`,
  `StreamTarget`, `Display`, `HardwareInfo`…).
- `src/` ya no importa `objc2*`, `dispatch2` ni `rustix`; sólo usa `platform::*`.

### Correcciones añadidas al integrar

- `StreamOptions.hide_notifications` pasa a los tipos neutrales: macOS sigue filtrando
  el Centro de notificaciones y el stub lo ignora.
- `main.rs`: el relanzamiento con `Malloc=1` y `exec` queda sólo en macOS (antes también
  se ejecutaba en Linux).
- `config.rs`: la carpeta temporal por defecto usa `std::env::temp_dir()`, no `/tmp`.
- `logging.rs`: documenta la ruta de registros por sistema.
- `stub/system.rs`: `log_dir()` devuelve `%LOCALAPPDATA%\Midulive\Logs` en Windows y
  `$XDG_STATE_HOME/midulive/logs` en Linux; `open_urls()` abre con `rundll32`/`xdg-open`.
- `platform::system::open_urls()`: macOS mantiene Helium; `src/` ya no invoca
  `/usr/bin/open` directamente.
- `platform::system::app_running()`: `pgrep` en macOS/Linux y `tasklist` en Windows
  (antes `obs_import` llamaba a `pgrep` también en Windows).
- Atajos: `Cmd` en macOS y `Ctrl` en Windows/Linux, tanto en los `KeyBinding` como en
  las etiquetas de la interfaz.
- `enhanced.rs`: el informe a Twitch usa el nombre y la arquitectura reales del sistema.

### Verificado en esta máquina (Windows 11, sin Visual Studio)

- `cargo check -p midulive-platform` y `cargo test -p midulive-platform` con el
  toolchain `stable-x86_64-pc-windows-gnu` (MinGW autocontenido): 15 tests OK.
- `cargo check -p midulive-platform --all-targets --target x86_64-apple-darwin`: el
  backend de macOS compila (type-check) desde Windows.
- `cargo check -p midulive-platform --all-targets --target x86_64-unknown-linux-gnu`:
  el stub de Linux compila.
- `cargo check -p midulive --bins --all-targets` en Windows: la app completa, con el
  stub, pasa el type-check.
- `cargo test -p midulive --bins` en Windows (gcc de WinLibs y CMake portátiles para
  `aws-lc-sys`): **211 tests OK**, 9 ignorados, 0 fallos.
- `rustfmt --check` sobre los archivos tocados: sin errores de sintaxis.
- **No verificado:** macOS en hardware real (sólo type-check del backend) ni el runtime
  de Windows/Linux: con el stub no hay captura, composición, codificación, audio ni web.

### Lo que falta para cerrar la fase 0

1. CI en verde en los tres sistemas (el workflow ya está en `.github/workflows/ci.yml`).
2. `cargo run -- --selftest` en macOS antes y después, comparando CPU y fps.
3. Mover a la capa de plataforma lo que aún menciona macOS en la UI (textos de Ajustes,
   `Renderer::Metal` en diagnósticos). No bloquea compilar.
4. Abrir el PR en `midudev/midulive` (sólo colaboradores) o publicarlo como fork con
   `NOTICE.md` y `TRADEMARKS.md`.

## 16. Fase 1 (Windows: vídeo)

Estado: **captura WGC con reserva GDI (§21), compositor Direct3D 11 y codificador
H.264 por software de Media Foundation**. La app compila, compone y graba un MP4 en
Windows 11 con `stable-x86_64-pc-windows-gnu`; el directo completo todavía no por el
audio (fase 2) y por el MFT de hardware (siguiente paso).

### Lo implementado

- `crates/platform/src/windows/frame.rs` — frames en CPU (`PixelBuffer`/`BufferPool`):
  BGRA, NV12 de vídeo y de rango completo, y gris. Planos con stride, bloqueo de
  lectura/escritura, igualdad por identidad (`Arc::ptr_eq`), `id()` para cachear
  texturas y liberación de buffers ociosos. La reducción BGRA por caja vive aquí y la
  comparten captura y codificador.
- `crates/platform/src/windows/capture.rs` — monitores (`EnumDisplayMonitors`,
  `EnumDisplaySettingsW`) y ventanas (`EnumWindows`, ruta del proceso); captura GDI
  (`BitBlt`/`GetDIBits`, `PrintWindow` para ventanas) a BGRA, cursor con `DrawIconEx`,
  reducción al lienzo, salida BGRA o NV12 y modo sólo audio. El `display_uuid` es el
  nombre GDI (`\\.\DISPLAYn`), que es lo que guardan OBS import y `display.resolve`.
- `crates/platform/src/windows/encode.rs` — `VideoSession` sobre el MFT H.264 por
  software (`CLSID_MSH264EncoderMFT`), con hilo propio, COM MTA y `MFStartup`;
  conversión BGRA→NV12 BT.709 de rango limitado y reescalado si el frame no mide lo
  mismo que el lienzo; salida normalizada a AVCC con `avcC` en los keyframes.
- `crates/platform/src/windows/system.rs` — versión, CPU, núcleos físicos, memoria,
  energía, locale, rutas, disco, instancias en marcha y apertura de URLs.
- `crates/platform/src/windows/render.rs` — compositor Direct3D 11 completo (ver abajo).

### Compositor Direct3D 11

- Dispositivo por hardware con WARP de reserva; se publican el nombre del adaptador y
  su LUID (`Gpu::name()`/`registry_id()`) para los diagnósticos de la UI.
- Shaders HLSL portados del MSL de macOS: `layer_vertex`/`layer_fragment` (color, BGRA,
  NV12, máscara de persona, recorte redondeado, borde, sombra, P3 y conversión al
  espacio del destino) y `box_vertex`/`box_fragment` (reducción por cajas). Se compilan
  al preparar la GPU con `D3DCompile` en dos constant buffers: 144 bytes de
  `QuadUniforms` y 16 de la reducción.
- El destino NV12 son dos texturas: `R8_UNORM` para Y (`w×h`) y `R8G8_UNORM` para CbCr
  (`w/2×h/2`). Cada capa se dibuja dos veces, una por plano, cambiando
  `modes[2]` (1 = Y, 2 = CbCr); el *blend* premultiplicado (`ONE`/`INV_SRC_ALPHA`), el
  sampler lineal con clamp y el triángulo sin búfer de vértices completan el pase.
- Las fuentes de la CPU se suben a textura al dibujarlas (BGRA a `B8G8R8A8_UNORM`, NV12
  a `R8`/`R8G8`, máscara a `R8`) y se conservan hasta `complete`. Con
  `QuadSource::Rendered` se reutilizan los planos dibujados antes en el mismo envío:
  así funcionan las transiciones y el preview encadenado sin copias intermedias.
- Reducción fuerte: si una capa reduce más de 2,5×, antes se pasa por `box_fragment`
  (potencia de 2, hasta 2×) y se guardan hasta 6 texturas reducidas para los frames
  siguientes.
- Readback NV12 con texturas *staging* `R8`/`R8G8` y `Map` en `complete`; se conservan
  una o dos entradas por tamaño para no recrear las de salida y preview en cada frame.
- Texturas de destino cacheadas por `PixelBuffer::id()` (8 entradas) y liberadas en
  `release_unused`; `TargetPlanes` mantiene vivos los planos entre pases del envío.
- `load_image`/`image_size` siguen devolviendo `None`: falta la decodificación WIC. Por
  eso `--snapshot` todavía no guarda PNG en Windows.

### Decisiones de plataforma

- `platform::render_api()`, `encoder_api()` y `audio_api()` devuelven el nombre real
  del backend («Direct3D 11», «Media Foundation»…) para la UI y los registros.
- `RecordCodec` por defecto: HEVC en macOS y H.264 en Windows/Linux, porque Media
  Foundation todavía no codifica HEVC en esta fase. HEVC sigue disponible en macOS.
- Sin AAC (`audio_available()` es falso) la sesión sigue sólo con vídeo y el MP4 se
  escribe sin pista de sonido, en vez de fallar la emisión o la grabación. Desde la
  fase 2 esto ya no ocurre en Windows: allí `audio_available()` es verdadero.
- El estado del compositor pasa de `Renderer::Metal` a `Renderer::Native`, con el
  nombre del adaptador y la API del sistema.

### Decisiones del codificador

- El MFT y sus interfaces COM no salen del hilo `midulive-encode`: la sesión envía
  comandos por `mpsc` y los resultados llegan al callback desde ese mismo hilo. Así se
  respeta la afinidad de hilo de COM sin exigir `Send` a las interfaces.
- `MF_LOW_LATENCY` se fija antes de negociar los tipos: sin él, el codificador retiene
  ~16 frames y un directo tendría medio segundo de latencia. Con él entrega un frame por
  envío y conserva el PTS de la muestra (el DTS es igual porque no hay frames B).
- Los SPS/PPS no van en el flujo: se guardan y se emiten como registro `avcC` junto al
  keyframe, igual que VideoToolbox en macOS. El parser acepta Annex B y AVCC.
- `warm_up` codifica un frame con PTS negativo y descarta su salida; el primer envío
  real vuelve a forzar keyframe.
- `HardwarePreference::Require` cae hoy a software: `is_hardware()` devuelve
  `Some(false)`, la interfaz lo marca como «en la CPU» y el registro avisa. Los MFT de
  hardware (NVENC/QSV/AMF) son asíncronos y llegan en el siguiente paso.
- HEVC devuelve `Unsupported`; el AAC va aparte, en la fase 2 (§17).
- Se exigen dimensiones pares. Probado con 320×240, 640×360 (no múltiplo de 16) y
  1920×1080: el MFT no necesita padding.

### Verificado en esta máquina (Windows 11, MinGW)

- `cargo check --workspace --all-targets`: limpio.
- `cargo clippy -p midulive-platform --all-targets -- -D warnings`: limpio.
- `cargo test -p midulive-platform`: **46 tests OK**, incluida captura real de pantalla
  a 640×360, codificación a 1080p y 360p, keyframes forzados con `ICodecAPI`,
  comprobación de `avcC`/PTS y **11 tests del compositor D3D11**: color sólido BT.709 de
  rango limitado, `clear` BT.601 de rango completo, origen BGRA, origen NV12, planos
  `Rendered` en el mismo envío, reducción fuerte reutilizada y salida + preview.
- `cargo test -p midulive --bins`: **211 tests OK**, 9 ignorados.
- `cargo test -p midulive-platform --lib encode`: **12 tests OK**, incluida codificación
  H.264 por software y el intento de hardware (NVENC/QSV/AMF) con fallback a software
  si el MFT de hardware no acepta los tipos de entrada.
- `--selftest --software --secs 2`: **exit 0** sobre una RTX 4060 Ti (D3D11): 31 fps
  compuestos, 43 frames H.264 y MP4 con `ftyp`/`moov`/`avc1` en
  `%TEMP%\midulive-selftest`. Captura GDI y MFT por software van en CPU (≈21 fps
  codificados en 2 s); el `--snapshot` PNG ya se guarda con WIC/Direct2D (§20).
- **No verificado:** directo RTMP completo, regresiones en macOS (sólo type-check del
  backend). El MFT de hardware se implementó con fallback a software: si no hay MFT de
  hardware compatible o no acepta los tipos NV12 de entrada, se usa el MFT por software
  sin cambiar la API. El audio WASAPI + AAC se verificó aparte (§17),
  las imágenes y el dibujo en §19–§20 y la captura WGC/DXGI/GDI en §21.

### Lo que falta para cerrar la fase 1

1. Captura WGC (pantalla/ventana): hecho (§21), con reserva DXGI Desktop Duplication
   y GDI; faltan los frames respaldados por textura compartida, para no subir cada
   frame de la CPU.
2. MFT de hardware (NVENC/QSV/AMF): implementado con `MFTEnumEx` + `IMFActivate`
   y fallback al MFT por software si el hardware no acepta los tipos de entrada.
   HEVC sin hardware sigue devolviendo `Unsupported`.
3. Imágenes por WIC para `load_image`/`image_size`: hecho (§19). `draw::write_png`
   ya escribe el `--snapshot` (§20).
4. Audio WASAPI + AAC: hecho en la fase 2 (§17).
5. Sustituir los textos y diagnósticos que aún nombran Metal/VideoToolbox en la UI de
   Windows (los del codificador, el compositor y el audio ya usan `platform::*_api()`).

## 17. Fase 2 (Windows: audio con WASAPI y AAC)

### Lo implementado

- `crates/platform/src/windows/audio.rs` (nuevo): enumeración de micrófonos y captura
  con WASAPI en modo compartido.
  - `IMMDeviceEnumerator` + `IMMDeviceCollection` con `DEVICE_STATE_ACTIVE`;
    `PKEY_Device_FriendlyName` para el nombre visible y `IMMDevice::GetId` como
    identificador estable (el mismo que guarda la configuración).
  - Micrófono (`eCapture`, endpoint pedido o predeterminado) y audio del sistema
    (`eRender` + `AUDCLNT_STREAMFLAGS_LOOPBACK`).
  - `IAudioClient`/`IAudioCaptureClient` en un hilo propio (`midulive-wasapi`), igual
    que el resto de la capa: los objetos COM no cruzan de hilo.
  - Conversión a `F32Planar` estéreo desde el formato del mezclador del sistema:
    float32, PCM 16/24/32 y mono duplicado a los dos canales.
  - `start`/`stop` del cliente según `running`, para que la pausa de cámara/micrófono
    del motor no cierre el dispositivo; `stop`/`Drop` cierran y esperan al hilo.
  - `device_connected()` vuelve a enumerar el endpoint (no comparte el `IMMDevice`
    entre hilos) y `AudioBlock.rate` lleva la frecuencia real del dispositivo; el
    mezclador ya remuestrea a 48 kHz.
  - El loopback sigue al dispositivo de salida predeterminado: cada segundo se
    consulta `GetDefaultAudioEndpoint(eRender, eConsole)` y, si cambió (auriculares
    conectados, otro altavoz…), se reabre el cliente WASAPI sobre el nuevo endpoint
    sin reiniciar la captura del motor. Si el nuevo no se puede abrir,
    `AudioSource::stopped_by_system()` reporta el código y `ScreenStream` pide
    reabrir la captura entera.
- `CaptureSession` de Windows: el micrófono usa WASAPI. La cámara sigue devolviendo
  `None` (Media Foundation, fase de vídeo de dispositivos).
- `ScreenStream` con `StreamTarget::SystemAudio`: arranca el loopback y mantiene el
  hilo de captura publicando frames negros para que el motor siga vivo.
- `crates/platform/src/windows/encode.rs`: `AacEncoder` real con el MFT
  `AACMFTEncoder` de Media Foundation.
  - Entrada PCM 16 bits intercalado y salida `MFAudioFormat_AAC` con
    `MF_MT_AAC_PAYLOAD_TYPE = 0` (AAC crudo, sin ADTS), que es lo que esperan
    `flv::audio_frame_track` y el grabador.
  - `frames_per_packet` = 1024; `ProcessInput`/`ProcessOutput` por bloque y
    `MF_E_TRANSFORM_NEED_MORE_INPUT`/`MF_E_BUFFERTOOSMALL`/`STREAM_CHANGE` tratados.
  - Remuestreo lineal propio cuando `output_rate != sample_rate` (por ejemplo,
    Instagram a 44,1 kHz): se acumula PCM y se emite un paquete por bloque de salida;
    `encode` devuelve `None` mientras acumula.
  - `leading_frames()` = 1024 para compensar el cebo del codificador; `reset()` vacía
    el MFT y el remuestreador; `Drop` suelta el MFT antes de `MFShutdown`.
- `platform::audio_available()` devuelve verdadero en Windows; la rama sin audio del
  motor queda sólo para Linux.

### Decisiones

- El loopback de un endpoint inactivo no entrega ni silencio. Si pasan 30 ms sin
  paquetes, el hilo genera bloques de silencio de 20 ms a la frecuencia del mezclador:
  así el audio del sistema nunca se considera «parado» y el PTS no se rompe.
- El MFT de AAC se crea en el hilo del motor pero se usa desde el hilo del mezclador;
  los MFT en proceso son libres de hilos y el acceso está serializado con `&mut self`.
  Se añade `unsafe impl Send` con esa justificación.
- El micrófono concreto que ya no está cae al predeterminado (igual que macOS); una
  cámara concreta no cae a otra. La cámara todavía no se abre en Windows.
- `audio_rate()` de cada destino sigue decidiendo la frecuencia: 48 kHz para casi
  todos, 44,1 kHz para Instagram, y el remuestreo vive en el codificador.
- El seguimiento del predeterminado del loopback es un sondeo de 1 s dentro del hilo
  de WASAPI (mismo estilo que `device_connected`), no un callback
  `IMMNotificationClient`: implementar esa interfaz COM exigiría vtables a mano y
  rompería `#![forbid(unsafe_code)]`. El cambio de dispositivo salió bien no toca la
  captura; si falla, se degrada a la reapertura del motor.

### Verificado en esta máquina (Windows 11, MinGW)

- `cargo check --workspace --all-targets`: limpio.
- `cargo clippy -p midulive-platform --all-targets -- -D warnings`: limpio.
- `cargo test --workspace`: **211 tests de la app** (9 ignorados) y **52 de
  plataforma**, entre ellos:
  - `encodes_aac_silence` y `aac_resamples_to_44k`: el MFT AAC emite paquetes no
    vacíos a 48 y a 44,1 kHz.
  - `devices_are_enumerable_without_panicking`, `captures_microphone_blocks` y
    `captures_system_loopback_blocks`: enumeración real del micrófono, apertura del
    endpoint y bloques `F32Planar` del micrófono y del loopback (si la máquina tiene
    dispositivos; si no, el test no falla). El del loopback comprueba además que el
    endpoint abierto es el predeterminado de render y que `stopped_by_system()` no
    reporta nada ni en marcha ni tras la parada del usuario.
- `--selftest --software --secs 2`: **exit 0**; ya no aparece el aviso «sin codificador
  AAC» y el MP4 de `%TEMP%\midulive-selftest` tiene `ftyp`/`moov`/`trak`, pista `vide`
  (`avc1`) y pista `soun` (`mp4a`).

### Lo que falta para cerrar la fase 2

1. Segmentación por fondo (`stub/segment.rs`), que sigue siendo un stub en Windows.
2. Regresiones en macOS: esta fase no toca el backend de macOS, pero no hay una
   máquina Apple para ejecutar sus tests.

La cámara y la lectura de archivos de vídeo ya están implementadas: ver §18.

## 18. Fase 2 (Windows: cámara y archivos de vídeo con Media Foundation)

### Lo implementado

- `crates/platform/src/windows/com.rs` y `mf.rs` (nuevos): guardias de `CoInitializeEx`
  y `MFStartup` por hilo. Los comparten WASAPI, la cámara y el lector de archivos;
  cada uno equilibra su inicialización al caer y no cierra COM si el hilo ya estaba
  inicializado con otro apartamento.
- `crates/platform/src/windows/media.rs` (nuevo): `VideoFile`, `VideoReader` y
  `AudioChunk` reales con `IMFSourceReader`.
  - Metadatos perezosos (`OnceLock`) como en macOS: duración de `MF_PD_DURATION`,
    `has_audio` y `geometry()` (tamaño codificado y `MF_MT_VIDEO_ROTATION`).
  - Dos lectores independientes por pasada, uno de vídeo y otro de audio, para que
    `next_video()` y `next_audio()` no compitan por una única cola de muestras.
  - Salida NV12 (`MFVideoFormat_NV12`) para la imagen, con reserva a `RGB32`/BGRA si
    el decodificador no da NV12; el audio se pide en PCM 16 bits a la frecuencia y
    canales del mezclador, así que Media Foundation hace el remuestreo y la mezcla
    de canales.
  - `SetCurrentPosition` con un `PROPVARIANT` `VT_I8` en unidades de 100 ns; los PTS
    siguen en el tiempo absoluto del archivo tras el salto, como en macOS.
  - `finish()` devuelve el primer error de lectura; un archivo dañado no bloquea.
  - `VideoFile::open` no falla por una ruta mala (igual que macOS): el error aparece
    al pedir el lector y los metadatos quedan a cero.
- `crates/platform/src/windows/camera.rs` (nuevo): cámara con Media Foundation.
  - `MFEnumDeviceSources` con `MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID`;
    nombre visible por `MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME` e identificador
    estable por `..._SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK` (el que guarda la config).
  - La primera cámara es la predeterminada. Una cámara concreta que no está
    conectada no se sustituye por otra: `build` devuelve `None` y el motor espera.
  - El `IMFSourceReader` vive en su hilo (`midulive-camera`). `build` lo arranca,
    espera a que abra el dispositivo y devuelve un objeto `Send`/`Sync`: aquí sólo
    quedan el control, el id y el handle del hilo.
  - Selección de formato como `lock_camera_format` de macOS: el menor alto que llega
    al lienzo y, si ninguno llega, el mayor. Se prueban NV12 y BGRA (en el orden que
    pide el motor) y se cae al otro si el dispositivo lo rechaza.
  - `MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING` deja al lector convertir MJPEG/YUY2 a
    NV12. Se respeta `MF_MT_DEFAULT_STRIDE`, incluidas filas de abajo arriba.
  - Los fps del lienzo se aplican descartando muestras en el hilo (sin interpolar);
    `start`/`stop` pausan el bucle y `Flush` tira las muestras viejas al reanudar.
  - `device_connected()` vuelve a enumerar por symbolic link; `is_running()` exige
    que el hilo siga vivo.
- `CaptureSession` de Windows elige cámara o micrófono con `video`; `list_devices`,
  `default_device` y `connected_device_id` hacen lo mismo. `ScreenStream` y WASAPI
  no cambian.
- `audio.rs` usa los guardias compartidos de `com.rs` en vez de su copia local.

### Decisiones

- `MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING` hace que
  `MFCreateSourceReaderFromMediaSource` devuelva `E_INVALIDARG` con la cámara de
  esta máquina. Se usa sólo el procesador de vídeo básico: la conversión a NV12
  funciona y el escalado lo hace el compositor.
- El hilo de cámara no se bloquea esperando a que el motor llame a `start`: abre el
  dispositivo, avisa a `build` y queda a la espera de la señal. Así `CaptureSession`
  puede construirse en el hilo de AVFoundation sin retener interfaces COM fuera.
- `camera::Camera` no implementa `unsafe impl Send`: no guarda ninguna interfaz COM.
  El `IMFSourceReader`, `IMFMediaSource` y las activaciones se liberan dentro del
  hilo que los creó.
- La cámara virtual de esta máquina (`Windows Virtual Camera Device`) sirve para
  validar el camino completo, pero no hay una webcam física para probar MJPEG real.

### Verificado en esta máquina (Windows 11, MinGW)

- `cargo check --workspace --all-targets`: limpio.
- `cargo clippy -p midulive-platform --all-targets -- -D warnings`: limpio.
- `cargo test --workspace`: **211 tests de la app** (9 ignorados) y **56 de
  plataforma**, entre ellos:
  - `enumerates_without_panicking` y `opens_the_first_camera_if_there_is_one`:
    enumeración real y apertura de la cámara virtual.
  - `captures_a_camera_frame_if_there_is_one`: `start` entrega un frame NV12 real.
  - `bad_path_opens_and_fails_at_reader` y `reads_a_real_recording`: lectura del MP4
    del `--selftest` (duración, geometría, audio AAC, primer frame y bloque PCM).
- `--selftest --software --secs 2`: **exit 0**; el MP4 sigue llevando `avc1` y
  `mp4a`. La reproducción de archivos se prueba con ese mismo MP4 en los tests de
  plataforma.

### Lo que falta de la fase 2

1. Segmentación por fondo (`stub/segment.rs`), todavía stub.
2. HEVC, captura WGC y MFT por hardware de la fase 1.
3. Regresiones en macOS y prueba con una cámara física (MJPEG/YUY2) y con archivos
   MOV/HEVC de cámara.

## 19. Fase 3 (Windows: imágenes de archivo con WIC)

Estado: **las fuentes de imagen del directo y `image_size` de la importación de OBS
funcionan en Windows**. El texto y el rasterizado llegaron en el corte siguiente
(§20), con el que la fase 3 queda cerrada salvo la segmentación por fondo.

### Lo implementado

- `crates/platform/src/windows/imaging.rs` (nuevo): Windows Imaging Component.
  - `IWICImagingFactory` con `CoCreateInstance` (COM en el hilo llamante, igual que
    el resto de la capa) y `CreateDecoderFromFilename` con los códecs que el sistema
    tenga: PNG, JPEG, GIF, BMP, TIFF y los instalados (p. ej. WebP con la extensión
    de la Store). Sin códec o con archivo roto, `None`.
  - `IWICFormatConverter` a `GUID_WICPixelFormat32bppPBGRA`: BGRA **premultiplicado**
    en sRGB, el mismo contrato que CoreImage entrega en macOS y el que sube
    `GpuImage::new` tal cual. Primer frame de GIF, límite de 16384 px por lado.
  - `size_file` sólo pide `GetSize` del frame; `decode_file` hace el `CopyPixels`
    completo. Ambas lentas (decenas de ms): se llaman fuera del hilo de composición,
    como en macOS.
- `crates/platform/src/windows/render.rs`: `load_image`/`image_size` reales (de
  reserva a WIC); alimentan las fuentes de imagen del compositor y la importación
  de OBS.
- `crates/platform/src/windows/frame.rs`: constructor `PixelBuffer::from_bgra`, que
  toma los píxeles ya rasterizados (valida tamaño y longitud exacta) sin el pool.
- `crates/platform/Cargo.toml`: feature `Win32_Graphics_Imaging`.

### Decisiones

- El conversor entrega BGRA premultiplicado y no BGRA recto: el motor compone con
  «premultiplied alpha» (igual que Direct2D y CoreImage); con alfa opaco son los
  mismos valores y con transparencia evita el halo oscuro al escalar.
- La matriz de color del buffer es BT.709, igual que la de los frames de captura:
  es lo que usa el compositor al pasar a NV12.
- Sin `.is_file()` no se intenta abrir: rutas vacías o de directorio devuelven
  `None` sin tocar COM, como hace macOS con su `load`.

### Verificado en esta máquina (Windows 11, MinGW)

- `cargo check --workspace --all-targets`: limpio.
- `cargo clippy -p midulive-platform --all-targets -- -D warnings`: limpio.
- `cargo test --workspace`: **211 tests de la app** (9 ignorados) y **59 de
  plataforma**, entre los nuevos:
  - `decodes_png_roundtrip` y `decodes_jpeg_roundtrip`: el propio WIC codifica un
    2×2 rojo a PNG y a JPEG en un archivo temporal y el nuevo camino lo vuelve a
    leer (dimensiones, píxeles y alfa).
  - `rejects_missing_and_garbage`: ruta vacía, inexistente y bytes que no son
    imagen devuelven `None` sin pánico.
- `--selftest --software --secs 2`: **exit 0**, MP4 con `avc1` y `mp4a`.

### Lo que falta de la fase 3

1. Segmentación por fondo (`stub/segment.rs`), todavía stub.
2. Regresiones en macOS: esta fase no toca el backend de macOS, pero no hay una
   máquina Apple para ejecutar sus tests.

## 20. Fase 3 (Windows: dibujo real con DirectWrite y Direct2D)

Estado: **el rasterizado de Windows ya no es el stub**. Fuentes del sistema,
medición y dibujo de texto, lienzos en memoria con primitivas, imágenes y PNG del
`--snapshot` funcionan con DirectWrite, Direct2D y WIC, con el mismo contrato que
macOS (rectángulos con el origen abajo a la izquierda, píxeles de arriba abajo).

### Lo implementado

- `crates/platform/src/windows/draw.rs` (nuevo; sustituye al stub):
  - `TextFont`/`LineFont` sobre `IDWriteTextFormat`: `Segoe UI` para `Default` y
    `Rounded`, `Georgia` para `Serif` y `Consolas` para `Monospaced`, con los pesos
    de `FontWeight` mapeados a `DWRITE_FONT_WEIGHT`. Cifras tabulares con
    `DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES` y `SetTypography`.
  - `TextLayout::new`/`line`: mide con `GetMetrics` y `GetOverhangMetrics` (la caja
    incluye lo que sobresale del renglón, como en CoreText), sin partir renglones.
  - `Painter`: `ID2D1Factory` (single-threaded) + `ID2D1RenderTarget` **software**
    sobre un `IWICBitmap` `32bppPBGRA`; `BeginDraw` en `new` y `EndDraw` en
    `into_image` (Direct2D sólo admite dibujar entre ambos).
  - Primitivas: `fill_rounded_rect` (con el radio limitado a media caja),
    `clip_rounded_rect` (capa con máscara geométrica, atada al `save`/`restore`
    más cercano), `draw_text` (sombra detrás con el mismo layout), `draw_image`
    (estirado, con sombra) e `into_image`.
  - `CanvasFormat::LinearF16` se compone internamente en sRGB premultiplicado de
    8 bits y se etiqueta como lineal 16 bits al salir; al copiarlo a un frame se
    vuelve a convertir a sRGB, como hace CoreImage en macOS.
  - `Image::decode` usa WIC (vía `imaging::decode_bytes`), `Bitmap::draw`/`row` y
    `Bitmap::width`/`height` para las tarjetas de chat.
  - `write_png`: frame BGRA o NV12 → `IWICBitmap` → codificador PNG de WIC. Con
    esto el `--snapshot` del `--selftest` ya guarda el PNG en Windows.
- `crates/platform/src/windows/frame.rs`: `PixelBufferMut::draw_image` real, que
  copia la imagen BGRA estirada al plano (blend `Copy`, como CoreGraphics).

### Decisiones

- El render target es software sobre un bitmap de WIC y no un `HWND`/DXGI: el
  motor rasteriza tarjetas y avatares fuera del hilo de composición y luego sube
  el resultado como textura; así no hace falta ventana ni contexto de dispositivo.
- `Painter` no es `Send`/`Sync` (`windows` 0.62 no implementa esas traits para las
  interfaces COM): vive y muere en el hilo que lo crea. El `ComGuard` es el último
  campo para que las interfaces se suelten antes que el apartamento.
- La sombra **no** usa `FillOpacityMask`: Direct2D 1.0 sobre un bitmap de WIC la
  rechaza con `D2DERR_WRONG_STATE`. En su lugar se tiñe la silueta de la imagen y
  se dibuja en un disco de 9 muestras; el alfa de cada muestra se ajusta para que
  las copias solapadas den el alfa pedido. El texto usa `DrawTextLayout` con un
  pincel del color de la sombra.
- `localeName = NULL` en `CreateTextFormat` devuelve `E_INVALIDARG` en Windows 11;
  se pasa `GetUserDefaultLocaleName` (y una cadena vacía si falla) para que
  DirectWrite elija la variante regional de la fuente.
- Se mantiene el contrato y-up: `Painter::flip` convierte los rectángulos al
  sistema de Direct2D, que tiene el origen arriba.

### Verificado en esta máquina (Windows 11, MinGW)

- `cargo check --workspace --all-targets`: limpio.
- `cargo clippy -p midulive-platform --all-targets -- -D warnings`: limpio.
- `cargo test --workspace`: **211 tests de la app** (9 ignorados) y **64 de
  plataforma**, entre los nuevos:
  - `every_design_resolves` y `text_rasterizes_to_its_extent`: las cuatro
    tipografías y los pesos miden y rasterizan texto con alfa.
  - `card_primitives_compose`: relleno redondeado, recorte por capa, imagen
    estirada con sombra y `Bitmap::draw`/`row`.
  - `linear_f16_roundtrips_to_srgb`: un lienzo `LinearF16` blanco sale como
    `[65535; 4]` y se copia a un frame BGRA como `[255; 4]`.
  - `write_png_of_bgra_and_nv12_roundtrips`: escribe un PNG de un frame BGRA y de
    uno NV12 y lo vuelve a leer con WIC.
- `--selftest --software --secs 2`: **exit 0**, MP4 con `avc1` y `mp4a`.

### Lo que falta de la fase 3

- Segmentación por fondo (`stub/segment.rs`), todavía stub.
- MFT de hardware y HEVC de la fase 1; la captura WGC ya está en §21.
- Validar regresiones en macOS: no hay máquina Apple disponible.

## 21. Fase 1 (Windows: captura con Windows.Graphics.Capture)

Estado: **la captura de pantallas y ventanas usa WGC** (Windows.Graphics.Capture
sobre Direct3D 11), con **DXGI Desktop Duplication** y **GDI** como reservas. La
API neutral (`ScreenStream`, `Shareable`, `--selftest`) no cambia.

### Lo implementado

- `crates/platform/src/windows/capture.rs`:
  - `Monitor` guarda su `HMONITOR`; el elemento de captura se crea con
    `IGraphicsCaptureItemInterop::CreateForMonitor`/`CreateForWindow`.
  - `Direct3D11CaptureFramePool::CreateFreeThreaded` + `GraphicsCaptureSession`,
    con cursor y sin borde cuando el sistema lo permite. El pool y la sesión
    viven en el hilo de captura (COM MTA) y se cierran al soltarlos.
  - El frame de WinRT se convierte a `ID3D11Texture2D`
    (`IDirect3DDxgiInterfaceAccess`) y se copia a una textura `STAGING` para
    leerlo en la CPU; el alfa se fuerza a 255 porque el escritorio es opaco y
    el compositor trata el BGRA como premultiplicado.
  - La textura de lectura se reutiliza; si `ContentSize` cambia (ventana
    redimensionada), se recrea el pool y se descarta ese frame.
  - Si WGC no está disponible o falla al crearse, el hilo prueba **DXGI Desktop
    Duplication** en pantallas (y sólo si no se pidió cursor, que DXGI no
    dibuja) y, si tampoco, GDI. Sin frames nuevos se republica el último para
    mantener el ritmo.
  - El cierre se detecta por `GraphicsCaptureItem::Closed` —con la cola de
    mensajes del hilo vaciada en cada frame, porque el evento llega por la
    ventana oculta del apartamento— y, como respaldo, con `IsWindow` sobre el
    handle de la ventana: si desaparece sin avisar, la captura se para igual.
- DXGI Desktop Duplication (`DxgiCapture`): busca la salida del adaptador por
  `HMONITOR`, duplica el escritorio, descarta frames girados (sin rotación en
  esta ruta) y recrea la duplicación ante `DXGI_ERROR_ACCESS_LOST` (bloqueo de
  sesión, cambio de modo, UAC). El frame se suelta con `ReleaseFrame` en todas
  las salidas y comparte la misma lectura BGRA opaca que WGC.
- El cierre de una ventana WGC termina con `StopReason::System(24)`; los fallos
  de DXGI usan 30–32.
- `crates/platform/src/windows/render.rs`: `create_device` y
  `create_staging_texture` pasan a `pub(crate)` para compartir el dispositivo
  D3D11 entre compositor y captura.
- `crates/platform/Cargo.toml`: features `Graphics_Capture`,
  `Graphics_DirectX_Direct3D11`, `Win32_System_WinRT`,
  `Win32_System_WinRT_Direct3D11` y `Win32_System_WinRT_Graphics_Capture`.

### Decisiones

- `CreateFreeThreaded` en vez del pool con `DispatcherQueue`: se consulta
  `TryGetNextFrame` a su ritmo (`interval_us`) y se cierra cada frame en el
  acto para no bloquear el pool.
- `TryGetNextFrame` sin novedades devuelve un error con HRESULT `S_OK`; se
  trata como «no hay frame», no como fallo.
- El ítem de captura se retiene: si se suelta, sus eventos (incluido
  `Closed`) dejan de llegar.
- El frame sigue pasando por CPU en este corte; la textura compartida queda
  para el endurecimiento, igual que en el resto de la fase 1.
- WGC no existe antes de Windows 10 1903; `IsSupported` y el error de creación
  se tratan como «usar DXGI/GDI», no como fallo de la captura.
- **DXGI acepta escritorios girados**: `reacquire` guarda la rotación del
  adaptador y `capture` rota los píxeles BGRA (90/180/270) antes de entregar
  el frame, con el tamaño invertido para 90 y 270 grados.
- **Cursor en DXGI**: `DxgiCapture` almacena si se pidió el cursor y, tras
  leer el frame, lo compone con `GetCursorInfo`/`GetIconInfo`/`DrawIconEx`
  sobre un DIB sección mapeado al buffer de CPU. Si el escritorio está
  girado, el cursor se deja a WGC o GDI.

### Verificado en esta máquina (Windows 11, MinGW)

- `cargo check --workspace --all-targets`: limpio.
- `cargo clippy -p midulive-platform --all-targets -- -D warnings`: limpio.
- `cargo test --workspace --all-targets`: **211 tests de la app** (9 ignorados)
  y **65 de plataforma** (3 ignorados), sin fallos.
- `cargo test -p midulive-platform -- --ignored`: **3 OK** — frame real de
  pantalla con WGC (0,22 s, alfa opaco), frame real con DXGI (0,26 s, incluida
  rotación de escritorio y cursor del sistema) y aviso de cierre de una ventana
  WGC.
- `--selftest --software --secs 2`: **exit 0**, MP4 con `avc1`/`mp4a`.

### Lo que falta de la captura

- Frames respaldados por textura compartida (sin readback por frame) y
  exclusión de la ventana propia (`SetExcludeFromCapture`).
- Quitar el borde amarillo en Windows 10 (no hay API) y validar en Windows 11
  24H2+.

### Cámaras virtuales (Phone Link / vcam): driver que declara el frame girado

Resuelto. La cámara «Xiaomi 15T (Windows Virtual Camera)» (Phone Link) se veía
como líneas porque **el driver declara 720×1280 (vertical) pero el buffer real
es un frame 1280×720 (horizontal)**: las dos dimensiones se anuncian
intercambiadas y, como el total de bytes es el mismo (1.382.400), el tamaño del
búfer no lo delata. Además el tipo no trae `MF_MT_DEFAULT_STRIDE` ni expone
`IMF2DBuffer`, así que no hay pitch con el que desmentir al driver.

El fallo se multiplicaba por dos vías:

- Con `MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING`, el Video Processor MFT
  convertía leyendo el buffer como 720×1280 y ya lo destruía (bandas).
- Sin conversor, la app copiaba filas de 720 bytes y 1280 filas, con lo que
  cortaba la imagen real a mitad de fila (las «líneas»).

Corrección aplicada:

- Se pide el **tipo nativo exacto** y se usa el lector **sin conversor**; solo
  si el dispositivo no ofrece un tipo nativo utilizable (por ejemplo, MJPG) se
  reintenta con `ENABLE_VIDEO_PROCESSING`. Así el buffer llega intacto.
- Para los dispositivos `vcamdevapi` que declaran el frame en vertical se
  intercambian ancho y alto al abrir (el caso comprobado de Phone Link).
- Como red de seguridad genérica, `adopt_layout` puntúa la coherencia de filas
  de ambos layouts sobre la luma y se queda con el de **menor** puntuación (el
  layout correcto es el que hace vecinas las filas vecinas). Exige un margen
  amplio y espera a tener contenido real, porque el primer frame suele ser
  negro; así no oscila ni revierte la corrección de Phone Link.
- El rect por defecto de una fuente de cámara pasa a 16:9.

Verificado con `--selftest --camera --snapshot`: el frame compuesto es un
1280×720 nítido, sin líneas (primero la animación de carga de Phone Link y
después la imagen real de la cámara del móvil, con sus barras laterales).

Notas que siguen vigentes:

- Phone Link solo admite un consumidor: con la app Cámara abierta, nuestro
  lector recibe `0xC00D3704` y la fuente queda `Missing`.
- Debe haber una webcam física para validar la ruta Media Foundation normal
  como control; aquí no la hay.
- Un backend DirectShow (`ISampleGrabber` con vtable COM a mano, porque
  `windows 0.62` no la expone) se implementó y probó: entregaba el mismo frame
  mal interpretado porque también se le pedía el tipo a 720×1280. Se retiró al
  encontrar la causa real.

Lo que funciona y está verificado: captura de pantalla por WGC (incluidas
ambas pantallas), captura de ventana con/DXGI, imágenes estáticas, preview
pintado en Windows (NV12→BGRA + `paint_image`), cámara virtual con el layout
corregido y grabación MP4.

## 22. Fase 3 (Windows: shell de ventana)

### Sin consola

`src/main.rs` no declaraba subsistema, así que Windows arrancaba
`midulive.exe` con la consola por defecto (subsistema 3) y se abría un cmd
detrás de la ventana. Se añade:

```rust
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
```

- `windows` limita el atributo a Windows (macOS y Linux no lo entienden).
- `not(test)` conserva la salida de `cargo test` en consola.
- Aplica también a debug: los logs ya van a
  `%LOCALAPPDATA%\Midulive\Logs\midulive.log` y el hook de `panic` los registra
  ahí, así que no se pierde diagnóstico.
- Verificado leyendo la cabecera PE: `Subsystem = 2` (GUI, sin consola).

### Barra de título que no arrastraba ni cerraba

Síntoma: la barra superior (dibujada por `gpui-component`/`TitleBar`) no movía
la ventana y los botones de cerrar, minimizar y maximizar no hacían nada.
`WM_NCHITTEST` devolvía `HTCLIENT` (1) en toda la barra.

Causa: `gpui-pre` reutiliza vistas cacheadas entre frames. `FrameIndex`
describe qué tramos de `Frame` se copian al frame nuevo, pero `PaintIndex`
(fase de pintado) no incluía `window_control_hitboxes`. Como
`insert_window_control_hitbox` se llama en `paint`, en cuanto la barra dejaba
de repintarse en un frame se perdían sus zonas de control y el hit-test ya no
encontraba `Drag`, `Close`, `Min` ni `Max`.

Corrección en `vendor/gpui-pre/src/window.rs`:

- `PaintIndex` gana `window_control_index`.
- Entra en `counts()`/`moved()` para que los índices se trasladen al
  reutilizar un tramo anidado.
- `paint_index()` lo inicializa con
  `next_frame.window_control_hitboxes.len()`.
- `reuse_paint()` copia el tramo correspondiente de
  `rendered_frame.window_control_hitboxes`, igual que ya hacía con `hitboxes`.

Verificado enviando `WM_NCHITTEST` a la ventana real:

| Punto | Resultado |
| --- | --- |
| barra central | `HTCAPTION` (2) |
| minimizar | `HTMINBUTTON` (8) |
| maximizar | `HTMAXBUTTON` (9) |
| cerrar | `HTCLOSE` (20) |
| contenido | `HTCLIENT` (1) |

Con eso Windows gestiona el arrastre, el doble clic para maximizar y los
botones con su comportamiento nativo, sin manejadores propios en la app.

## 23. Instalador de Windows (Inno Setup)

`scripts/bundle-windows.ps1` compila en release y empaqueta el instalador con
`scripts/windows/midulive.iss`:

- Instalación **por usuario** (`PrivilegesRequired=lowest`):
  `%LOCALAPPDATA%\Programs\Midulive`, sin UAC.
- Incluye `midulive.exe`, `WebView2Loader.dll`, README y las licencias
  (`LICENSE`, `NOTICE.md`, `TRADEMARKS.md`, `THIRD_PARTY_LICENSES.md`).
- Accesos directos en el menú Inicio y, opcionalmente, en el escritorio; entrada
  en «Aplicaciones instaladas» con desinstalador.
- `AppId` fijo: una versión nueva sustituye a la anterior.
- No borra `%LOCALAPPDATA%\Midulive` (ajustes, logs, grabaciones) al desinstalar.
- El `.exe` lleva icono y versión incrustados: `build.rs` genera un `.rc` y lo
  compila con `windres` en el toolchain GNU. Con MSVC se omite y CI sigue
  compilando.

`gpui-pre-windows` compila sus shaders con `fxc.exe`; el script lo busca en
`-FxcPath`, `GPUI_FXC_PATH`, `PATH`, `%LOCALAPPDATA%\Midulive\BuildTools\fxc`
o el Windows SDK.

Al enlazar con GNU aparece `warning: .rsrc merge failure: multiple non-default
manifests` (lo provocan manifiestos de dependencias). Es inocuo: el icono y la
versión llegan al PE; comprobado enumerando los `RT_ICON` (`434, 1231, 2983,
5767, 11218` bytes, los cinco tamaños del `.ico`) y `FileVersion = 0.2.0`.

Uso:

```powershell
.\scripts\bundle-windows.ps1           # compila y genera dist\Midulive-<version>-windows-x64-setup.exe
.\scripts\bundle-windows.ps1 -Install  # además lo instala en silencio, por usuario
```

## 24. Fuentes de escritorio en lienzo vertical (0.2.1)

Al añadir una fuente de pantalla o ventana a un lienzo vertical (por ejemplo,
1080×1920), su caja inicial ocupaba todo el lienzo y la imagen quedaba como una
banda centrada; «Ajustar al lienzo» la dejaba igual porque no había un tamaño
original con el que calcular la proporción. En Windows había además una causa
de fondo: `crates/platform/src/windows/capture.rs` limitaba ancho y alto de la
captura **por separado** al tamaño del lienzo (una pantalla 3440×1440 en un
lienzo 1080×1920 se capturaba como 1080×1440), deformando el fotograma. macOS
ya reducía de forma uniforme.

Cambios:

- **Captura de Windows** (`crates/platform/src/windows/capture.rs`):
  `fitted_capture_size` reduce de forma uniforme para caber en el lienzo sin
  ampliar ni deformar (misma proporción que el origen); en NV12 redondea los
  dos lados a par. Prueba `capture_size_fits_the_canvas_without_distortion`.
- **Caja inicial con proporción** (`src/config.rs`):
  `Config::new_source_with_content` / `Source::fit_default_layout` /
  `content_rect`. Pantalla y ventana nuevas reciben el tamaño conocido del
  dispositivo en `src/ui/dialogs.rs`. Si el tamaño no se conoce al crear la
  fuente (imagen, vídeo, o una caja por defecto heredada), `sync_native_sizes`
  la encaja una sola vez cuando el motor publica el tamaño original, sin
  tocar cajas personalizadas, recortes ni fuentes con posición vertical
  propia; el cambio se aplica al historial con `history.patch` para que
  deshacer/rehacer siga siendo un solo paso.
- **Motor** (`src/engine/core.rs`): `native_sizes_version()` avisa a la UI de
  cuándo cambiaron los tamaños originales (y `set_native_size` sólo en
  pruebas).
- **Edición** (`src/ui/main_view.rs`): el arrastre de esquina conserva la
  proporción del contenido visible (incluido el recorte) cuando se conoce el
  tamaño original; Mayús sigue permitiendo deformar libremente y Alt/lados
  recortan. «Ajustar al lienzo» (`fit_to_canvas`) usa el tamaño original y,
  sin él, no altera ni registra un paso en fuentes de imagen.
- **Sincronización**: `sync_native_sizes` se llama desde `tick` y desde el task
  de frames de `PreviewView`.

Pruebas: `cargo test -p midulive` completo (215 pasan, 9 ignoradas) con
`desktop_source_in_vertical_keeps_proportion_and_can_be_adjusted`,
`image_and_legacy_boxes_fit_when_native_size_arrives`,
`desktop_and_window_sources_start_with_their_content_proportion` y
`default_layouts_are_fitted_to_the_content_proportion_once`. Verificado en
vivo con un perfil temporal (`MIDULIVE_CONFIG_DIR`) y una pantalla 3440×1440
sobre lienzo 1080×1920: la caja queda en `(0, 734, 1080, 452)` (21:9), se
puede reducir/ampliar por la esquina conservando la proporción y «Ajustar al
lienzo» la restaura.

## 25. Autoactualización (0.3.0)

Midulive para Windows puede autoactualizarse cuando se publica una nueva
release con instalador en `https://github.com/mauspancho/midulive/releases`.

### Diseño

- **Consulta**: al arrancar (tras 4 s) y cada 6 h, la app consulta la API de
  GitHub (`/repos/mauspancho/midulive/releases?per_page=15`), filtra releases
  no borrador ni preliminar, y busca la versión más nueva con un asset
  `Midulive-<ver>-windows-x64-setup.exe` cuya versión sea mayor a la
  instalada (`CARGO_PKG_VERSION`).
- **Integridad**: se verifica el SHA-256 del instalador contra el `digest` del
  asset (`sha256:<hex>`) o, si falta, contra la línea `SHA256: <hex>` de las
  notas de la release. Si no hay checksum, la actualización se cancela con
  error (no se instala en silencio sin verificar).
- **Descarga**: streaming a `%LOCALAPPDATA%\Midulive\Updates\`, sin cargar el
  instalador entero en memoria, siguiendo redirecciones (GitHub sirve los
  assets desde otro dominio). Se muestra progreso en «Acerca de».
- **Instalación**: solo si no se está emitiendo ni grabando (`is_live()`). Se
  lanza el instalador de Inno Setup con
  `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS AUTOSTART=1`.
  El instalador cierra Midulive si aún estuviera abierta, reemplaza los
  archivos y la vuelve a abrir gracias a `AUTOSTART=1` (ver
  `scripts/windows/midulive.iss`).
- **Desactivación**: `MIDULIVE_NO_UPDATE=1` desactiva el actualizador. Fuera de
  Windows o sin `unins000.exe` junto al ejecutable (es decir, no instalado),
  el actualizador inactivo (`Disabled`).
- **UI**: estado en «Acerca de» (comprobando, descargando, listo, fallo), botón
  «Buscar actualizaciones», y en Ajustes → General el toggle
  «Actualizaciones automáticas» (activado por defecto). Cuando hay una
  actualización lista y no hay directo, se instala sola tras un margen de 6 s.

### Archivos

- `src/updater.rs`: lógica del actualizador (estados, consulta GitHub, descarga,
  verificación SHA-256, lanzamiento del instalador).
- `src/twitch/http.rs`: `download_file` para descarga streaming con progreso y
  redirecciones; `tls_connect` y `split_url` reutilizados.
- `src/ui/main_view.rs`: `poll_update` en `tick`, `install_update` para guardar
  config, marcar `Installing`, lanzar el instalador y cerrar la ventana.
- `src/ui/about.rs`: estado y botones de actualización en «Acerca de».
- `src/ui/settings.rs`: toggle «Actualizaciones automáticas» en General.
- `src/ui/mod.rs`: acciones `CheckUpdates` e `InstallUpdate`.
- `scripts/windows/midulive.iss`: entrada `[Run]` condicionada por
  `{param:AUTOSTART|0} = '1'` para relanzar tras instalación silenciosa.

### Limitaciones conocidas

- Solo Windows, solo la copia instalada (no builds de desarrollo).
- Sin firma Authenticode: SmartScreen puede advertir.
- La API de GitHub sin autenticación limita a 60 consultas/hora; el
  actualizador no consulta más de una vez al arranque y cada 6 h.
- El instalador Inno Setup es por usuario (sin UAC), en
  `%LOCALAPPDATA%\Programs\Midulive`.


