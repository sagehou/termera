// SPDX-License-Identifier: GPL-3.0-only

/// The host platform an operations adapter runs on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostPlatform {
    Linux,
    Macos,
    Windows,
    Android,
    Other,
}

impl HostPlatform {
    pub const fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "android") {
            Self::Android
        } else {
            Self::Other
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
            Self::Windows => "windows",
            Self::Android => "android",
            Self::Other => "other",
        }
    }

    /// Whether the current increment has a host-metrics reader for this platform.
    pub const fn supports_host_metrics(self) -> bool {
        matches!(self, Self::Linux | Self::Windows)
    }

    /// Whether the current increment has a firewall command adapter for this platform.
    pub const fn supports_firewall(self) -> bool {
        matches!(self, Self::Linux)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_platform_has_a_stable_code() {
        for platform in [
            HostPlatform::Linux,
            HostPlatform::Macos,
            HostPlatform::Windows,
            HostPlatform::Android,
            HostPlatform::Other,
        ] {
            assert!(!platform.code().is_empty());
        }
        assert!(HostPlatform::Linux.supports_host_metrics());
        assert!(HostPlatform::Linux.supports_firewall());
    }
}
