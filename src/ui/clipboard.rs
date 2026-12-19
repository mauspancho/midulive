//! Portapapeles interno de escenas y fuentes.
//!
//! Vive dentro de la app: copiar una fuente no pisa el texto
//! que el usuario tenga en el portapapeles del sistema.
#[cfg(target_os = "macos")]

use crate::config::{Scene, Source, new_id};

#[derive(Clone, Debug)]
pub enum Clip {
    Scene(Scene),
    Source(Source),
}

impl Clip {
    pub fn label(&self) -> String {
        match self {
            Clip::Scene(scene) => trf!("Escena Â«{}Â»", "Scene â€œ{}â€", scene.name),
            Clip::Source(source) => trf!("Fuente Â«{}Â»", "Source â€œ{}â€", source.name),
        }
    }
}

/// Desplazamiento de cada pegado sobre una posiciÃ³n ya ocupada, para que la copia se vea.
const PASTE_OFFSET: f32 = 24.;

/// `name` si estÃ¡ libre; si no, Â«name (copia)Â», Â«name (copia 2)Â»â€¦
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let base = strip_copy_suffix(name);
    (1..)
        .map(|n| if n == 1 { trf!("{base} (copia)", "{base} (copy)") } else { trf!("{base} (copia {n})", "{base} (copy {n})") })
        .find(|candidate| !taken(candidate))
        .expect("siempre hay un nombre libre")
}

/// Quita el sufijo de copia, en cualquiera de los dos idiomas.
fn strip_copy_suffix(name: &str) -> &str {
    let Some(rest) = name.strip_suffix(')') else { return name };
    for marker in [" (copia", " (copy"] {
        let Some(open) = rest.rfind(marker) else { continue };
        let tail = &rest[open + marker.len()..];
        if tail.is_empty() || (tail.starts_with(' ') && tail[1..].parse::<u32>().is_ok()) {
            return &name[..open];
        }
    }
    name
}

/// Copia de `source` lista para `scene`: id nuevo, nombre libre y, si su
/// posiciÃ³n ya estÃ¡ ocupada, desplazada para que no quede tapando a otra.
pub fn source_for(scene: &Scene, source: &Source) -> Source {
    let mut copy = source.clone();
    copy.id = new_id();
    copy.name = unique_name(&source.name, |n| scene.sources.iter().any(|s| s.name == n));
    for _ in 0..64 {
        if !scene.sources.iter().any(|s| s.x == copy.x && s.y == copy.y) {
            break;
        }
        copy.x += PASTE_OFFSET;
        copy.y += PASTE_OFFSET;
    }
    // En el lienzo vertical, igual.
    if let Some(mut vertical) = copy.vertical {
        for _ in 0..64 {
            let taken = scene.sources.iter().filter_map(|s| s.vertical).any(|l| l.x == vertical.x && l.y == vertical.y);
            if !taken {
                break;
            }
            vertical.x += PASTE_OFFSET;
            vertical.y += PASTE_OFFSET;
        }
        copy.vertical = Some(vertical);
    }
    copy
}

/// Copia de `scene` con ids nuevos y un nombre que no choque con `scenes`.
pub fn scene_for(scenes: &[Scene], scene: &Scene) -> Scene {
    let mut copy = scene.clone();
    copy.id = new_id();
    copy.name = unique_name(&scene.name, |n| scenes.iter().any(|s| s.name == n));
    for source in &mut copy.sources {
        source.id = new_id();
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SourceKind;

    #[core::prelude::v1::test]
    fn names() {
        let taken = ["CÃ¡mara", "CÃ¡mara (copia)", "Fondo (copia 2)"];
        let is_taken = |n: &str| taken.contains(&n);
        assert_eq!(unique_name("Texto", is_taken), "Texto");
        assert_eq!(unique_name("CÃ¡mara", is_taken), "CÃ¡mara (copia 2)");
        assert_eq!(unique_name("CÃ¡mara (copia)", is_taken), "CÃ¡mara (copia 2)");
        assert_eq!(unique_name("Fondo (copia 2)", is_taken), "Fondo (copia)");
        assert_eq!(strip_copy_suffix("Plan (copiar)"), "Plan (copiar)");
    }

    #[core::prelude::v1::test]
    fn pasting_into_an_empty_scene_keeps_name_and_position() {
        let source = Source::new("Color", SourceKind::Color { rgb: 0 }, (1920, 1080));
        let copy = source_for(&Scene::new("Otra"), &source);
        assert_eq!((copy.name.as_str(), copy.x, copy.y), ("Color", 0., 0.));
    }
}
