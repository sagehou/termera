// SPDX-License-Identifier: GPL-3.0-only

//! Transport contracts for encrypted configuration revisions.

use std::num::NonZeroU32;

use termera_domain::{
    CapabilityFuture, Error, RequestContext,
    files::{FileName, FilePath, FileReader},
};

use crate::revision::{MAX_REVISION_BYTES, RevisionId, sorted_revisions};

mod git;
mod local;
mod s3;
mod sftp;
mod webdav;

pub use git::GitRevisionStore;
pub use local::LocalDirectoryStore;
pub use s3::S3RevisionStore;
pub use sftp::SftpRevisionStore;
pub use webdav::WebDavRevisionStore;

/// Append-only revision storage. Implementations never overwrite a revision
/// and report an existing target as [`Error::Conflict`].
pub trait RevisionStore: Send + Sync {
    fn list<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<RevisionId>>;

    fn read<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: &'a RevisionId,
    ) -> CapabilityFuture<'a, Vec<u8>>;

    fn create<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: RevisionId,
        bytes: Vec<u8>,
    ) -> CapabilityFuture<'a, ()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncTransportKind {
    Git,
    WebDav,
    Sftp,
    S3,
    Smb,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransportSupport {
    pub kind: SyncTransportKind,
    pub available: bool,
    pub reason: Option<&'static str>,
}

/// The transports shipped in this increment. SMB stays unavailable until the
/// upstream dependency set required by issue #63 is released.
pub const fn transport_support() -> [TransportSupport; 5] {
    [
        TransportSupport {
            kind: SyncTransportKind::Git,
            available: true,
            reason: None,
        },
        TransportSupport {
            kind: SyncTransportKind::WebDav,
            available: true,
            reason: None,
        },
        TransportSupport {
            kind: SyncTransportKind::Sftp,
            available: true,
            reason: None,
        },
        TransportSupport {
            kind: SyncTransportKind::S3,
            available: true,
            reason: None,
        },
        TransportSupport {
            kind: SyncTransportKind::Smb,
            available: false,
            reason: Some("blocked by #63 until released SMB dependencies exist"),
        },
    ]
}

pub(crate) fn revision_path(root: &FilePath, revision: RevisionId) -> Result<FilePath, Error> {
    Ok(root.join(FileName::new(revision.file_name())?))
}

pub(crate) fn checked_revisions(
    revisions: impl IntoIterator<Item = RevisionId>,
) -> Result<Vec<RevisionId>, Error> {
    sorted_revisions(revisions.into_iter().collect())
}

pub(crate) struct BytesReader {
    bytes: Vec<u8>,
}

impl BytesReader {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }
}

impl FileReader for BytesReader {
    fn size(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let start = usize::try_from(offset).map_err(|_| Error::InvalidInput)?;
            if start > self.bytes.len() {
                return Err(Error::InvalidInput);
            }
            let limit = usize::try_from(limit.get()).map_err(|_| Error::InvalidInput)?;
            let end = start.saturating_add(limit).min(self.bytes.len());
            Ok(self.bytes[start..end].to_vec())
        })
    }
}

pub(crate) fn read_bounded<'a>(
    reader: &'a mut impl FileReader,
    request: RequestContext<'a>,
    limit: NonZeroU32,
) -> CapabilityFuture<'a, Vec<u8>> {
    Box::pin(async move {
        let mut bytes = Vec::new();
        loop {
            request.check()?;
            let chunk = reader
                .read_range(request, bytes.len() as u64, limit)
                .await?;
            if chunk.is_empty() {
                return Ok(bytes);
            }
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_REVISION_BYTES {
                return Err(Error::ResourceExhausted);
            }
        }
    })
}

pub(crate) fn io_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound,
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        std::io::ErrorKind::AlreadyExists => Error::Conflict,
        std::io::ErrorKind::InvalidInput => Error::InvalidInput,
        _ => Error::Unavailable,
    }
}
