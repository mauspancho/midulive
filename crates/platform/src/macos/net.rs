//! Espera de lectura en un socket con despertador: el hilo duerme hasta que
//! llegan datos, alguien lo despierta (`Waker`) o pasa el plazo.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// Resultado de `wait_readable`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Hay algo que leer del socket (o se cerró).
    Data,
    /// Sólo se despertó el hilo; el despertador ya está vacío.
    Woken,
    /// Pasó el plazo sin nada.
    TimedOut,
}

/// Extremo que despierta al hilo.
pub struct Waker(UnixStream);

impl Waker {
    pub fn wake(&self) {
        // No bloquea: si ya hay bytes pendientes, el hilo despertará igual.
        let _ = (&self.0).write(&[1]);
    }
}

/// Extremo del hilo: se vuelve legible con cada `Waker::wake`.
pub struct WakeReceiver(UnixStream);

impl WakeReceiver {
    fn drain(&self) {
        let mut buf = [0u8; 64];
        let mut stream = &self.0;
        while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
    }
}

/// Par despertador/receptor, o `None` si el sistema no lo permite (el hilo
/// sondea entonces con plazos de lectura).
pub fn wake_pair() -> Option<(Waker, WakeReceiver)> {
    UnixStream::pair()
        .and_then(|(a, b)| {
            a.set_nonblocking(true)?;
            b.set_nonblocking(true)?;
            Ok((Waker(a), WakeReceiver(b)))
        })
        .map_err(|e| log::warn!("Chat de Twitch: sin despertador ({e})"))
        .ok()
}

/// Espera a que `sock` tenga datos (o se cierre), a que se despierte el hilo o
/// a que pase `timeout`.
pub fn wait_readable(sock: &TcpStream, wake: &WakeReceiver, timeout: Duration) -> Readiness {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [PollFd::new(sock, PollFlags::IN), PollFd::new(&wake.0, PollFlags::IN)];
    // Se redondea hacia arriba al milisegundo (como antes): nunca antes de tiempo.
    let millis = timeout.as_millis().min(i32::MAX as u128 - 1) as i64 + 1;
    let timeout = Timespec { tv_sec: millis / 1000, tv_nsec: (millis % 1000) * 1_000_000 };
    let ready = poll(&mut fds, Some(&timeout)).unwrap_or(0);
    let (sock_events, wake_events) = (fds[0].revents(), fds[1].revents());
    let woken = !wake_events.is_empty();
    if woken {
        wake.drain();
    }
    if ready > 0 && !sock_events.is_empty() {
        Readiness::Data
    } else if woken {
        Readiness::Woken
    } else {
        Readiness::TimedOut
    }
}
