// SPDX-License-Identifier: GPL-3.0-only

//! Commit-point requests for one bucket and prefix. Each PUT is conditional
//! and each DELETE targets one object. A lost reply after dispatch can leave
//! the object changed, so mutations never retry and report `OutcomeUnknown`.

use std::{future::Future, num::NonZeroU32, time::Instant};

use object_store::{aws::AwsAuthorizer, client::HttpRequest};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{
    Method, Request, Response, StatusCode,
    header::{
        ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, ETAG, HeaderName,
        HeaderValue, IF_MATCH, IF_NONE_MATCH,
    },
};
use termera_domain::{
    Error, RequestContext,
    files::{FilePath, FileReader, MAX_READ_BYTES},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    IO_TIMEOUT, S3Files,
    http::{S3HttpError, read_body},
    store_error,
};

/// Largest file accepted by [`S3Files::upload_new_file`].
pub(super) const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
static DEFAULT_CONTENT_TYPE: HeaderValue = HeaderValue::from_static("application/octet-stream");
static CREATE: (HeaderName, HeaderValue) = (IF_NONE_MATCH, HeaderValue::from_static("*"));
// SigV4 keeps delimiters and RFC 3986 unreserved bytes in the canonical key.
const ENCODE_KEY: AsciiSet = NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

impl S3Files {
    /// Create a zero-byte marker at the key ending in `/`. An existing marker
    /// is a conflict. S3 uses a flat namespace, so the marker is independent
    /// of any object at the same key without the slash or any child key.
    pub async fn create_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        self.mutate(request, async {
            self.require_conditional_put()?;
            let key = self.object_key(path, true)?;
            self.put(
                &key,
                Vec::new(),
                DEFAULT_CONTENT_TYPE.clone(),
                CREATE.clone(),
            )
            .await
        })
        .await
    }

    /// Upload a size-known file of at most 64 MiB with one create-only PUT.
    ///
    /// Source reads are at most 64 KiB. Progress counts source bytes, so it
    /// may reach the total before the server acknowledges the PUT.
    pub async fn upload_new_file(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        let size = source.size().ok_or(Error::Unsupported)?;
        if size > MAX_UPLOAD_BYTES {
            return Err(Error::ResourceExhausted);
        }
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        self.mutate(request, async {
            self.require_conditional_put()?;
            let key = self.object_key(destination, false)?;
            let bytes = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                result = read_source(request, source, size, &progress) => result?,
            };
            self.put(&key, bytes, DEFAULT_CONTENT_TYPE.clone(), CREATE.clone())
                .await
        })
        .await?;
        Ok(size)
    }

    /// Delete one object after a HEAD so that an absent key reports
    /// [`Error::NotFound`]. A concurrent replacement between the two requests
    /// can be deleted. Directory markers and children are separate keys.
    pub async fn remove_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        self.mutate(request, async {
            let key = self.object_key(path, false)?;
            self.probe(Method::HEAD, &key).await?;
            self.signed_request(Method::DELETE, &key, Vec::new(), [])
                .await
        })
        .await
    }

    /// Compare a bounded snapshot and replace only the version named by its
    /// strong `ETag`. The replacement keeps the snapshot's media type.
    ///
    /// Both the expected and replacement bodies are limited to 64 KiB.
    /// Missing or weak tags and unverified conditional PUTs are unsupported.
    pub async fn replace_small_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        expected: &[u8],
        replacement: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if expected.len() > MAX_READ_BYTES as usize || replacement.len() > MAX_READ_BYTES as usize {
            return Err(Error::InvalidInput);
        }
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        self.mutate(request, async {
            self.require_conditional_put()?;
            let key = self.object_key(path, false)?;
            let (etag, content_type) = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                result = self.snapshot(&key, expected) => result?,
            };
            self.put(&key, replacement.to_vec(), content_type, (IF_MATCH, etag))
                .await
        })
        .await
    }

    /// General-purpose S3 buckets have no atomic no-overwrite rename.
    pub async fn rename_new(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
    ) -> Result<(), Error> {
        self.check_owner(request)?;
        if self.stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let source = self.object_key(source, false)?;
        let destination = self.object_key(destination, false)?;
        if source == destination {
            return Err(Error::Conflict);
        }
        Err(Error::Unsupported)
    }

    fn require_conditional_put(&self) -> Result<(), Error> {
        if self.config.conditional_put {
            Ok(())
        } else {
            Err(Error::Unsupported)
        }
    }

    fn object_key(&self, path: &FilePath, directory: bool) -> Result<String, Error> {
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        if directory {
            self.list_prefix(path)
        } else {
            self.key(path)
        }
    }

    async fn put(
        &self,
        key: &str,
        body: Vec<u8>,
        content_type: HeaderValue,
        condition: (HeaderName, HeaderValue),
    ) -> Result<Request, Error> {
        let length = HeaderValue::from(body.len());
        self.signed_request(
            Method::PUT,
            key,
            body,
            [
                (CONTENT_TYPE, content_type),
                (CONTENT_LENGTH, length),
                condition,
            ],
        )
        .await
    }

    async fn probe(&self, method: Method, key: &str) -> Result<Response, Error> {
        let request = self.signed_request(method, key, Vec::new(), []).await?;
        let response = self
            .client
            .execute(request)
            .await
            .map_err(S3HttpError::from)?;
        match response.status() {
            StatusCode::OK => Ok(response),
            status => Err(status_error(status)),
        }
    }

    async fn snapshot(
        &self,
        key: &str,
        expected: &[u8],
    ) -> Result<(HeaderValue, HeaderValue), Error> {
        let mut response = self.probe(Method::GET, key).await?;
        let etag = strong_etag(response.headers().get(ETAG)).ok_or(Error::Unsupported)?;
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .cloned()
            .unwrap_or_else(|| DEFAULT_CONTENT_TYPE.clone());
        // The signer expects UTF-8 header values.
        content_type.to_str().map_err(|_| Error::Unsupported)?;
        let bytes =
            read_body(&mut response, expected.len())
                .await
                .map_err(|error| match error {
                    S3HttpError::TooLarge => Error::Conflict,
                    error => error.into(),
                })?;
        if bytes != expected {
            return Err(Error::Conflict);
        }
        Ok((etag, content_type))
    }

    async fn signed_request<const N: usize>(
        &self,
        method: Method,
        key: &str,
        body: Vec<u8>,
        headers: [(HeaderName, HeaderValue); N],
    ) -> Result<Request, Error> {
        // object_store::Path strips trailing slashes. Sign the exact key so
        // creating a marker can never write the unsuffixed object.
        let uri = format!(
            "{}/{}/{}",
            self.config.endpoint,
            self.config.bucket,
            utf8_percent_encode(key, &ENCODE_KEY)
        );
        let mut signed = HttpRequest::new(body.into());
        *signed.method_mut() = method;
        *signed.uri_mut() = uri.parse().map_err(|_| Error::InvalidInput)?;
        signed
            .headers_mut()
            .insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        signed.headers_mut().extend(headers);
        let credential = self
            .store
            .credentials()
            .get_credential()
            .await
            .map_err(store_error)?;
        AwsAuthorizer::new(&credential, "s3", &self.config.region)
            .try_authorize(&mut signed, None)
            .map_err(store_error)?;
        for name in [
            AUTHORIZATION,
            HeaderName::from_static("x-amz-security-token"),
        ] {
            if let Some(value) = signed.headers_mut().get_mut(name) {
                value.set_sensitive(true);
            }
        }
        let body = signed.body().as_bytes().cloned().ok_or(Error::Internal)?;
        Request::try_from(signed.map(|_| body)).map_err(|_| Error::InvalidInput)
    }

    async fn mutate(
        &self,
        request: RequestContext<'_>,
        prepare: impl Future<Output = Result<Request, Error>> + Send,
    ) -> Result<(), Error> {
        self.check_owner(request)?;
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| Error::ResourceExhausted)?;
        let deadline = request.deadline().min(Instant::now() + IO_TIMEOUT);
        let outgoing = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err(Error::Cancelled),
            result = tokio::time::timeout_at(deadline.into(), prepare) => {
                result.map_err(|_| Error::DeadlineExceeded)??
            }
        };
        request.check()?;
        if self.stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::DeadlineExceeded);
        }

        // Once dispatched, wait for the reply within the remaining budget.
        // Caller cancellation cannot establish whether the server committed.
        let result = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err(Error::OutcomeUnknown),
            result = tokio::time::timeout_at(deadline.into(), self.client.execute(outgoing)) => result,
        };
        let response = result
            .map_err(|_| Error::OutcomeUnknown)?
            .map_err(|_| Error::OutcomeUnknown)?;
        match response.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => Ok(()),
            status => Err(match status_error(status) {
                Error::Unavailable | Error::DeadlineExceeded => Error::OutcomeUnknown,
                error => error,
            }),
        }
    }
}

async fn read_source(
    request: RequestContext<'_>,
    source: &mut dyn FileReader,
    size: u64,
    progress: &watch::Sender<u64>,
) -> Result<Vec<u8>, Error> {
    let capacity = usize::try_from(size).map_err(|_| Error::ResourceExhausted)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| Error::ResourceExhausted)?;
    while (bytes.len() as u64) < size {
        request.check()?;
        let remaining = size - bytes.len() as u64;
        let limit = NonZeroU32::new(remaining.min(u64::from(MAX_READ_BYTES)) as u32)
            .ok_or(Error::Internal)?;
        let chunk = source
            .read_range(request, bytes.len() as u64, limit)
            .await?;
        if chunk.is_empty() || chunk.len() > limit.get() as usize {
            return Err(Error::Unavailable);
        }
        bytes.extend_from_slice(&chunk);
        progress.send_replace(bytes.len() as u64);
    }
    Ok(bytes)
}

fn strong_etag(value: Option<&HeaderValue>) -> Option<HeaderValue> {
    let value = value?;
    let [b'"', inner @ .., b'"'] = value.as_bytes() else {
        return None;
    };
    (!inner.is_empty() && inner.iter().all(|&byte| matches!(byte, 0x21 | 0x23..=0x7e)))
        .then(|| value.clone())
}

fn status_error(status: StatusCode) -> Error {
    match status {
        StatusCode::UNAUTHORIZED => Error::AuthenticationFailed,
        StatusCode::FORBIDDEN => Error::PermissionDenied,
        StatusCode::NOT_FOUND => Error::NotFound,
        StatusCode::NOT_MODIFIED
        | StatusCode::CONFLICT
        | StatusCode::PRECONDITION_FAILED
        | StatusCode::LOCKED => Error::Conflict,
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => Error::Unsupported,
        StatusCode::PAYLOAD_TOO_LARGE | StatusCode::INSUFFICIENT_STORAGE => {
            Error::ResourceExhausted
        }
        StatusCode::REQUEST_TIMEOUT => Error::DeadlineExceeded,
        _ => Error::Unavailable,
    }
}
