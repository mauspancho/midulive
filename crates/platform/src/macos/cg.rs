//! CoreGraphics: espacios de color, contextos de mapa de bits y pantallas.

use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, kCGColorSpaceExtendedLinearSRGB, kCGColorSpaceSRGB,
};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::LazyLock;

struct CachedSpace(Option<CFRetained<CGColorSpace>>);

// SAFETY: CGColorSpace es inmutable y thread-safe en CoreGraphics.
unsafe impl Send for CachedSpace {}
// SAFETY: ver `Send`.
unsafe impl Sync for CachedSpace {}

static SRGB: LazyLock<CachedSpace> = LazyLock::new(|| {
    // SAFETY: constante inmutable del framework.
    CachedSpace(CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })))
});

static LINEAR_SRGB: LazyLock<CachedSpace> = LazyLock::new(|| {
    // SAFETY: constante inmutable del framework.
    CachedSpace(CGColorSpace::with_name(Some(unsafe { kCGColorSpaceExtendedLinearSRGB })))
});

/// Espacio de color sRGB.
pub fn srgb() -> Option<CFRetained<CGColorSpace>> {
    SRGB.0.clone()
}

/// Espacio sRGB lineal extendido (el de trabajo de CoreImage).
pub fn extended_linear_srgb() -> Option<CFRetained<CGColorSpace>> {
    LINEAR_SRGB.0.clone()
}

/// Contexto de mapa de bits con memoria propia (la reserva CoreGraphics).
pub fn bitmap_context(
    width: usize,
    height: usize,
    bits_per_component: usize,
    color_space: &CGColorSpace,
    bitmap_info: u32,
) -> Option<CFRetained<CGContext>> {
    // SAFETY: con datos nulos y paso 0, CoreGraphics reserva y gestiona la
    // memoria del contexto; los parámetros no válidos devuelven nulo.
    unsafe {
        CGBitmapContextCreate(std::ptr::null_mut(), width, height, bits_per_component, 0, Some(color_space), bitmap_info)
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
}

#[link(name = "ColorSync", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFUUIDCreateString(alloc: *const c_void, uuid: *const c_void) -> *mut CFString;
    fn CFRelease(cf: *const c_void);
}

/// Pantallas activas (`CGDirectDisplayID`), hasta 16.
pub fn active_displays() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: `ids` tiene sitio para `ids.len()` identificadores y `count` es local.
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
        return Vec::new();
    }
    ids[..(count as usize).min(ids.len())].to_vec()
}

/// UUID de una pantalla (vacío si no lo tiene).
pub fn display_uuid(id: u32) -> String {
    // SAFETY: devuelve un CFUUID con +1 (o nulo), que se suelta tras usarlo;
    // CFUUIDCreateString devuelve un CFString con +1 que pasa a CFRetained.
    unsafe {
        let uuid = CGDisplayCreateUUIDFromDisplayID(id);
        if uuid.is_null() {
            return String::new();
        }
        let text = CFUUIDCreateString(std::ptr::null(), uuid);
        CFRelease(uuid);
        NonNull::new(text).map(|p| CFRetained::from_raw(p).to_string()).unwrap_or_default()
    }
}
