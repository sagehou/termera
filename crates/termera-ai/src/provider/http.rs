// SPDX-License-Identifier: GPL-3.0-only

//! The production provider transport: one HTTP/1.1 request with bounded,
//! cancellable body streaming over TLS.
//!
//! Redirects, proxies, retries and content codings are disabled. Request header
//! values are never rendered in a log or an error.

use std::time::Duration;

use reqwest::{
    Client,
    header::{ACCEPT_ENCODING, CONTENT_TYPE},
};
use rustls::{ClientConfig, RootCertStore};
use termera_domain::{CapabilityFuture, Error};
use tokio::time::Instant as TokioInstant;
use webpki_roots::TLS_SERVER_ROOTS;

use super::{ModelBody, ModelRequest, ModelResponse, ModelTransport};
use crate::runtime::CallScope;

/// Time allowed to establish the connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a blocked read re-checks cancellation.
const RECEIVE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A reqwest transport with a preconfigured rustls trust store.
pub struct HttpTransport {
    client: Client,
}

impl HttpTransport {
    pub fn new() -> Result<Self, Error> {
        // `rustls-no-provider` leaves provider selection to the application.
        // `ring` is the provider this workspace enables; installing it here
        // keeps `ClientConfig::builder` deterministic. The deprecation note
        // concerns a post-quantum default this workspace does not enable.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut roots = RootCertStore::empty();
        roots.extend(TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .tls_backend_preconfigured(config)
            .build()
            .map_err(|_| Error::Internal)?;
        Ok(Self { client })
    }
}

impl ModelTransport for HttpTransport {
    fn send<'a>(
        &'a self,
        request: ModelRequest,
        scope: &'a CallScope,
    ) -> CapabilityFuture<'a, ModelResponse> {
        Box::pin(async move {
            scope.check()?;
            let mut builder = self
                .client
                .post(request.url())
                .header(ACCEPT_ENCODING, "identity")
                .body(request.body().to_vec());
            for (name, value) in request.headers() {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let deadline = TokioInstant::now() + request.timeout();
            let timeout = tokio::time::sleep_until(deadline);
            tokio::pin!(timeout);
            let mut sending = Box::pin(builder.send());
            let mut tick = tokio::time::interval(RECEIVE_POLL_INTERVAL);
            let response = loop {
                tokio::select! {
                    result = &mut sending => break result.map_err(http_error)?,
                    _ = tick.tick() => scope.check()?,
                    _ = &mut timeout => return Err(Error::DeadlineExceeded),
                }
            };
            scope.check()?;
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            Ok(ModelResponse::new(
                status,
                content_type,
                Box::new(HttpBody {
                    response,
                    scope: scope.clone(),
                }),
            ))
        })
    }
}

struct HttpBody {
    response: reqwest::Response,
    scope: CallScope,
}

impl ModelBody for HttpBody {
    fn next_chunk<'a>(&'a mut self) -> CapabilityFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let Self { response, scope } = self;
            scope.check()?;
            let mut next = Box::pin(response.chunk());
            let mut tick = tokio::time::interval(RECEIVE_POLL_INTERVAL);
            loop {
                tokio::select! {
                    result = &mut next => {
                        return result
                            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                            .map_err(http_error);
                    }
                    _ = tick.tick() => scope.check()?,
                }
            }
        })
    }
}

fn http_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::DeadlineExceeded
    } else {
        Error::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_production_transport_builds_a_client() {
        assert!(HttpTransport::new().is_ok());
    }
}
