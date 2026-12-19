// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Midulive: alternativa nativa a OBS. Nació para macOS; todo el código `unsafe`
//! (FFI con los frameworks del sistema) vive en `crates/platform`, tras APIs
//! seguras, y cada sistema tiene su backend.
#![forbid(unsafe_code)]
// Windows: app de escritorio sin ventana de consola. Los logs ya se escriben en
// `%LOCALAPPDATA%\Midulive\Logs\midulive.log`, así que no hace falta el cmd ni en
// debug. Se excluye `test` para que `cargo test` conserve su salida por consola.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
// Fuera de macOS el backend de `platform` es el stub, cuyos tipos (frames, GPU,
// sesiones) no tienen valores: el compilador ve inalcanzable todo lo que viene
// después de crearlos. Es esperado hasta que exista un backend real.
#![cfg_attr(not(target_os = "macos"), allow(unreachable_code, unused_variables, unused_mut, clippy::drop_non_drop))]

#[macro_use]
mod i18n;
mod config;
mod engine;
mod logging;
mod obs_import;
mod selftest;
mod twitch;
mod updater;
mod youtube;
mod ui;

fn main() {
    // WebKit (fuentes de navegador) usa en este proceso su propio asignador, cuyo
    // hilo de limpieza suspende periódicamente todos los hilos (también los de
    // audio y composición) y gasta ~1,5 puntos de CPU con una página abierta. Con
    // el `malloc` del sistema (`Malloc=1`) no existe ese hilo. Sólo afecta a este
    // proceso (la página se ejecuta en el suyo).
    //
    // La variable tiene que estar en el entorno desde el principio: al abrir la
    // app la pone LaunchServices (`LSEnvironment` del Info.plist). Lanzada de otro
    // modo (`cargo run`, terminal), el proceso se reemplaza a sí mismo con ella
    // (`exec`, mismo PID): cambiar el entorno en marcha no es seguro, porque los
    // frameworks del sistema ya han creado hilos que podrían leerlo a la vez.
    // Sólo en macOS: en Windows y Linux no hay WebKit embebido (ni esa variable).
    if cfg!(target_os = "macos") && std::env::var_os("Malloc").is_none() {
        relaunch_with_env("Malloc", "1");
    }
    logging::init();
    // En macOS el texto es «macOS <versión>»; en otros sistemas, su nombre y versión si se conoce.
    let os = if cfg!(target_os = "macos") {
        format!("macOS {}", platform::system::os_version())
    } else {
        format!("{} {}", std::env::consts::OS, platform::system::os_version()).trim_end().to_string()
    };
    log::info!(
        "Midulive {} · {} · {}",
        env!("CARGO_PKG_VERSION"),
        os,
        platform::system::cpu_brand(),
    );
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--import-obs") {
        std::process::exit(obs_import::cli(&args));
    }
    if args.iter().any(|a| a == "--selftest") {
        // La prueba corre en un hilo; el principal atiende el run loop como en la app real
        // (AVFoundation lo necesita para entregar muestras).
        std::thread::spawn(move || std::process::exit(selftest::run(&args)));
        // Las fuentes de navegador necesitan NSApplication (sin icono en el Dock).
        platform::system::run_headless();
    }
    ui::run();
}

/// Reemplaza el proceso por el mismo ejecutable, con los mismos argumentos y
/// `key=value` en el entorno. Sólo vuelve si no se pudo (y se sigue sin ella).
///
/// Es un arreglo del asignador de WebKit en macOS; en otros sistemas no se usa.
#[cfg(target_os = "macos")]
fn relaunch_with_env(key: &str, value: &str) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_else(|| exe.clone().into_os_string());
    let error = std::process::Command::new(&exe).arg0(arg0).args(args).env(key, value).exec();
    eprintln!("[WARN] No se pudo relanzar con {key}={value}: {error}");
}

/// Fuera de macOS no hay nada que relanzar: el asignador de WebKit es suyo.
#[cfg(not(target_os = "macos"))]
fn relaunch_with_env(_key: &str, _value: &str) {}
