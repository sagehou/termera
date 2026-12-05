// SPDX-License-Identifier: GPL-3.0-only

//! HTTP transport for the S3 provider.
//!
//! `object_store` accepts a custom [`HttpConnector`], so this module supplies
//! one that only reaches the configured origin. The reqwest client reuses the
//! WebDAV TLS configuration and adds a no-redirect, no-proxy policy. Only
//! bodyless `GET` and `HEAD` requests are forwarded.
//!
//! Status codes and headers are passed to `object_store` unchanged so its own
//! error mapping, `Content-Range` validation, and metadata parsing keep
//! working. Bodies are capped while they stream: a ranged `GET` must answer
//! `206 Partial Content` and may carry at most one maximum read (64 KiB), while
//! listings and error responses stop at 2 MiB. HEAD responses always report an
//! empty body.
//!
//! [`S3HttpError`] is the only error detail this layer creates. Its messages
//! never contain URLs, keys, credentials, or remote response text.

use std::fmt;

use async_trait::async_trait;
use object_store::{
    ClientOptions,
    client::{
        HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpResponse,
        HttpResponseBody, HttpService,
    },
};
use reqwest::{
    Client, Method, Response, StatusCode,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, HeaderValue, RANGE},
    redirect::Policy,
};
use rustls::pki_types::CertificateDer;
use termera_domain::{Error, files::MAX_READ_BYTES};
use url::{Origin, Url};

use super::IO_TIMEOUT;

const MAX_LISTING_BYTES: usize = 2 * 1024 * 1024;

/// Build the S3 HTTP client with the WebDAV TLS roots and transport policy.
pub(super) fn client(root: Option<CertificateDer<'static>>) -> Result<Client, Error> {
    let mut trust = rustls::RootCertStore::empty();
    trust.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(root) = root {
        trust.add(root).map_err(|_| Error::InvalidInput)?;
    }
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(trust)
        .with_no_client_auth();
    Client::builder()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .connect_timeout(IO_TIMEOUT)
        .tls_backend_preconfigured(tls)
        .build()
        .map_err(|_| Error::Unavailable)
}

/// [`HttpConnector`] that pins `object_store` to one origin.
///
/// The builder's [`ClientOptions`] are deliberately ignored: this provider owns
/// its TLS roots, proxy policy, and timeouts, and must not be redirected away
/// from the configured endpoint.
#[derive(Clone)]
pub(super) struct S3Connector {
    client: Client,
    origin: Origin,
}

impl S3Connector {
    pub(super) fn new(client: Client, origin: Origin) -> Self {
        Self { client, origin }
    }
}

impl fmt::Debug for S3Connector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("S3Connector")
            .finish_non_exhaustive()
    }
}

impl HttpConnector for S3Connector {
    fn connect(&self, _options: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(self.clone()))
    }
}

#[async_trait]
impl HttpService for S3Connector {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let method = request.method();
        if method != Method::GET && method != Method::HEAD {
            return Err(policy_error());
        }
        if request.body().content_length() != 0 {
            return Err(policy_error());
        }
        let url = Url::parse(&request.uri().to_string()).map_err(|_| policy_error())?;
        let origin = url.origin();
        if !origin.is_tuple()
            || origin != self.origin
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(policy_error());
        }

        let range = request.headers().contains_key(RANGE);
        let mut headers = request.headers().clone();
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        let mut outgoing = reqwest::Request::new(method.clone(), url);
        *outgoing.headers_mut() = headers;

        let mut response = self.client.execute(outgoing).await.map_err(network_error)?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = if method == Method::HEAD {
            Vec::new()
        } else {
            if range && status.is_success() && status != StatusCode::PARTIAL_CONTENT {
                return Err(policy_error());
            }
            let limit = if range && status == StatusCode::PARTIAL_CONTENT {
                MAX_READ_BYTES as usize
            } else {
                MAX_LISTING_BYTES
            };
            read_body(&mut response, limit).await.map_err(http_error)?
        };

        let mut result = HttpResponse::new(HttpResponseBody::from(body));
        *result.status_mut() = status;
        *result.headers_mut() = headers;
        Ok(result)
    }
}

/// Stream a response body, rejecting it before the cap is exceeded.
pub(super) async fn read_body(
    response: &mut Response,
    limit: usize,
) -> Result<Vec<u8>, S3HttpError> {
    if response
        .headers()
        .get(CONTENT_ENCODING)
        .is_some_and(|encoding| !encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(S3HttpError::Encoding);
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(S3HttpError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(S3HttpError::from)? {
        if chunk.len() > limit - bytes.len() {
            return Err(S3HttpError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn http_error(error: S3HttpError) -> HttpError {
    let kind = match error {
        S3HttpError::Timeout => HttpErrorKind::Timeout,
        _ => HttpErrorKind::Unknown,
    };
    HttpError::new(kind, error)
}

fn policy_error() -> HttpError {
    http_error(S3HttpError::Protocol)
}

fn network_error(error: reqwest::Error) -> HttpError {
    if error.is_connect() && !error.is_timeout() {
        HttpError::new(HttpErrorKind::Connect, S3HttpError::Transport)
    } else {
        http_error(error.into())
    }
}

/// Transport failure that the S3 provider maps onto a domain error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum S3HttpError {
    /// A response body exceeded the cap for its request kind.
    TooLarge,
    /// A response used a content encoding this transport never asks for.
    Encoding,
    /// A request or response violated the endpoint policy.
    Protocol,
    Timeout,
    Transport,
}

impl From<reqwest::Error> for S3HttpError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport
        }
    }
}

impl From<S3HttpError> for Error {
    fn from(error: S3HttpError) -> Self {
        match error {
            S3HttpError::TooLarge => Self::ResourceExhausted,
            S3HttpError::Encoding => Self::Unsupported,
            S3HttpError::Timeout => Self::DeadlineExceeded,
            S3HttpError::Protocol | S3HttpError::Transport => Self::Unavailable,
        }
    }
}

impl fmt::Display for S3HttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TooLarge => "response body exceeds the transport limit",
            Self::Encoding => "response uses an unsupported content encoding",
            Self::Protocol => "request violates the S3 transport policy",
            Self::Timeout => "request timed out",
            Self::Transport => "request failed",
        })
    }
}

impl std::error::Error for S3HttpError {}
