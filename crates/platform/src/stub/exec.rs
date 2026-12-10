// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Colas de ejecución (reserva): hilos del sistema, sin hilo principal real.

use std::marker::PhantomData;
use std::sync::mpsc::{Sender, channel};

/// Prueba de que se está en «el hilo principal». Sólo se construye aquí.
/// Como en macOS, no es `Send` ni `Sync` (el puntero crudo lo impide).
#[derive(Clone, Copy)]
pub struct MainThread(pub(super) PhantomData<*const ()>);

/// Prioridad del trabajo en segundo plano (esta reserva la ignora).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qos {
    UserInitiated,
    Utility,
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(work) {
        log::error!("No se pudo crear el hilo {name}: {e}");
    }
}

/// Ejecuta `f` en un hilo nuevo (no hay hilo principal que respetar).
pub fn run_on_main(f: impl FnOnce(MainThread) + Send + 'static) {
    spawn("midulive-main", move || f(MainThread(PhantomData)));
}

/// Ejecuta `work` en un hilo nuevo.
pub fn spawn_on_background(_qos: Qos, work: impl FnOnce() + Send + 'static) {
    spawn("midulive-background", work);
}

/// Cola serie: un único hilo que ejecuta el trabajo en orden.
pub struct SerialQueue(Option<Sender<Box<dyn FnOnce() + Send>>>);

impl SerialQueue {
    pub fn new(label: &str) -> Self {
        let clean: String = label.chars().filter(|&c| c != '\0').collect();
        let (tx, rx) = channel::<Box<dyn FnOnce() + Send>>();
        let spawned = std::thread::Builder::new().name(clean).spawn(move || {
            for work in rx {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            }
        });
        if let Err(e) = spawned {
            log::error!("No se pudo crear el hilo de la cola {label}: {e}");
            return Self(None);
        }
        Self(Some(tx))
    }

    pub fn run(&self, work: impl FnOnce() + Send + 'static) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(Box::new(work));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn background_and_main_run_the_closure() {
        let (tx, rx) = channel();
        let tx2 = tx.clone();
        spawn_on_background(Qos::Utility, move || tx.send(1).unwrap());
        run_on_main(move |_| tx2.send(2).unwrap());
        let mut got = [
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ];
        got.sort();
        assert_eq!(got, [1, 2]);
    }

    #[test]
    fn serial_queue_keeps_order() {
        let queue = SerialQueue::new("test.serial");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = channel();
        for i in 0..20 {
            let seen = seen.clone();
            queue.run(move || seen.lock().unwrap().push(i));
        }
        queue.run(move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(*seen.lock().unwrap(), (0..20).collect::<Vec<_>>());
    }
}
