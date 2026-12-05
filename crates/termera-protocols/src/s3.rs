// SPDX-License-Identifier: GPL-3.0-only

//! Access to one prefix of an S3-compatible bucket for one owner.
//!
//! The provider uses `object_store`'s AWS implementation with explicit region,
//! bucket, HTTPS origin, and credentials. It never reads AWS environment
//! variables, profiles, roles, or instance metadata. Listing uses the low-level
//! paginated API so delimiter, page size, and continuation tokens stay under
//! the caller's control. Reads perform a metadata request first so EOF is
//! reported without requesting an unsatisfiable range; `object_store` validates
//! the exact `Content-Range` and this module additionally verifies the body
//! length. See [`S3Files`] for the supported object mutations.
//!
//! S3 keys are UTF-8. A [`FileName`] that is not UTF-8, or that contains a
//! character the object-store path type rejects, is reported as
//! [`Error::Unsupported`] instead of being lossily converted.

mod changes;
mod http;
#[cfg(test)]
mod tests;

use std::{
    borrow::Cow,
    collections::{HashSet, VecDeque},
    future::Future,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

use object_store::{
    ObjectStoreExt, RetryConfig, StaticCredentialProvider,
    aws::{AmazonS3, AmazonS3Builder, AwsCredential},
    list::{PaginatedListOptions, PaginatedListStore},
    path::Path as ObjectPath,
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext, SecretRef,
    files::{
        DirectoryPage, DirectoryReader, FileEntry, FileKind, FileName, FilePath, FileProvider,
        MAX_READ_BYTES,
    },
};
use termera_security::{SecretBytes, SecretStore};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use url::{Host, Origin, Url};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 4;
const PAGE_ENTRIES: usize = 128;
const LIST_PAGE_KEYS: usize = 256;
const LIST_PAGES_PER_CALL: usize = 4;
const MAX_LIST_PAGES: usize = 256;
const MAX_KEY_BYTES: usize = 1024;
const MAX_ENDPOINT_BYTES: usize = 8192;
const MAX_ROOT_CERTIFICATE_BYTES: usize = 64 * 1024;
const MAX_ACCESS_KEY_BYTES: usize = 256;
const MAX_SECRET_KEY_BYTES: usize = 4096;
const MAX_SESSION_TOKEN_BYTES: usize = 16 * 1024;
const RETRIES: usize = 2;
const RETRY_TIMEOUT: Duration = Duration::from_secs(5);

/// Normalized region, bucket, and prefix for one S3 endpoint.
///
/// The endpoint is reduced to its HTTPS origin. A path, query, fragment, or
/// user info in the input is rejected so every request has one unambiguous
/// origin. The prefix is relative, slash-separated, and never begins or ends
/// with `/` after normalization.
#[derive(Clone, Debug)]
pub struct S3Config {
    endpoint: String,
    origin: Origin,
    region: String,
    bucket: String,
    prefix: String,
    allow_http: bool,
    root_certificate: Option<CertificateDer<'static>>,
    conditional_put: bool,
}

impl S3Config {
    /// Build a configuration for an HTTPS S3-compatible endpoint.
    pub fn new(endpoint: &str, region: &str, bucket: &str, prefix: &str) -> Result<Self, Error> {
        Self::with_scheme(endpoint, region, bucket, prefix, false)
    }

    /// Add a private PEM-encoded CA for this endpoint. TLS still verifies the
    /// certificate chain and hostname.
    pub fn with_root_certificate(mut self, pem: &[u8]) -> Result<Self, Error> {
        if pem.len() > MAX_ROOT_CERTIFICATE_BYTES {
            return Err(Error::ResourceExhausted);
        }
        self.root_certificate =
            Some(CertificateDer::from_pem_slice(pem).map_err(|_| Error::InvalidInput)?);
        Ok(self)
    }

    /// Enable PUT mutations for a deployment verified to enforce both
    /// `If-None-Match: *` and `If-Match` on `PutObject`.
    ///
    /// The caller supplies this capability. S3-compatible servers can ignore
    /// preconditions and still report success, so PUT mutations default to
    /// [`Error::Unsupported`].
    pub fn with_verified_conditional_put(mut self) -> Self {
        self.conditional_put = true;
        self
    }

    /// Loopback HTTP is available only to this crate's hosted tests.
    #[cfg(test)]
    pub(super) fn loopback(
        endpoint: &str,
        region: &str,
        bucket: &str,
        prefix: &str,
    ) -> Result<Self, Error> {
        Self::with_scheme(endpoint, region, bucket, prefix, true)
    }

    fn with_scheme(
        endpoint: &str,
        region: &str,
        bucket: &str,
        prefix: &str,
        allow_http: bool,
    ) -> Result<Self, Error> {
        if !valid_region(region) || !valid_bucket(bucket) {
            return Err(Error::InvalidInput);
        }
        let prefix = normalize_prefix(prefix)?;
        let (_, authority) = endpoint.split_once("://").ok_or(Error::InvalidInput)?;
        if endpoint.len() >= MAX_ENDPOINT_BYTES
            || authority
                .strip_suffix('/')
                .unwrap_or(authority)
                .contains(['/', '@', '\\', '?', '#'])
            || endpoint
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(Error::InvalidInput);
        }
        let url = Url::parse(endpoint).map_err(|_| Error::InvalidInput)?;
        let loopback = match url.host() {
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            _ => false,
        };
        let scheme_allowed =
            url.scheme() == "https" || (allow_http && url.scheme() == "http" && loopback);
        if !scheme_allowed
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return Err(Error::InvalidInput);
        }
        let origin = url.origin();
        if !origin.is_tuple() {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            endpoint: origin.ascii_serialization(),
            origin,
            region: region.to_owned(),
            bucket: bucket.to_owned(),
            prefix,
            allow_http,
            root_certificate: None,
            conditional_put: false,
        })
    }
}

/// Explicit S3 credentials read from an owner-scoped store.
///
/// No `Debug` implementation is provided so accidental diagnostics cannot
/// print credential material.
pub struct S3Credentials {
    owner: Owner,
    access_key_id: SecretBytes,
    secret_access_key: SecretBytes,
    session_token: Option<SecretBytes>,
}

impl S3Credentials {
    /// Validate explicit credentials supplied by the application.
    pub fn new(
        owner: Owner,
        access_key_id: SecretBytes,
        secret_access_key: SecretBytes,
        session_token: Option<SecretBytes>,
    ) -> Result<Self, Error> {
        credential_text(&access_key_id, MAX_ACCESS_KEY_BYTES)?;
        credential_text(&secret_access_key, MAX_SECRET_KEY_BYTES)?;
        if let Some(token) = &session_token {
            credential_text(token, MAX_SESSION_TOKEN_BYTES)?;
        }
        Ok(Self {
            owner,
            access_key_id,
            secret_access_key,
            session_token,
        })
    }

    /// Read credentials once from `store` for `owner`.
    ///
    /// `SecretStore::read` is blocking. Call this from the application's
    /// blocking worker, then pass the result to [`S3Files::new`] for the same
    /// owner. A missing or inaccessible reference is returned unchanged.
    pub fn read(
        store: &dyn SecretStore,
        owner: Owner,
        access_key_id: SecretRef,
        secret_access_key: SecretRef,
        session_token: Option<SecretRef>,
    ) -> Result<Self, Error> {
        let access_key_id = store.read(owner, access_key_id)?;
        let secret_access_key = store.read(owner, secret_access_key)?;
        let session_token = match session_token {
            Some(reference) => Some(store.read(owner, reference)?),
            None => None,
        };
        Self::new(owner, access_key_id, secret_access_key, session_token)
    }

    fn into_aws(self) -> Result<AwsCredential, Error> {
        let key_id = credential_text(&self.access_key_id, MAX_ACCESS_KEY_BYTES)?;
        let secret_key = credential_text(&self.secret_access_key, MAX_SECRET_KEY_BYTES)?;
        let token = match &self.session_token {
            Some(token) => Some(credential_text(token, MAX_SESSION_TOKEN_BYTES)?),
            None => None,
        };
        Ok(AwsCredential {
            key_id: key_id.to_owned(),
            secret_key: secret_key.to_owned(),
            token: token.map(str::to_owned),
        })
    }
}

/// File access and conditional mutations within one S3 prefix for one owner.
pub struct S3Files {
    owner: Owner,
    store: AmazonS3,
    client: reqwest::Client,
    config: S3Config,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
}

impl S3Files {
    /// Build a provider without performing network I/O.
    pub fn new(
        config: S3Config,
        credentials: S3Credentials,
        shutdown: &CancellationToken,
    ) -> Result<Self, Error> {
        let owner = credentials.owner;
        let credential = credentials.into_aws()?;
        let client = http::client(config.root_certificate.clone())?;
        let connector = http::S3Connector::new(client.clone(), config.origin.clone());
        let credentials: object_store::aws::AwsCredentialProvider =
            Arc::new(StaticCredentialProvider::new(credential));
        let store = AmazonS3Builder::new()
            .with_region(config.region.clone())
            .with_bucket_name(config.bucket.clone())
            .with_endpoint(config.endpoint.clone())
            .with_allow_http(config.allow_http)
            .with_virtual_hosted_style_request(false)
            .with_skip_signature(false)
            .with_credentials(credentials)
            .with_http_connector(connector)
            .with_retry(RetryConfig {
                max_retries: RETRIES,
                retry_timeout: RETRY_TIMEOUT,
                ..Default::default()
            })
            .build()
            .map_err(|_| Error::InvalidInput)?;
        Ok(Self {
            owner,
            store,
            client,
            config,
            stop: shutdown.child_token(),
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        })
    }

    async fn bounded<T>(
        &self,
        request: RequestContext<'_>,
        work: impl Future<Output = Result<T, Error>> + Send,
    ) -> Result<T, Error> {
        self.check_owner(request)?;
        within(&self.slots, &self.stop, request, work).await
    }

    fn check_owner(&self, request: RequestContext<'_>) -> Result<(), Error> {
        request.check()?;
        if request.owner() != self.owner {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    async fn list(&self, request: RequestContext<'_>, path: &FilePath) -> Result<Listing, Error> {
        let list_prefix = self.list_prefix(path)?;
        let mut listing = Listing {
            owner: self.owner,
            store: self.store.clone(),
            list_prefix,
            page_token: None,
            buffer: VecDeque::new(),
            pages_left: MAX_LIST_PAGES,
            stop: self.stop.clone(),
            slots: Arc::clone(&self.slots),
        };
        listing.fetch_page(request).await?;
        Ok(listing)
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
        let key = self.key(path)?;
        let location = ObjectPath::parse(&key).map_err(|_| Error::InvalidInput)?;
        let meta = self.store.head(&location).await.map_err(store_error)?;
        if offset >= meta.size {
            return Ok(Vec::new());
        }
        let end = offset.saturating_add(count).min(meta.size);
        let bytes = self
            .store
            .get_range(&location, offset..end)
            .await
            .map_err(store_error)?;
        let expected = usize::try_from(end - offset).map_err(|_| Error::Unavailable)?;
        if bytes.len() != expected {
            return Err(Error::Unavailable);
        }
        Ok(bytes.to_vec())
    }

    fn list_prefix(&self, path: &FilePath) -> Result<String, Error> {
        let key = self.key(path)?;
        if key.is_empty() {
            return Ok(String::new());
        }
        if key.len() >= MAX_KEY_BYTES {
            return Err(Error::InvalidInput);
        }
        Ok(format!("{key}/"))
    }

    fn key(&self, path: &FilePath) -> Result<String, Error> {
        let mut key = self.config.prefix.clone();
        for name in path.components() {
            let name = name.as_os_str().to_str().ok_or(Error::Unsupported)?;
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains('/')
                || name.chars().any(char::is_control)
            {
                return Err(Error::Unsupported);
            }
            if !key.is_empty() {
                key.push('/');
            }
            key.push_str(name);
            if key.len() > MAX_KEY_BYTES {
                return Err(Error::InvalidInput);
            }
        }
        Ok(key)
    }
}

impl Drop for S3Files {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl FileProvider for S3Files {
    fn open_directory<'a>(
        &'a self,
        request: RequestContext<'a>,
        path: &'a FilePath,
    ) -> CapabilityFuture<'a, Box<dyn DirectoryReader>> {
        Box::pin(async move {
            let listing = self.bounded(request, self.list(request, path)).await?;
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
    store: AmazonS3,
    list_prefix: String,
    page_token: Option<String>,
    buffer: VecDeque<FileEntry>,
    pages_left: usize,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
}

impl Listing {
    async fn fetch_page(&mut self, request: RequestContext<'_>) -> Result<(), Error> {
        request.check()?;
        if self.stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.pages_left == 0 {
            return Err(Error::ResourceExhausted);
        }
        let options = PaginatedListOptions {
            delimiter: Some(Cow::Borrowed("/")),
            max_keys: Some(LIST_PAGE_KEYS),
            page_token: self.page_token.clone(),
            ..Default::default()
        };
        let prefix = (!self.list_prefix.is_empty()).then_some(self.list_prefix.as_str());
        let page = self
            .store
            .list_paginated(prefix, options)
            .await
            .map_err(store_error)?;
        request.check()?;
        let token = page.page_token.filter(|token| !token.is_empty());
        if token.is_some() && token == self.page_token {
            return Err(Error::Unavailable);
        }
        if page.result.common_prefixes.len() + page.result.objects.len() > LIST_PAGE_KEYS {
            return Err(Error::ResourceExhausted);
        }

        let mut entries = Vec::new();
        let mut names = HashSet::new();
        for path in page.result.common_prefixes {
            if let Some(name) = direct_child(&self.list_prefix, path.as_ref())? {
                let name = FileName::new(name).map_err(|_| Error::Unsupported)?;
                if names.insert(name.as_os_str().to_owned()) {
                    entries.push(FileEntry {
                        name,
                        kind: FileKind::Directory,
                        size: None,
                    });
                }
            }
        }
        for object in page.result.objects {
            if let Some(name) = direct_child(&self.list_prefix, object.location.as_ref())? {
                let name = FileName::new(name).map_err(|_| Error::Unsupported)?;
                if names.insert(name.as_os_str().to_owned()) {
                    entries.push(FileEntry {
                        name,
                        kind: FileKind::File,
                        size: Some(object.size),
                    });
                }
            }
        }
        self.pages_left -= 1;
        self.page_token = token;
        self.buffer.extend(entries);
        Ok(())
    }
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
            let stop = self.stop.clone();
            let slots = Arc::clone(&self.slots);
            within(&slots, &stop, request, async {
                let mut fetched = 0;
                while self.buffer.is_empty()
                    && self.page_token.is_some()
                    && fetched < LIST_PAGES_PER_CALL
                {
                    self.fetch_page(request).await?;
                    fetched += 1;
                }
                Ok(())
            })
            .await?;
            let count = self.buffer.len().min(PAGE_ENTRIES);
            let entries = self.buffer.drain(..count).collect();
            Ok(DirectoryPage {
                entries,
                has_more: !self.buffer.is_empty() || self.page_token.is_some(),
            })
        })
    }
}

async fn within<T>(
    slots: &Arc<Semaphore>,
    stop: &CancellationToken,
    request: RequestContext<'_>,
    work: impl Future<Output = Result<T, Error>> + Send,
) -> Result<T, Error> {
    request.check()?;
    let _slot = slots.try_acquire().map_err(|_| Error::ResourceExhausted)?;
    let budget = request
        .deadline()
        .saturating_duration_since(Instant::now())
        .min(IO_TIMEOUT);
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(Error::Cancelled),
        result = tokio::time::timeout(budget, work) => result.map_err(|_| Error::DeadlineExceeded)?,
    };
    request.check()?;
    result
}

/// Accept only a direct child of the configured listing prefix.
///
/// `object_store` parses keys into [`ObjectPath`], which strips a trailing `/`.
/// A directory marker for the listed directory therefore arrives as the prefix
/// without its trailing slash and is skipped. Any other path outside the
/// prefix, or below another level, is a protocol violation and is rejected.
fn direct_child<'a>(prefix: &str, key: &'a str) -> Result<Option<&'a str>, Error> {
    if !prefix.is_empty() && key == prefix.trim_end_matches('/') {
        return Ok(None);
    }
    let Some(rest) = key.strip_prefix(prefix) else {
        return Err(Error::Unavailable);
    };
    if rest.is_empty() {
        return Ok(None);
    }
    if rest.contains('/') {
        return Err(Error::Unavailable);
    }
    Ok(Some(rest))
}

fn store_error(error: object_store::Error) -> Error {
    if let Some(http) = source_http_error(&error) {
        return (*http).into();
    }
    match error {
        object_store::Error::NotFound { .. } => Error::NotFound,
        object_store::Error::PermissionDenied { .. } => Error::PermissionDenied,
        object_store::Error::Unauthenticated { .. } => Error::AuthenticationFailed,
        object_store::Error::NotSupported { .. } | object_store::Error::NotImplemented { .. } => {
            Error::Unsupported
        }
        object_store::Error::InvalidPath { .. } => Error::InvalidInput,
        _ => Error::Unavailable,
    }
}

fn source_http_error(error: &object_store::Error) -> Option<&http::S3HttpError> {
    let mut source = std::error::Error::source(error);
    while let Some(current) = source {
        if let Some(error) = current.downcast_ref::<http::S3HttpError>() {
            return Some(error);
        }
        source = std::error::Error::source(current);
    }
    None
}

fn normalize_prefix(input: &str) -> Result<String, Error> {
    if input.len() > MAX_KEY_BYTES - 1 || input.contains("//") {
        return Err(Error::InvalidInput);
    }
    let value = input.strip_prefix('/').unwrap_or(input);
    let value = value.strip_suffix('/').unwrap_or(value);
    if value.is_empty() {
        return Ok(String::new());
    }
    for segment in value.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
    }
    Ok(value.to_owned())
}

fn valid_region(region: &str) -> bool {
    !region.is_empty()
        && region.len() <= 64
        && region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn valid_bucket(bucket: &str) -> bool {
    !bucket.is_empty()
        && bucket.len() <= 63
        && bucket != "."
        && bucket != ".."
        && !bucket.starts_with('.')
        && !bucket.starts_with('-')
        && !bucket.ends_with('.')
        && !bucket.ends_with('-')
        && bucket
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn credential_text(secret: &SecretBytes, maximum: usize) -> Result<&str, Error> {
    let bytes = secret.as_bytes();
    if bytes.is_empty() || bytes.len() > maximum {
        return Err(Error::InvalidInput);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Error::InvalidInput)?;
    if text.chars().any(char::is_control) || text.chars().any(char::is_whitespace) {
        return Err(Error::InvalidInput);
    }
    Ok(text)
}
