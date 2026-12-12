// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Inicialización de COM por hilo.
//!
//! Los objetos COM de WASAPI y Media Foundation no cruzan de hilo: cada hilo
//! que los usa inicializa COM y conserva el guardia mientras dura el trabajo.
//! Si el hilo ya estaba inicializado con otro modelo de apartamento no se
//! deshace al final (no lo pedimos nosotros).

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// COM inicializado en el hilo actual (sólo se deshace si lo inicializamos).
pub(crate) struct ComGuard {
    initialized: bool,
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: equilibra el `CoInitializeEx` de este mismo hilo.
            unsafe { CoUninitialize() };
        }
    }
}

pub(crate) fn com_init() -> Result<ComGuard, i32> {
    // SAFETY: COM se inicializa para el hilo actual.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_ok() {
        Ok(ComGuard { initialized: true })
    } else if hr == RPC_E_CHANGED_MODE {
        // Ya estaba inicializado con otro modelo; se puede usar igual.
        Ok(ComGuard { initialized: false })
    } else {
        Err(hr.0)
    }
}
