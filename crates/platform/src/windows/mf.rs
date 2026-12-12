// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Arranque y parada de Media Foundation por hilo.
//!
//! `MFStartup` es reentrante y cada llamada se equilibra con un `MFShutdown`
//! del mismo hilo. El guardia se guarda junto a los objetos que lo necesitan
//! (el lector de archivos o la captura de cámara) para que sigan vivos hasta
//! que se sueltan.

use windows::Win32::Media::MediaFoundation::{MFSTARTUP_FULL, MFShutdown, MFStartup, MF_VERSION};

pub(crate) struct MfGuard;

impl Drop for MfGuard {
    fn drop(&mut self) {
        // SAFETY: equilibra el `MFStartup` de este mismo hilo.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

pub(crate) fn mf_init() -> Result<MfGuard, i32> {
    // SAFETY: inicializa Media Foundation en el proceso.
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| e.code().0)?;
    Ok(MfGuard)
}
