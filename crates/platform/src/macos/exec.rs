// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Colas de ejecución: hilo principal, segundo plano y cola serie (GCD).

use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use objc2::MainThreadMarker;

/// Prueba de que se está en el hilo principal (los tipos de AppKit/WebKit sólo
/// se pueden usar ahí). No es `Send`.
#[derive(Clone, Copy)]
pub struct MainThread(MainThreadMarker);

impl MainThread {
    pub(crate) fn marker(self) -> MainThreadMarker {
        self.0
    }
}

/// Prioridad del trabajo en segundo plano.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qos {
    /// Trabajo que alguien espera.
    UserInitiated,
    /// Trabajo de fondo sin plazo estricto.
    Utility,
}

/// Ejecuta `f` en el hilo principal (cola principal de GCD).
pub fn run_on_main(f: impl FnOnce(MainThread) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        if let Some(marker) = MainThreadMarker::new() {
            f(MainThread(marker));
        }
    });
}

/// Ejecuta `work` en la cola global de GCD con la prioridad `qos`.
pub fn spawn_on_background(qos: Qos, work: impl FnOnce() + Send + 'static) {
    let qos = match qos {
        Qos::UserInitiated => DispatchQoS::UserInitiated,
        Qos::Utility => DispatchQoS::Utility,
    };
    DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(qos)).exec_async(work);
}

/// Cola serie: el trabajo se ejecuta de uno en uno y en orden.
pub struct SerialQueue(DispatchRetained<DispatchQueue>);

impl SerialQueue {
    pub fn new(label: &str) -> Self {
        Self(DispatchQueue::new(label, None))
    }

    pub fn run(&self, work: impl FnOnce() + Send + 'static) {
        self.0.exec_async(work);
    }
}
