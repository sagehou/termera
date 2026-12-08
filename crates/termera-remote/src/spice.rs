// SPDX-License-Identifier: GPL-3.0-only

//! SPICE provider boundary.
//!
//! The adapter is deliberately blocked in this increment. The evaluated
//! providers do not meet the repository's dependency, licensing, and
//! acceptance rules yet:
//!
//! - spice-gtk is a native GObject library with LGPL packaging, a GLib main
//!   loop, and a display/audio input surface that needs a per-platform loader;
//!   no hosted QEMU/SPICE fixture is available in this increment.
//! - the pure-Rust `spice-client` candidate is experimental, reports a
//!   deprecated/ambiguous GPL metadata value, has no clipboard or TLS, and
//!   does not publish frames after its event loop takes ownership of the
//!   display channels.
//!
//! Keeping the boundary explicit is safer than silently presenting a partial
//! desktop. `Session::start` returns `unsupported`, and the capability record
//! is `Status::Blocked` until a provider passes the P19 criteria.

use std::fmt;

use zeroize::Zeroizing;

use crate::Failure;

/// Configuration accepted by the boundary, so callers and the Web service can
/// validate a saved SPICE endpoint before reporting it unavailable.
#[derive(Eq, PartialEq)]
pub struct SpiceConfig {
    pub host: String,
    pub port: u16,
    pub password: Option<Zeroizing<String>>,
}

impl SpiceConfig {
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self, Failure> {
        let config = Self {
            host: host.into(),
            port,
            password: None,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), Failure> {
        if self.host.trim().is_empty()
            || self.host.chars().any(char::is_control)
            || self.port == 0
        {
            return Err(Failure::Input);
        }
        Ok(())
    }

    /// The provider and fixture work that must land before this endpoint can
    /// open a session.
    pub const fn missing_requirements() -> &'static [&'static str] {
        &[
            "an approved native or pure-Rust SPICE display/input provider",
            "LGPL packaging and dynamic-loader review for spice-gtk",
            "a hosted QEMU/SPICE display, input and clipboard fixture",
            "authentication, TLS, codec and multi-monitor acceptance evidence",
        ]
    }
}

impl fmt::Debug for SpiceConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SpiceConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| ".."))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spice_boundary_validates_endpoints_and_reports_its_gap() {
        assert!(SpiceConfig::new("spice.example", 5930).is_ok());
        assert_eq!(SpiceConfig::new("", 5930), Err(Failure::Input));
        assert_eq!(SpiceConfig::new("spice.example", 0), Err(Failure::Input));
        assert_eq!(SpiceConfig::missing_requirements().len(), 4);
        let config = SpiceConfig {
            password: Some(Zeroizing::new("not-logged".into())),
            ..SpiceConfig::new("spice.example", 5930).unwrap()
        };
        assert!(!format!("{config:?}").contains("not-logged"));
    }
}
