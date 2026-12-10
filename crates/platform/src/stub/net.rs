//! Espera de lectura (reserva): sin despertador; quien llama sondea con plazos.

use std::net::TcpStream;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Data,
    Woken,
    TimedOut,
}

/// Despertador inerte.
pub struct Waker;

impl Waker {
    pub fn wake(&self) {}
}

/// Receptor inerte (no se llega a crear).
pub struct WakeReceiver;

/// Sin despertador: quien llama sondea con plazos de lectura.
pub fn wake_pair() -> Option<(Waker, WakeReceiver)> {
    None
}

/// Sin sondeo del sistema: duerme el plazo (acotado) y devuelve `TimedOut`.
pub fn wait_readable(_sock: &TcpStream, _wake: &WakeReceiver, timeout: Duration) -> Readiness {
    std::thread::sleep(timeout.min(Duration::from_millis(150)));
    Readiness::TimedOut
}
