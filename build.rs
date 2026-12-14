/// Ajustes que se incrustan al compilar (los leen `option_env!`). No van en el
/// código: cada build usa los suyos, del entorno o de `.env.local` (ignorado por git).
const BUILD_SETTINGS: [&str; 3] =
    ["MIDULIVE_TWITCH_CLIENT_ID", "MIDULIVE_YOUTUBE_CLIENT_ID", "MIDULIVE_YOUTUBE_CLIENT_SECRET"];

fn main() {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());

    // Incrusta Info.plist en el binario para que macOS muestre los diálogos de
    // permisos (cámara, micrófono) también al ejecutar con `cargo run`, sin bundle.
    // Sólo en macOS: `-sectcreate` es del enlazador de Apple y no existe en otros sistemas.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        let plist = root.join("resources/Info.plist");
        println!("cargo:rerun-if-changed={}", plist.display());
        println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}", plist.display());
    }

    // Lo que ya viene en el entorno manda sobre `.env.local`. Si el archivo no
    // existe no se vigila (Cargo recompilaría siempre): tras crearlo, `touch build.rs`.
    for key in BUILD_SETTINGS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let env_file = root.join(".env.local");
    if let Ok(text) = std::fs::read_to_string(&env_file) {
        println!("cargo:rerun-if-changed={}", env_file.display());
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            if BUILD_SETTINGS.contains(&key) && !value.is_empty() && std::env::var_os(key).is_none() {
                println!("cargo:rustc-env={key}={value}");
            }
        }
    }

    // Icono y version del .exe en Windows. Se compila con windres (toolchain
    // GNU); con MSVC se omite y el binario queda sin icono, que es lo que usa
    // CI para comprobar que compila.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "gnu")
    {
        embed_windows_resources(&root);
    }
}

/// Compila un `.rc` con el icono y la version para incrustarlos en el `.exe`.
/// Si `windres` no esta disponible, avisa y sigue: el icono es cosmetico.
fn embed_windows_resources(root: &std::path::Path) {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let icon = root.join("resources/AppIcon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if std::fs::copy(&icon, out.join("AppIcon.ico")).is_err() {
        println!("cargo:warning=no se pudo copiar AppIcon.ico");
        return;
    }

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut parts = version.split('.').map(|part| part.parse::<u16>().unwrap_or(0));
    let (a, b, c, d) = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    let rc = format!(
        r#"1 ICON "AppIcon.ico"
1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "mauspancho\0"
      VALUE "FileDescription", "Midulive\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "InternalName", "midulive\0"
      VALUE "OriginalFilename", "midulive.exe\0"
      VALUE "ProductName", "Midulive\0"
      VALUE "ProductVersion", "{version}\0"
      VALUE "LegalCopyright", "GPL-3.0-only. Based on Midulive by midudev.\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let rc_path = out.join("midulive.rc");
    if std::fs::write(&rc_path, rc).is_err() {
        println!("cargo:warning=no se pudo escribir midulive.rc");
        return;
    }
    let object = out.join("midulive.res.o");
    let status = std::process::Command::new("windres")
        .current_dir(&out)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&object)
        .arg(&rc_path)
        .status();
    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", object.display());
        }
        _ => println!("cargo:warning=windres no disponible; el .exe se genera sin icono"),
    }
}
