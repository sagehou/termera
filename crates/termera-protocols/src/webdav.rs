// SPDX-License-Identifier: GPL-3.0-only

mod changes;
mod multistatus;
mod path;

use std::{
    collections::{HashSet, VecDeque},
    future::Future,
    num::NonZeroU32,
    time::{Duration, Instant},
};

use reqwest::{
    Client, Method, Response, StatusCode,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, RANGE},
    redirect::Policy,
};
use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FilePath, FileProvider, MAX_READ_BYTES,
    },
};
use termera_security::SecretBytes;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use url::Url;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 8;
const PAGE_ENTRIES: usize = 128;
const PROPFIND: &str =
    r#"<propfind xmlns="DAV:"><prop><resourcetype/><getcontentlength/></prop></propfind>"#;

/// Read access to a configured WebDAV collection for one owner.
pub struct WebDavFiles {
    client: Client,
    root: Url,
    owner: Owner,
    credentials: Option<WebDavCredentials>,
    stop: CancellationToken,
    slots: Semaphore,
}

pub struct WebDavCredentials {
    username: String,
    password: SecretBytes,
}

impl WebDavCredentials {
    pub fn new(username: String, password: SecretBytes) -> Result<Self, Error> {
        if username.is_empty()
            || username.len() > 256
            || username.contains(':')
            || username.chars().any(char::is_control)
            || std::str::from_utf8(password.as_bytes()).is_err()
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self { username, password })
    }
}

impl WebDavFiles {
    /// Credentials are accepted only for HTTPS. The URL names a collection.
    pub fn new(
        owner: Owner,
        root: &str,
        credentials: Option<WebDavCredentials>,
        shutdown: &CancellationToken,
    ) -> Result<Self, Error> {
        let root = path::root(root)?;
        if credentials.is_some() && root.scheme() != "https" {
            return Err(Error::InvalidInput);
        }
        let mut trust = rustls::RootCertStore::empty();
        trust.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(trust)
            .with_no_client_auth();
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(IO_TIMEOUT)
            .tls_backend_preconfigured(tls)
            .build()
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            client,
            root,
            owner,
            credentials,
            stop: shutdown.child_token(),
            slots: Semaphore::new(MAX_CONNECTIONS),
        })
    }

    fn request(&self, method: Method, url: Url) -> Result<reqwest::RequestBuilder, Error> {
        let mut request = self
            .client
            .request(method, url)
            .header(ACCEPT_ENCODING, "identity");
        if let Some(credentials) = &self.credentials {
            let password = std::str::from_utf8(credentials.password.as_bytes())
                .map_err(|_| Error::InvalidInput)?;
            request = request.basic_auth(&credentials.username, Some(password));
        }
        Ok(request)
    }

    async fn bounded<T>(
        &self,
        request: RequestContext<'_>,
        work: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        request.check()?;
        if request.owner() != self.owner {
            return Err(Error::NotFound);
        }
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| Error::ResourceExhausted)?;
        let budget = request
            .deadline()
            .saturating_duration_since(Instant::now())
            .min(IO_TIMEOUT);
        let result = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return Err(Error::Cancelled),
            result = tokio::time::timeout(budget, work) => result.map_err(|_| Error::DeadlineExceeded)?,
        };
        request.check()?;
        result
    }

    async fn list(&self, path: &FilePath) -> Result<Listing, Error> {
        let url = path::request_url(&self.root, path, true)?;
        let propfind = Method::from_bytes(b"PROPFIND").expect("fixed DAV method");
        let response = self
            .request(propfind, url.clone())?
            .header("Depth", "1")
            .header(CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPFIND)
            .send()
            .await
            .map_err(http_error)?;
        if response.status() != StatusCode::MULTI_STATUS {
            return Err(status_error(response.status()));
        }
        let bytes = read_body(response, multistatus::MAX_BODY_BYTES).await?;
        let records = multistatus::parse(&bytes)?;
        let directory = path::collection(&url)?;
        let mut entries = VecDeque::new();
        let mut names = HashSet::new();
        for record in records {
            let Some(name) = directory.child(&record.href)? else {
                continue;
            };
            if names.insert(name.as_os_str().to_owned()) {
                entries.push_back(FileEntry {
                    name,
                    kind: if record.directory {
                        FileKind::Directory
                    } else {
                        FileKind::File
                    },
                    size: if record.directory { None } else { record.size },
                });
            }
        }
        Ok(Listing {
            owner: self.owner,
            stop: self.stop.child_token(),
            entries,
        })
    }

    async fn read(
        &self,
        path: &FilePath,
        offset: u64,
        limit: NonZeroU32,
    ) -> Result<Vec<u8>, Error> {
        if path.components().is_empty() {
            return Err(Error::InvalidInput);
        }
        let count = u64::from(limit.get().min(MAX_READ_BYTES));
        let end = offset.checked_add(count - 1).ok_or(Error::InvalidInput)?;
        let url = path::request_url(&self.root, path, false)?;
        let response = self
            .request(Method::GET, url)?
            .header(RANGE, format!("bytes={offset}-{end}"))
            .send()
            .await
            .map_err(http_error)?;
        let status = response.status();
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok());
        match status {
            StatusCode::PARTIAL_CONTENT => {
                let length = range_length(range.ok_or(Error::Unavailable)?, offset, end)?;
                let bytes = read_body(response, length).await?;
                if bytes.len() != length {
                    return Err(Error::Unavailable);
                }
                Ok(bytes)
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                let length = range
                    .and_then(|value| value.strip_prefix("bytes */"))
                    .and_then(|value| value.parse::<u64>().ok());
                if length.is_some_and(|length| offset >= length) {
                    Ok(Vec::new())
                } else {
                    Err(Error::Unavailable)
                }
            }
            StatusCode::OK => Err(Error::Unsupported),
            _ => Err(status_error(status)),
        }
    }
}

impl Drop for WebDavFiles {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl FileProvider for WebDavFiles {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        Box::pin(async move {
            let listing = self.bounded(request, self.list(path)).await?;
            Ok(Box::new(listing) as Box<dyn DirectoryReader>)
        })
    }

    fn read_range<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(self.bounded(request, self.read(path, offset, limit)))
    }
}

struct Listing {
    owner: Owner,
    stop: CancellationToken,
    entries: VecDeque<FileEntry>,
}

impl DirectoryReader for Listing {
    fn next_page<'a>(
        &'a mut self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, DirectoryPage> {
        Box::pin(async move {
            request.check()?;
            if request.owner() != self.owner {
                return Err(Error::NotFound);
            }
            if self.stop.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let count = self.entries.len().min(PAGE_ENTRIES);
            let entries = self.entries.drain(..count).collect();
            Ok(DirectoryPage {
                entries,
                has_more: !self.entries.is_empty(),
            })
        })
    }
}

async fn read_body(mut response: Response, limit: usize) -> Result<Vec<u8>, Error> {
    if response
        .headers()
        .get(CONTENT_ENCODING)
        .is_some_and(|encoding| !encoding.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(Error::Unsupported);
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Error::ResourceExhausted);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if chunk.len() > limit - bytes.len() {
            return Err(Error::ResourceExhausted);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn range_length(range: &str, offset: u64, end: u64) -> Result<usize, Error> {
    let range = range.strip_prefix("bytes ").ok_or(Error::Unavailable)?;
    let (span, total) = range.split_once('/').ok_or(Error::Unavailable)?;
    let (first, last) = span.split_once('-').ok_or(Error::Unavailable)?;
    let first: u64 = first.parse().map_err(|_| Error::Unavailable)?;
    let last: u64 = last.parse().map_err(|_| Error::Unavailable)?;
    if first != offset || last < first || last > end {
        return Err(Error::Unavailable);
    }
    if total != "*" && !total.parse::<u64>().is_ok_and(|total| last < total) {
        return Err(Error::Unavailable);
    }
    usize::try_from(last - first + 1).map_err(|_| Error::Unavailable)
}

fn http_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::DeadlineExceeded
    } else {
        Error::Unavailable
    }
}

fn status_error(status: StatusCode) -> Error {
    match status {
        StatusCode::UNAUTHORIZED => Error::AuthenticationFailed,
        StatusCode::FORBIDDEN => Error::PermissionDenied,
        StatusCode::NOT_FOUND => Error::NotFound,
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED | StatusCode::LOCKED => {
            Error::Conflict
        }
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => Error::Unsupported,
        StatusCode::PAYLOAD_TOO_LARGE | StatusCode::INSUFFICIENT_STORAGE => {
            Error::ResourceExhausted
        }
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests;
