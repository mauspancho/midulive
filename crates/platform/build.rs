// Copia WebView2Loader.dll al directorio de salida para que
// el ejecutable pueda cargar WebView2 sin instalar el runtime en el sistema.
use std::path::PathBuf;

fn main() {
    // Determinar el directorio de salida (donde se genera el ejecutable).
    // cargo build coloca el binario en target/debug/ o target/release/.
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join("debug");
    // También probar target/release por si acaso.
    let release_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join("release");

    let dll_source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("webview2").join("WebView2Loader.dll");

    for target_dir in [&out_dir, &release_dir] {
        if target_dir.exists() {
            let dll_target = target_dir.join("WebView2Loader.dll");
            if let Err(e) = std::fs::copy(&dll_source, &dll_target) {
                eprintln!("No se pudo copiar WebView2Loader.dll a {:?}: {}", dll_target, e);
            } else {
                println!("cargo:rerun-if-changed={}", dll_source.display());
            }
        }
    }
}
