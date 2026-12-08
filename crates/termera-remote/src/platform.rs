// SPDX-License-Identifier: GPL-3.0-only

//! Explicit platform support for each remote-desktop adapter.

use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
    Android,
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "android")]
        {
            Self::Android
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "windows",
            target_os = "android"
        )))]
        {
            Self::Other
        }
    }

    pub const fn desktop(self) -> bool {
        matches!(self, Self::Linux | Self::MacOs | Self::Windows)
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Linux => "Linux",
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
            Self::Android => "Android",
            Self::Other => "other",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Protocol {
    Vnc,
    Rdp,
    Spice,
    X11,
}

impl Protocol {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vnc => "VNC",
            Self::Rdp => "RDP",
            Self::Spice => "SPICE",
            Self::X11 => "X11",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// The adapter is implemented and has a repository fixture or hosted test.
    Implemented,
    /// The adapter boundary exists, but the media/provider engine is not
    /// approved for this increment.
    Blocked,
    /// The platform cannot host this adapter.
    Unsupported,
}

#[derive(Clone, Copy, Debug)]
pub struct ProtocolCapabilities {
    pub protocol: Protocol,
    pub status: Status,
    pub encryption: &'static str,
    pub authentication: &'static str,
    pub clipboard: bool,
    pub resize: bool,
    pub multi_monitor: bool,
    /// Where the acceptance evidence comes from, or why it is missing.
    pub evidence: &'static str,
    pub limitation: &'static str,
}

/// Capability records for the requested platform. A `Blocked` record is a
/// deliberate boundary, not a silently stubbed operation.
pub fn capabilities(platform: Platform) -> [ProtocolCapabilities; 4] {
    let vnc = if platform.desktop() {
        Status::Implemented
    } else {
        Status::Unsupported
    };
    let rdp = if platform.desktop() {
        Status::Implemented
    } else {
        Status::Unsupported
    };
    let x11 = if platform.desktop() {
        Status::Implemented
    } else {
        Status::Unsupported
    };
    [
        ProtocolCapabilities {
            protocol: Protocol::Vnc,
            status: vnc,
            encryption: "RFB transport is not encrypted; VncAuth challenge only",
            authentication: "None and VncAuth (DES challenge)",
            clipboard: true,
            resize: true,
            multi_monitor: true,
            evidence: "TigerVNC interoperability fixture and hosted cross-platform unit tests",
            limitation: "No VeNCrypt/TLS or Apple ARD authentication; clipboard is ISO 8859-1",
        },
        ProtocolCapabilities {
            protocol: Protocol::Rdp,
            status: rdp,
            encryption: "TLS 1.2/1.3 with CredSSP/NLA; legacy RDP security disabled",
            authentication: "NTLMv2 through CredSSP; owner-approved certificate fingerprint",
            clipboard: true,
            resize: true,
            multi_monitor: true,
            evidence: "Hosted connection, configuration, keymap and failure-path tests; a real xrdp session remains a P23 item",
            limitation: "Bitmap updates only; H.264/GFX and UDP multitransport remain disabled",
        },
        ProtocolCapabilities {
            protocol: Protocol::Spice,
            status: Status::Blocked,
            encryption: "Not enabled",
            authentication: "Not enabled",
            clipboard: false,
            resize: false,
            multi_monitor: false,
            evidence: "No approved provider or QEMU/SPICE fixture in this increment",
            limitation: "spice-gtk needs native packaging; the pure-Rust candidate is experimental and unapproved",
        },
        ProtocolCapabilities {
            protocol: Protocol::X11,
            status: x11,
            encryption: "SSH transport",
            authentication: "SSH host key and MIT-MAGIC-COOKIE-1 fake cookie",
            clipboard: true,
            resize: false,
            multi_monitor: false,
            evidence: "Loopback SSH X11 broker fixture and hosted display-endpoint tests",
            limitation: "Requires an external local X server; Android and Web can not host it",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_capabilities_are_implemented_and_mobile_claims_are_not_made() {
        for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
            let records = capabilities(platform);
            assert_eq!(records.len(), 4);
            assert_eq!(records[0].status, Status::Implemented);
            assert_eq!(records[1].status, Status::Implemented);
            assert_eq!(records[2].status, Status::Blocked);
            assert_eq!(records[3].status, Status::Implemented);
        }
        let android = capabilities(Platform::Android);
        assert_eq!(android[0].status, Status::Unsupported);
        assert_eq!(android[1].status, Status::Unsupported);
        assert_eq!(android[3].status, Status::Unsupported);
        assert_eq!(android[0].protocol.name(), "VNC");
        assert!(Platform::Linux.desktop());
        assert!(!Platform::Other.desktop());
    }
}
