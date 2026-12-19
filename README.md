<p align="center">
  <img src="docs/icon.png" width="128" height="128" alt="Midulive icon">
</p>

<h1 align="center">Midulive</h1>

<p align="center">
  <b>Go live everywhere at once. Native on macOS, with a real Windows port in this fork.</b><br>
  A native alternative to OBS, written in Rust.
</p>

<p align="center">
  <a href="https://github.com/midudev/midulive/releases/latest"><b>Download for macOS</b></a>
  &nbsp;·&nbsp;
  <a href="#windows-port-this-fork"><b>Windows port</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md">Build from source</a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="Midulive with a horizontal and a vertical canvas, streaming to YouTube, Twitch, Kick and TikTok">
</p>

## Windows port (this fork)

> This is an **unofficial fork** of [midudev/midulive](https://github.com/midudev/midulive).
> Upstream targets macOS on Apple Silicon; this branch adds a real **Windows 10/11 x64**
> backend. Linux is still pending.

Verified on Windows:

- **Screen and window capture** through Windows.Graphics.Capture (WGC), with DXGI Desktop
  Duplication and GDI as fallbacks.
- **Camera and microphone** through Media Foundation, including Phone Link's virtual
  camera (the NV12 layout is corrected when the driver swaps the declared dimensions).
- **Preview**, **MP4 recording** and `--selftest`.
- **Native shell**: no console window, and the title bar drags, minimizes, maximizes and closes.
- **Web sources** through WebView2 (requires the Evergreen runtime and `WebView2Loader.dll`
  next to the executable).

Known limitations on Windows:

- Camera background removal (Neural Engine) is macOS-only.
- Phone Link allows a single camera consumer: close the Camera app before using it.
- GPU-shared capture textures were reverted; the preview reads frames back on the CPU.

See [docs/PORTABILIDAD.md](docs/PORTABILIDAD.md) for the audit, the phase plan and the root
cause of each fixed issue.

### Build on Windows

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

The binary is written to `target/x86_64-pc-windows-gnu/release/midulive.exe`. The GNU
target needs MinGW-w64 (`gcc`, `windres`) on `PATH`; the default MSVC toolchain is what CI
checks on `windows-latest`. Building also needs `fxc.exe` from the Windows SDK (GPUI
compiles its shaders at build time).

### Installer

`scripts/bundle-windows.ps1` builds the release binary and packages it with
[Inno Setup](https://jrsoftware.org/isinfo.php):

```powershell
winget install --id JRSoftware.InnoSetup --scope user
.\scripts\bundle-windows.ps1 -Install
```

The result is `dist\Midulive-<version>-windows-x64-setup.exe`. The installer is per-user
(no UAC prompt), adds Start Menu and optional desktop shortcuts, ships the uninstaller and
leaves user data in `%LOCALAPPDATA%\Midulive` when uninstalled. Without `-Install` it only
builds the installer; `-SkipBuild` reuses the existing release binary.

## Features

- **Multistream** to YouTube, Twitch, Kick, Instagram, TikTok, X or any RTMP server. Encoded once, sent everywhere; a dropped destination reconnects on its own.
- **Horizontal and vertical at the same time**: a second 9:16 canvas with its own layout for TikTok, Instagram and YouTube Shorts.
- **Twitch and YouTube built in**: sign in and the stream key sets itself. Both chats in one panel, stream title and category without leaving the app, Twitch Enhanced Broadcasting.
- **Sources**: screen, window, camera, mic, images, video, text, countdowns, web pages and on-screen chat.
- **Camera background removal** without a green screen, on the Neural Engine.
- **Recording** to MP4 straight from the stream, no second encode. The file stays playable even if your Mac loses power.
- **Built for long streams**: adaptive bitrate when your upload struggles, and cameras, mics and captures that recover by themselves.
- In **English and Spanish**.

## Light by design

Midulive vs OBS Studio, streaming the same scene (4K screen, 4K camera, microphone and a web overlay):

|                    | Midulive     | OBS Studio 33 | Midulive uses |
| ------------------ | ------------ | ------------- | ------------- |
| CPU (one core)     | **27 %**     | 37 %          | 27 % less     |
| Memory             | **659 MB**   | 1,579 MB      | 58 % less     |
| GPU time           | **73 ms/s**  | 120 ms/s      | 39 % less     |
| Threads            | **46**       | 131           | 65 % less     |

<sub>Apple M4 Max. H.264 1080p30 at 6000 kbps CBR, hardware encoder, to a local RTMP server; average of 60 s. OBS Studio 33.0.3 with the OpenGL renderer; web overlay processes included.</sub>

On macOS, video never touches the CPU: capture, compositing (Metal), preview and hardware encoding (VideoToolbox) share the same GPU buffers. When nothing on screen changes, nothing is redrawn. No Electron, no Chromium, no ffmpeg.

## Install

1. Download the latest `Midulive-…-macos-arm64.zip` from [Releases](https://github.com/midudev/midulive/releases/latest).
2. Unzip it and move **Midulive** to Applications.
3. Open it, add your stream keys in **Settings → Stream** (`⌘,`) and hold **Start Streaming**.

Requires macOS 14 or later on Apple Silicon.

The Windows port is published in this fork's
[Windows releases](https://github.com/mauspancho/midulive/releases): download
`Midulive-<version>-windows-x64-setup.exe` (requires Windows 10/11 x64 and the WebView2
Evergreen runtime) and run it. The installer is per-user and does not ask for UAC. It is not
signed yet, so SmartScreen may warn; you can also build it from source with the
[instructions above](#build-on-windows).

### Auto-updates (Windows only)

Once installed, Midulive checks for new releases at startup and every few hours.
If a newer `Midulive-<version>-windows-x64-setup.exe` is published on GitHub, it
downloads the installer to `%LOCALAPPDATA%\Midulive\Updates\`, verifies its SHA-256
against the release, and installs it silently when you are not streaming or recording.
The app restarts automatically after the update.

Auto-updates can be disabled in **Settings → General** ("Automatic updates") or by
setting the environment variable `MIDULIVE_NO_UPDATE=1`. They only work for the
installed copy (the installer leaves `unins000.exe` next to the executable), not for
development builds.

## Build from source

```sh
git clone https://github.com/mauspancho/midulive && cd midulive
git checkout feat/portabilidad-fase-0
cargo run --release
```

On Windows, use the GNU target shown in [Build on Windows](#build-on-windows).
Signing in to Twitch or YouTube needs your own app credentials in `.env.local`: see [Development](docs/DEVELOPMENT.md#platform-credentials).

## Thanks

To [OBS Studio](https://obsproject.com) and everyone who has built it over the years. For more than a decade they have made live streaming free and open for everyone, and their work is the bar every streaming app is measured against. Midulive is an independent project that shares no code with OBS Studio, but it owes a lot to the path they opened. Thank you.

## License

Midulive is free software under the [GNU GPL v3](LICENSE), with two [additional terms](NOTICE.md):

- **Credit**: anything built from Midulive must say *"Based on Midulive by midudev"* in its About window.
- **Name and icon**: forks need their own name and icon. See [TRADEMARKS.md](TRADEMARKS.md).

Third-party notices are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Platform logos are trademarks of their owners.
