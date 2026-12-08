// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU32;

use termera_domain::{
    CapabilityFuture, Error, RequestContext,
    files::{DirectoryReader, FileKind, FilePath, FileProvider, MAX_READ_BYTES},
};
use termera_protocols::webdav::WebDavFiles;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    BytesReader, RevisionStore, checked_revisions, revision_path,
};
use crate::revision::{MAX_REVISION_BYTES, MAX_REVISIONS, RevisionId};

/// Append-only revisions in a WebDAV collection. Uploads use the provider's
/// create-only staging and `MOVE` publication.
pub struct WebDavRevisionStore {
    files: WebDavFiles,
    root: FilePath,
    cancel: CancellationToken,
}

impl WebDavRevisionStore {
    pub fn new(files: WebDavFiles, root: FilePath, cancel: CancellationToken) -> Self {
        Self {
            files,
            root,
            cancel,
        }
    }
}

impl RevisionStore for WebDavRevisionStore {
    fn list<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<RevisionId>> {
        Box::pin(async move {
            let mut reader = self.files.open_directory(request, &self.root).await?;
            let mut revisions = Vec::new();
            let mut scanned = 0_usize;
            loop {
                request.check()?;
                let page = reader.next_page(request).await?;
                scanned = scanned.saturating_add(page.entries.len());
                if scanned > MAX_REVISIONS * 16 {
                    return Err(Error::ResourceExhausted);
                }
                for entry in page.entries {
                    if entry.kind != FileKind::File {
                        continue;
                    }
                    let Some(name) = entry.name.as_os_str().to_str() else {
                        continue;
                    };
                    if let Ok(revision) = RevisionId::parse_name(name) {
                        revisions.push(revision);
                    }
                }
                if revisions.len() > MAX_REVISIONS {
                    return Err(Error::ResourceExhausted);
                }
                if !page.has_more {
                    return checked_revisions(revisions);
                }
            }
        })
    }

    fn read<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: &'a RevisionId,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            let path = revision_path(&self.root, *revision)?;
            let limit = NonZeroU32::new(MAX_READ_BYTES).ok_or(Error::Internal)?;
            let mut bytes = Vec::new();
            loop {
                request.check()?;
                let chunk = self
                    .files
                    .read_range(request, &path, bytes.len() as u64, limit)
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

    fn create<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: RevisionId,
        bytes: Vec<u8>,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            if bytes.is_empty() || bytes.len() > MAX_REVISION_BYTES {
                return Err(Error::ResourceExhausted);
            }
            let path = revision_path(&self.root, revision)?;
            let mut source = BytesReader::new(bytes);
            let (progress, _receiver) = watch::channel(0);
            self.files
                .upload_new_file(request, &path, &mut source, &self.cancel, progress)
                .await
                .map(|_| ())
        })
    }
}
