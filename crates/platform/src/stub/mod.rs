// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Backend de reserva para sistemas sin implementación: nunca entra en
//! pánico, devuelve `None`, vacío o `Err(Unsupported)`.

pub mod capture;
pub mod draw;
pub mod encode;
pub mod exec;
pub mod frame;
pub mod input;
pub mod media;
pub mod net;
pub mod render;
pub mod segment;
pub mod system;
pub mod web;

#[cfg(test)]
mod tests {
    #[test]
    fn unsupported_reads_as_error() {
        let e: Box<dyn std::error::Error> = Box::new(crate::Unsupported);
        assert_eq!(e.to_string(), "not supported on this platform");
    }
}
