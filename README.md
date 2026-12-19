<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="Icono de Midulive">
</p>

<h1 align="center">Midulive</h1>

<p align="center">
  <b>Emite en todas partes a la vez. Nativo en macOS, con un port real de Windows en este fork.</b><br>
  Una alternativa nativa a OBS, escrita en Rust.
</p>

<p align="center">
  <a href="https://github.com/midudev/midulive/releases/latest"><b>Descargar para macOS</b></a>
  &nbsp;·&nbsp;
  <a href="#windows-port-esta-bifurcacion"><b>Port de Windows</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guía</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md">Compilar desde el código</a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="Midulive con un lienzo horizontal y uno vertical, emitiendo a YouTube, Twitch, Kick y TikTok">
</p>

## Port de Windows (esta bifurcación)

> Esta es una **bifurcación no oficial** de [midudev/midulive](https://github.com/midudev/midulive).
> El proyecto original tiene como objetivo macOS con Apple Silicon; esta rama añade un backend real de **Windows 10/11 x64**.
> Linux sigue pendiente.

Verificado en Windows:

- **Captura de pantalla y ventana** a través de Windows.Graphics.Capture (WGC), con DXGI Desktop Duplication y GDI como respaldos.
- **Cámara y micrófono** a través de Media Foundation, incluida la cámara virtual de Phone Link (el diseño NV12 se corrige cuando el controlador intercambia las dimensiones declaradas).
- **Preview**, **grabación MP4** y `--selftest`.
- **Shell nativo**: sin ventana de consola, y la barra de título arrastra, minimiza, maximiza y cierra.
- **Fuentes web** a través de WebView2 (requiere el runtime Evergreen y `WebView2Loader.dll` junto al ejecutable).

Limitaciones conocidas en Windows:

- La eliminación de fondo de la cámara (Neural Engine) solo está disponible en macOS.
- Phone Link permite un único consumidor de la cámara: cierra la aplicación Cámara antes de usarlo.
- Las texturas de captura compartida de GPU se revertieron; el preview lee los frames en la CPU.

Consulta [docs/PORTABILIDAD.md](docs/PORTABILIDAD.md) para la auditoría, el plan de fases y la causa raíz de cada problema corregido.

### Compilar en Windows

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

El binario se escribe en `target/x86_64-pc-windows-gnu/release/midulive.exe`. El objetivo GNU necesita MinGW-w64 (`gcc`, `windres`) en `PATH`; el toolchain MSVC predeterminado es lo que CI verifica en `windows-latest`. Compilar también necesita `fxc.exe` del Windows SDK (GPUI compila sus shaders en tiempo de compilación).

### Instalador

`scripts/bundle-windows.ps1` compila el binario de release y lo empaqueta con [Inno Setup](https://jrsoftware.org/isinfo.php):

```powershell
winget install --id JRSoftware.InnoSetup --scope user
.\scripts\bundle-windows.ps1 -Install
```

El resultado es `dist\Midulive-<versión>-windows-x64-setup.exe`. El instalador es por usuario (sin aviso de UAC), añade accesos directos en el menú Inicio y opcionalmente en el escritorio, incluye el desinstalador y deja los datos del usuario en `%LOCALAPPDATA%\Midulive` al desinstalar. Sin `-Install` solo construye el instalador; `-SkipBuild` reutiliza el binario de release existente.

## Características

- **Multiemisión** a YouTube, Twitch, Kick, Instagram, TikTok, X o cualquier servidor RTMP. Se codifica una vez y se envía a todas partes; un destino que se desconecta se reconecta solo.
- **Horizontal y vertical al mismo tiempo**: un segundo lienzo 9:16 con su propio diseño para TikTok, Instagram y YouTube Shorts.
- **Twitch y YouTube integrados**: inicia sesión y la clave de emisión se configura sola. Ambos chats en un solo panel, título y categoría de la emisión sin salir de la aplicación, Enhanced Broadcasting de Twitch.
- **Fuentes**: pantalla, ventana, cámara, micrófono, imágenes, vídeo, texto, cuentas atrás, páginas web y chat en pantalla.
- **Eliminación de fondo de cámara** sin pantalla verde, en el Neural Engine.
- **Grabación** a MP4 directamente desde la emisión, sin una segunda codificación. El archivo sigue siendo reproducible aunque tu Mac se quede sin energía.
- **Diseñado para emisiones largas**: bitrate adaptable cuando tu subida tiene problemas, y cámaras, micrófonos y capturas que se recuperan solos.
- En **español e inglés**.

## Diseño ligero

Midulive frente a OBS Studio, emitiendo la misma escena (pantalla 4K, cámara 4K, micrófono y una superposición web):

|                  | Midulive     | OBS Studio 33 | Midulive usa |
| ---------------- | ------------ | ------------- | ------------ |
| CPU (un núcleo)  | **27 %**     | 37 %          | 27 % menos   |
| Memoria          | **659 MB**   | 1,579 MB      | 58 % menos   |
| Tiempo de GPU    | **73 ms/s**  | 120 ms/s      | 39 % menos   |
| Hilos            | **46**       | 131           | 65 % menos   |

<sub>Apple M4 Max. H.264 1080p30 a 6000 kbps CBR, codificador de hardware, a un servidor RTMP local; promedio de 60 s. OBS Studio 33.0.3 con el renderizador OpenGL; la superposición web incluida.</sub>

En macOS, el vídeo nunca toca la CPU: captura, composición (Metal), preview y codificación por hardware (VideoToolbox) comparten los mismos búferes de GPU. Cuando nada cambia en la pantalla, nada se vuelve a dibujar. Sin Electron, sin Chromium, sin ffmpeg.

## Instalar

### macOS

1. Descarga el último `Midulive-…-macos-arm64.zip` de [Releases](https://github.com/midudev/midulive/releases/latest).
2. Descomprímelo y mueve **Midulive** a Aplicaciones.
3. Ábrelo, añade tus claves de emisión en **Ajustes → Emisión** (`⌘,`) y mantén pulsado **Iniciar emisión**.

Requiere macOS 14 o posterior en Apple Silicon.

### Windows

El port de Windows se publica en las releases de esta bifurcación: [Windows releases](https://github.com/mauspancho/midulive/releases). Descarga `Midulive-<versión>-windows-x64-setup.exe` (requiere Windows 10/11 x64 y el runtime Evergreen de WebView2) y ejecútalo. El instalador es por usuario y no pide UAC. Aún no está firmado, por lo que SmartScreen puede advertir; también puedes compilarlo desde el código con las [instrucciones de arriba](#compilar-en-windows).

### Autoactualizaciones (solo Windows)

Una vez instalado, Midulive busca nuevas versiones al arrancar y cada pocas horas. Si se publica un instalador `Midulive-<versión>-windows-x64-setup.exe` más reciente en GitHub, lo descarga en `%LOCALAPPDATA%\Midulive\Updates\`, verifica su SHA-256 contra la release y lo instala en silencio cuando no estás emitiendo ni grabando. La aplicación se reinicia automáticamente después de la actualización.

Las actualizaciones automáticas se pueden desactivar en **Ajustes → General** ("Actualizaciones automáticas") o definiendo la variable de entorno `MIDULIVE_NO_UPDATE=1`. Solo funcionan en la copia instalada (el instalador deja `unins000.exe` junto al ejecutable), no en compilaciones de desarrollo.

## Compilar desde el código

```sh
git clone https://github.com/mauspancho/midulive && cd midulive
git checkout feat/portabilidad-fase-0
cargo run --release
```

En Windows, usa el objetivo GNU mostrado en [Compilar en Windows](#compilar-en-windows). Iniciar sesión en Twitch o YouTube necesita tus propias credenciales de aplicación en `.env.local`: consulta [Desarrollo](docs/DEVELOPMENT.md#credenciales-de-plataforma).

## Agradecimientos

A [OBS Studio](https://obsproject.com) y a todas las personas que lo han construido durante los años. Durante más de una década han hecho que la emisión en directo sea gratuita y abierta para todos, y su trabajo es el listón contra el que se mide toda aplicación de streaming. Midulive es un proyecto independiente que no comparte código con OBS Studio, pero le debe mucho al camino que abrieron. Gracias.

## Licencia

Midulive es software libre bajo la [GNU GPL v3](LICENSE), con dos [términos adicionales](NOTICE.md):

- **Crédito**: cualquier cosa construida a partir de Midulive debe indicar *"Basado en Midulive por midudev"* en su ventana Acerca de.
- **Nombre e icono**: las bifurcaciones necesitan su propio nombre e icono. Consulta [TRADEMARKS.md](TRADEMARKS.md).

Los avisos de terceros están en [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Los logotipos de las plataformas son marcas comerciales de sus propietarios.
