// SPDX-License-Identifier: GPL-3.0-only

//! Create-only and conditional WebDAV mutations.
//!
//! Every operation that creates a resource uses a precondition. A new file is
//! written to a hidden sibling and published with `MOVE` plus `Overwrite: F`,
//! so a failed transfer cannot expose a partial destination. A replacement is a
//! single `PUT` guarded by the `ETag` observed and verified just before the
//! write, which turns a concurrent change into a conflict instead of a silent
//! overwrite. The original media type is sent with the replacement so the
//! server keeps it.
//!
//! Destinations are built from the configured collection and validated filename
//! components. Redirects are never followed, except for the exact same-origin
//! collection canonicalization used by metadata requests. Every response body
//! is bounded or left unread, and every call observes the caller's deadline,
//! the ten-second provider limit, and the provider's shutdown token.
//!
//! The publish steps (`MOVE` for a new file and the final `PUT` for a
//! replacement) are commit points: a cancellation or lost reply after the
//! request is in flight reports [`Error::OutcomeUnknown`] instead of a
//! cancellation, because the server may already have applied it. The exact
//! windows are listed in `docs/FILES.md`.

use std::{
    future::Future,
    num::NonZeroU32,
    time::{Duration, Instant},
};

use reqwest::{
    Method, StatusCode,
    header::{CONTENT_TYPE, HeaderName, HeaderValue, IF_MATCH, IF_NONE_MATCH, LOCATION},
};
use termera_domain::{
    Error, RequestContext,
    files::{FileName, FilePath, FileReader, MAX_READ_BYTES},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{IO_TIMEOUT, WebDavFiles, http_error, multistatus, path, read_body, status_error};

/// Largest file accepted by [`WebDavFiles::upload_new_file`].
pub(super) const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Fixed limit for removing a staging entry after a failed upload.
const DISCARD_TIMEOUT: Duration = Duration::from_secs(5);
/// Hidden prefix for a file that is published with `MOVE`.
const STAGING_PREFIX: &str = ".termera-upload-";
const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";
const METADATA_PROPFIND: &str = r#"<propfind xmlns="DAV:"><prop><resourcetype/><getcontentlength/><getetag/><getcontenttype/></prop></propfind>"#;
const DESTINATION: HeaderName = HeaderName::from_static("destination");
const OVERWRITE: HeaderName = HeaderName::from_static("overwrite");

/// The mutating method whose response is being classified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mutation {
    Mkcol,
    Move,
    Delete,
    Put,
}

struct Metadata {
    directory: bool,
    etag: Option<String>,
    content_type: Option<String>,
}

enum Conditional<'a> {
    Create,
    Replace(&'a str),
}

impl WebDavFiles {
    /// Create one collection. An existing entry of any kind is a conflict.
    ///
    /// `MKCOL` is the only portable creation request. RFC 4918 gives an
    /// existing mapping the answer `405 Method Not Allowed`; other servers use
    /// `409` or `412`. All three map to [`Error::Conflict`]. A missing parent
    /// collection is usually reported as `409` by servers that do not
    /// distinguish it from an existing target, so it also becomes a conflict.
    pub async fn create_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        self.bounded(request, async {
            let url = path::request_url(&self.root, path, true)?;
            let response = self
                .request(dav_method(b"MKCOL"), url)?
                .header(IF_NONE_MATCH, "*")
                .send()
                .await
                .map_err(http_error)?;
            match response.status() {
                StatusCode::CREATED | StatusCode::OK | StatusCode::NO_CONTENT => Ok(()),
                status => Err(mutation_error(Mutation::Mkcol, status)),
            }
        })
        .await
    }

    /// Move one entry to a vacant name.
    ///
    /// The destination URL is absolute, uses the configured origin, and is
    /// sent with `Overwrite: F`. A concurrent creation of the destination is
    /// therefore a server-side conflict. The source is inspected first so a
    /// collection is moved with the trailing slash that servers canonicalize
    /// to. A `207 Multi-Status` answer can describe a partially applied move
    /// and becomes [`Error::OutcomeUnknown`].
    pub async fn rename_new(
        &self,
        request: RequestContext<'_>,
        source: &FilePath,
        destination: &FilePath,
    ) -> Result<(), Error> {
        if source.components().is_empty() || destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        if source == destination {
            return Err(Error::Conflict);
        }
        self.bounded(request, async {
            let metadata = self.metadata(source).await?;
            self.move_entry(source, destination, metadata.directory)
                .await
        })
        .await
    }

    /// Delete one non-collection entry.
    ///
    /// The resource is inspected first so a collection is never recursively
    /// deleted by an accidental `remove_file`. A strong `ETag` reported by the
    /// server is sent as `If-Match`. A weak or missing tag is omitted because
    /// `If-Match` never matches a weak tag.
    pub async fn remove_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        self.bounded(request, async {
            let metadata = self.metadata(path).await?;
            if metadata.directory {
                return Err(Error::Conflict);
            }
            let etag = strong_etag(metadata.etag.as_deref());
            self.delete(path, false, etag.as_deref()).await
        })
        .await
    }

    /// Delete one empty collection through the server's `DELETE` operation.
    ///
    /// `DELETE` on a collection has recursive semantics in RFC 4918. The
    /// client refuses a non-empty collection after a depth-one probe, but the
    /// server performs the final check. An entry created between the probe and
    /// the `DELETE` is deleted by the server together with the collection.
    pub async fn remove_directory(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
    ) -> Result<(), Error> {
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        self.bounded(request, async {
            let metadata = self.metadata(path).await?;
            if !metadata.directory {
                return Err(Error::Conflict);
            }
            let listing = self.list(path).await?;
            if !listing.entries.is_empty() {
                return Err(Error::Conflict);
            }
            let etag = strong_etag(metadata.etag.as_deref());
            self.delete(path, true, etag.as_deref()).await
        })
        .await
    }

    /// Upload a size-known file to a hidden sibling and publish it with `MOVE`.
    ///
    /// The destination is created only if it is absent; an existing entry is a
    /// conflict and is never replaced. A cancellation before the publish
    /// removes the staged resource. Once `MOVE` is in flight, the call waits
    /// for the answer within the caller's budget and reports
    /// [`Error::OutcomeUnknown`] if that answer is lost. The caller observes
    /// source read progress, not server acknowledgement, so progress can reach
    /// the total before the commit.
    pub async fn upload_new_file(
        &self,
        request: RequestContext<'_>,
        destination: &FilePath,
        source: &mut dyn FileReader,
        cancel: &CancellationToken,
        progress: watch::Sender<u64>,
    ) -> Result<u64, Error> {
        if destination.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let size = source.size().ok_or(Error::Unsupported)?;
        if size > MAX_UPLOAD_BYTES {
            return Err(Error::ResourceExhausted);
        }
        let staged = staging_path(destination)?;
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        let staged_result = self
            .bounded(request, async {
                let bytes = read_source(request, source, size, cancel, &progress).await?;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(Error::Cancelled),
                    result = self.put(
                        &staged,
                        bytes,
                        HeaderValue::from_static(DEFAULT_CONTENT_TYPE),
                        Conditional::Create,
                    ) => result,
                }
            })
            .await;
        if let Err(error) = staged_result {
            self.discard(&staged).await;
            return Err(error);
        }
        if let Err(error) = request.check() {
            self.discard(&staged).await;
            return Err(error);
        }
        // The publish is the commit point. Finish an in-flight MOVE so a lost
        // answer is not reported as a cancellation.
        let budget = request
            .deadline()
            .saturating_duration_since(Instant::now())
            .min(IO_TIMEOUT);
        let published = self
            .commit(budget, self.move_entry(&staged, destination, false))
            .await;
        if published.is_err() {
            // A failed publish leaves the staging entry behind. An unknown
            // outcome may have moved it already, in which case the removal is
            // an ignored `404`.
            self.discard(&staged).await;
        }
        published?;
        Ok(size)
    }

    /// Replace a small file after checking the caller's snapshot and the `ETag`.
    ///
    /// The `GET` and the `PUT` both carry `If-Match` with the observed strong
    /// tag. A concurrent change therefore becomes a conflict instead of a lost
    /// update. The original media type is reused for the replacement. A server
    /// that reports only a weak tag, or none at all, is unsupported because no
    /// conditional replacement can be made. A lost answer after the replacement
    /// is in flight becomes [`Error::OutcomeUnknown`].
    pub async fn replace_small_file(
        &self,
        request: RequestContext<'_>,
        path: &FilePath,
        expected: &[u8],
        replacement: &[u8],
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        if path.components().is_empty()
            || expected.len() > MAX_READ_BYTES as usize
            || replacement.len() > MAX_READ_BYTES as usize
        {
            return Err(Error::InvalidInput);
        }
        let cancelled = || cancel.is_cancelled() || request.check() == Err(Error::Cancelled);
        let request = RequestContext::new(request.owner(), request.deadline(), &cancelled);
        let (etag, content_type) = self
            .bounded(request, async {
                let metadata = self.metadata(path).await?;
                if metadata.directory {
                    return Err(Error::Conflict);
                }
                let etag = strong_etag(metadata.etag.as_deref()).ok_or(Error::Unsupported)?;
                compare(request, self, path, etag.as_str(), expected, cancel).await?;
                request.check()?;
                Ok((etag, metadata.content_type))
            })
            .await?;
        let content_type = match content_type {
            Some(value) => {
                HeaderValue::from_bytes(value.as_bytes()).map_err(|_| Error::Unsupported)?
            }
            None => HeaderValue::from_static(DEFAULT_CONTENT_TYPE),
        };
        let budget = request
            .deadline()
            .saturating_duration_since(Instant::now())
            .min(IO_TIMEOUT);
        self.commit(
            budget,
            self.put(
                path,
                replacement.to_vec(),
                content_type,
                Conditional::Replace(etag.as_str()),
            ),
        )
        .await
    }

    /// Read the type, strong `ETag`, and media type of one entry.
    ///
    /// Apache-style servers canonicalize a collection without its trailing
    /// slash with a redirect. Only that exact same-origin `url/` target is
    /// retried; every other redirect is rejected.
    async fn metadata(&self, path: &FilePath) -> Result<Metadata, Error> {
        let url = path::request_url(&self.root, path, false)?;
        let response = self.propfind_metadata(url.clone()).await?;
        if response.status().is_redirection() {
            let target = canonical_collection(&url, &response)?;
            drop(response);
            let response = self.propfind_metadata(target.clone()).await?;
            return self.metadata_body(target, response).await;
        }
        self.metadata_body(url, response).await
    }

    async fn propfind_metadata(&self, url: url::Url) -> Result<reqwest::Response, Error> {
        self.request(dav_method(b"PROPFIND"), url)?
            .header("Depth", "0")
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(METADATA_PROPFIND)
            .send()
            .await
            .map_err(http_error)
    }

    async fn metadata_body(
        &self,
        url: url::Url,
        response: reqwest::Response,
    ) -> Result<Metadata, Error> {
        let status = response.status();
        if status != StatusCode::MULTI_STATUS {
            return Err(status_error(status));
        }
        let bytes = read_body(response, multistatus::MAX_BODY_BYTES).await?;
        let records = multistatus::parse(&bytes)?;
        let expected = path::collection(&url)?;
        let [record] = records.as_slice() else {
            return Err(Error::Unavailable);
        };
        if expected.child(&record.href)?.is_some() {
            return Err(Error::Unavailable);
        }
        Ok(Metadata {
            directory: record.directory,
            etag: record.etag.clone(),
            content_type: record.content_type.clone(),
        })
    }

    async fn move_entry(
        &self,
        source: &FilePath,
        destination: &FilePath,
        directory: bool,
    ) -> Result<(), Error> {
        let source_url = path::request_url(&self.root, source, directory)?;
        let destination_url = path::request_url(&self.root, destination, directory)?;
        let destination_value = HeaderValue::from_bytes(destination_url.as_str().as_bytes())
            .map_err(|_| Error::InvalidInput)?;
        let response = self
            .request(dav_method(b"MOVE"), source_url)?
            .header(DESTINATION, destination_value)
            .header(OVERWRITE, "F")
            .send()
            .await
            .map_err(http_error)?;
        match response.status() {
            StatusCode::CREATED | StatusCode::OK | StatusCode::NO_CONTENT => Ok(()),
            status => Err(mutation_error(Mutation::Move, status)),
        }
    }

    async fn delete(
        &self,
        path: &FilePath,
        directory: bool,
        etag: Option<&str>,
    ) -> Result<(), Error> {
        let url = path::request_url(&self.root, path, directory)?;
        let mut request = self.request(Method::DELETE, url)?;
        if let Some(etag) = etag {
            request = request.header(IF_MATCH, header_value(etag)?);
        }
        let response = request.send().await.map_err(http_error)?;
        match response.status() {
            StatusCode::OK | StatusCode::ACCEPTED | StatusCode::NO_CONTENT => Ok(()),
            status => Err(mutation_error(Mutation::Delete, status)),
        }
    }

    async fn put(
        &self,
        path: &FilePath,
        body: Vec<u8>,
        content_type: HeaderValue,
        conditional: Conditional<'_>,
    ) -> Result<(), Error> {
        let url = path::request_url(&self.root, path, false)?;
        let mut request = self
            .request(Method::PUT, url)?
            .header(CONTENT_TYPE, content_type)
            .body(body);
        request = match conditional {
            Conditional::Create => request.header(IF_NONE_MATCH, "*"),
            Conditional::Replace(etag) => request.header(IF_MATCH, header_value(etag)?),
        };
        let response = request.send().await.map_err(http_error)?;
        match response.status() {
            StatusCode::CREATED | StatusCode::OK | StatusCode::NO_CONTENT => Ok(()),
            status => Err(mutation_error(Mutation::Put, status)),
        }
    }

    /// Run a commit-point request with its own budget and slot.
    ///
    /// A shutdown or timeout after the request may have reached the server is
    /// reported as [`Error::OutcomeUnknown`] so the caller reopens the
    /// destination instead of assuming the write failed.
    async fn commit<T>(
        &self,
        budget: Duration,
        work: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| Error::ResourceExhausted)?;
        let outcome = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err(Error::OutcomeUnknown),
            result = tokio::time::timeout(budget.min(IO_TIMEOUT), work) => result,
        };
        match outcome {
            Ok(result) => result.map_err(commit_error),
            Err(_) => Err(Error::OutcomeUnknown),
        }
    }

    /// Best-effort removal of a staged sibling after a failed upload.
    async fn discard(&self, staged: &FilePath) {
        let Ok(url) = path::request_url(&self.root, staged, false) else {
            return;
        };
        let Ok(request) = self.request(Method::DELETE, url) else {
            return;
        };
        let _ = tokio::time::timeout(DISCARD_TIMEOUT, request.send()).await;
    }
}

fn commit_error(error: Error) -> Error {
    match error {
        Error::DeadlineExceeded | Error::Cancelled | Error::Unavailable => Error::OutcomeUnknown,
        error => error,
    }
}

async fn compare(
    request: RequestContext<'_>,
    files: &WebDavFiles,
    path: &FilePath,
    etag: &str,
    expected: &[u8],
    cancel: &CancellationToken,
) -> Result<(), Error> {
    // The snapshot read is not a commit point, so an expired budget stops it.
    request.check()?;
    let url = path::request_url(&files.root, path, false)?;
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(Error::Cancelled),
        result = files
            .request(Method::GET, url)?
            .header(IF_MATCH, header_value(etag)?)
            .send() => result.map_err(http_error)?,
    };
    match response.status() {
        StatusCode::OK => {
            if response
                .content_length()
                .is_some_and(|length| length > expected.len() as u64)
            {
                return Err(Error::Conflict);
            }
            let bytes =
                read_body(response, expected.len() + 1)
                    .await
                    .map_err(|error| match error {
                        Error::ResourceExhausted => Error::Conflict,
                        error => error,
                    })?;
            if bytes != expected {
                return Err(Error::Conflict);
            }
            Ok(())
        }
        status => Err(status_error(status)),
    }
}

async fn read_source(
    request: RequestContext<'_>,
    source: &mut dyn FileReader,
    size: u64,
    cancel: &CancellationToken,
    progress: &watch::Sender<u64>,
) -> Result<Vec<u8>, Error> {
    let capacity = usize::try_from(size).map_err(|_| Error::ResourceExhausted)?;
    let mut bytes = Vec::with_capacity(capacity);
    while (bytes.len() as u64) < size {
        request.check()?;
        let remaining = size - bytes.len() as u64;
        let limit = NonZeroU32::new(remaining.min(u64::from(MAX_READ_BYTES)) as u32)
            .ok_or(Error::Internal)?;
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = source.read_range(request, bytes.len() as u64, limit) => result?,
        };
        if chunk.is_empty() || chunk.len() > limit.get() as usize {
            return Err(Error::Unavailable);
        }
        bytes.extend_from_slice(&chunk);
        progress.send_replace(bytes.len() as u64);
    }
    Ok(bytes)
}

fn mutation_error(operation: Mutation, status: StatusCode) -> Error {
    match status {
        StatusCode::UNAUTHORIZED => Error::AuthenticationFailed,
        StatusCode::FORBIDDEN => Error::PermissionDenied,
        StatusCode::NOT_FOUND => Error::NotFound,
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED | StatusCode::LOCKED => {
            Error::Conflict
        }
        StatusCode::METHOD_NOT_ALLOWED if operation == Mutation::Mkcol => Error::Conflict,
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => Error::Unsupported,
        StatusCode::PAYLOAD_TOO_LARGE | StatusCode::INSUFFICIENT_STORAGE => {
            Error::ResourceExhausted
        }
        StatusCode::MULTI_STATUS if operation == Mutation::Move => Error::OutcomeUnknown,
        _ => Error::Unavailable,
    }
}

fn header_value(value: &str) -> Result<HeaderValue, Error> {
    HeaderValue::from_bytes(value.as_bytes()).map_err(|_| Error::Unsupported)
}

/// Return the value in the quoted HTTP form only when it is a strong entity-tag.
///
/// `If-Match` uses strong comparison, so a weak tag (`W/"..."`) can never
/// match and is treated as absent. RFC 4918 requires `getetag` to be a quoted
/// entity-tag, but some servers (WsgiDAV, for example) report the bare value in
/// a `PROPFIND` response. Both forms are accepted here and normalized to the
/// quoted form that the request headers require. Anything containing a space,
/// control character, or an unbalanced quote is rejected.
fn strong_etag(value: Option<&str>) -> Option<String> {
    let value = value?;
    if value.is_empty() || value.starts_with("W/") {
        return None;
    }
    let inner = match value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        Some(inner) => {
            if inner.contains('"') {
                return None;
            }
            inner
        }
        None => {
            if value.contains('"') {
                return None;
            }
            value
        }
    };
    if inner.is_empty() || !inner.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return None;
    }
    Some(format!("\"{inner}\""))
}

/// Accept only the same-origin `url/` target used for collection metadata.
fn canonical_collection(url: &url::Url, response: &reqwest::Response) -> Result<url::Url, Error> {
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or(Error::Unavailable)?;
    let target = url.join(location).map_err(|_| Error::Unavailable)?;
    if target.origin() != url.origin()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.query().is_some()
        || target.fragment().is_some()
        || target.path() != format!("{}/", url.path())
    {
        return Err(Error::Unavailable);
    }
    Ok(target)
}

fn dav_method(name: &'static [u8]) -> Method {
    Method::from_bytes(name).expect("fixed DAV method")
}

fn staging_path(destination: &FilePath) -> Result<FilePath, Error> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let components = destination.components();
    let mut staged = FilePath::default();
    for component in &components[..components.len().saturating_sub(1)] {
        staged = staged.join(component.clone());
    }
    let name = FileName::new(format!(
        "{STAGING_PREFIX}{:032x}",
        u128::from_be_bytes(random)
    ))?;
    Ok(staged.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_mutation_statuses_to_domain_errors() {
        for (status, expected) in [
            (StatusCode::UNAUTHORIZED, Error::AuthenticationFailed),
            (StatusCode::FORBIDDEN, Error::PermissionDenied),
            (StatusCode::NOT_FOUND, Error::NotFound),
            (StatusCode::CONFLICT, Error::Conflict),
            (StatusCode::PRECONDITION_FAILED, Error::Conflict),
            (StatusCode::LOCKED, Error::Conflict),
            (StatusCode::NOT_IMPLEMENTED, Error::Unsupported),
            (StatusCode::PAYLOAD_TOO_LARGE, Error::ResourceExhausted),
            (StatusCode::INSUFFICIENT_STORAGE, Error::ResourceExhausted),
            (StatusCode::INTERNAL_SERVER_ERROR, Error::Unavailable),
        ] {
            assert_eq!(mutation_error(Mutation::Delete, status), expected);
        }
        assert_eq!(
            mutation_error(Mutation::Mkcol, StatusCode::METHOD_NOT_ALLOWED),
            Error::Conflict
        );
        assert_eq!(
            mutation_error(Mutation::Put, StatusCode::METHOD_NOT_ALLOWED),
            Error::Unsupported
        );
        assert_eq!(
            mutation_error(Mutation::Move, StatusCode::MULTI_STATUS),
            Error::OutcomeUnknown
        );
        assert_eq!(
            mutation_error(Mutation::Delete, StatusCode::MULTI_STATUS),
            Error::Unavailable
        );
    }

    #[test]
    fn accepts_and_quotes_strong_entity_tags() {
        assert_eq!(strong_etag(Some("\"v1\"")), Some("\"v1\"".to_owned()));
        assert_eq!(strong_etag(Some("v1")), Some("\"v1\"".to_owned()));
        for value in ["W/\"v1\"", "\"a b\"", "\"a\rb\"", "\"", "\"\"", "a\"b"] {
            assert_eq!(strong_etag(Some(value)), None, "{value:?}");
        }
        assert_eq!(strong_etag(None), None);
    }

    #[test]
    fn stages_next_to_the_destination() {
        let destination = FilePath::default()
            .join(FileName::new("folder").unwrap())
            .join(FileName::new("file.txt").unwrap());
        let staged = staging_path(&destination).unwrap();
        assert_eq!(staged.components().len(), 2);
        assert_eq!(
            staged.components()[0],
            FileName::new("folder").unwrap(),
            "the staging entry stays in the destination collection"
        );
        let name = staged.components()[1].as_os_str().to_str().unwrap();
        assert!(name.starts_with(STAGING_PREFIX));
        assert_eq!(name.len(), STAGING_PREFIX.len() + 32);
        assert!(
            name[STAGING_PREFIX.len()..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        assert_ne!(staged, destination);
    }
}
