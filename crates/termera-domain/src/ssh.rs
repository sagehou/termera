// SPDX-License-Identifier: GPL-3.0-only

use std::{net::IpAddr, num::NonZeroU16};

use crate::{CapabilityFuture, Error, RequestContext, model::valid_host};

pub type SshFingerprint = [u8; 32];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshEndpoint {
    host: String,
    port: NonZeroU16,
}

impl SshEndpoint {
    pub fn new(host: &str, port: NonZeroU16) -> Result<Self, Error> {
        if host.len() > 253 || !valid_host(host) {
            return Err(Error::InvalidInput);
        }
        let host = host
            .parse::<IpAddr>()
            .map_or_else(|_| host.to_ascii_lowercase(), |address| address.to_string());
        Ok(Self { host, port })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub const fn port(&self) -> u16 {
        self.port.get()
    }
}

/// Host trust is scoped to the request's owner and the exact endpoint.
pub trait HostKeyStore: Send + Sync {
    fn trusted_host_key<'a>(
        &'a self,
        request: RequestContext<'a>,
        endpoint: &'a SshEndpoint,
    ) -> CapabilityFuture<'a, Option<SshFingerprint>>;

    /// Set, rotate or remove a fingerprint verified through a trusted source.
    /// Return `Conflict` when the current value differs from `expected`.
    fn set_trusted_host_key<'a>(
        &'a self,
        request: RequestContext<'a>,
        endpoint: &'a SshEndpoint,
        expected: Option<SshFingerprint>,
        replacement: Option<SshFingerprint>,
    ) -> CapabilityFuture<'a, ()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_identity_without_merging_dns_search_names() {
        let port = NonZeroU16::new(22).unwrap();
        assert_eq!(
            SshEndpoint::new("Example.TEST", port).unwrap().host(),
            "example.test"
        );
        assert_eq!(
            SshEndpoint::new("2001:0db8::1", port).unwrap().host(),
            "2001:db8::1"
        );
        assert_ne!(
            SshEndpoint::new("host.test", port),
            SshEndpoint::new("host.test.", port)
        );
        assert_eq!(
            SshEndpoint::new("host\nother", port),
            Err(Error::InvalidInput)
        );
    }
}
