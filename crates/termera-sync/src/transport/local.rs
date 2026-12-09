// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};

use termera_domain::{CapabilityFuture, Error, RequestContext};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{RevisionStore, checked_revisions, io_error};
use crate::revision::{MAX_REVISION_BYTES, RevisionId};

/// Append-only revisions in a local directory. Used by tests and by callers
/// that already mount a synchronized filesystem.
#[derive(Clone, Debug)]
pub struct LocalDirectoryStore {
    root: PathBuf,
}

impl LocalDirectoryStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn entry(&self, revision: RevisionId) -> PathBuf {
        self.root.join(revision.file_name())
    }
}

impl RevisionStore for LocalDirectoryStore {
    fn list<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<RevisionId>> {
        Box::pin(async move {
            request.check()?;
            let mut entries = match tokio::fs::read_dir(&self.root).await {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Vec::new());
                }
                Err(error) => return Err(io_error(error)),
            };
            let mut revisions = Vec::new();
            while let Some(entry) = entries.next_entry().await.map_err(io_error)? {
                request.check()?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if let Ok(revision) = RevisionId::parse_name(name) {
                    revisions.push(revision);
                }
                if revisions.len() > crate::revision::MAX_REVISIONS {
                    return Err(Error::ResourceExhausted);
                }
            }
            checked_revisions(revisions)
        })
    }

    fn read<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: &'a RevisionId,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            request.check()?;
            let file = tokio::fs::File::open(self.entry(*revision))
                .await
                .map_err(io_error)?;
            let mut bytes = Vec::new();
            file.take((MAX_REVISION_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await
                .map_err(io_error)?;
            if bytes.len() > MAX_REVISION_BYTES {
                return Err(Error::ResourceExhausted);
            }
            Ok(bytes)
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
            tokio::fs::create_dir_all(&self.root)
                .await
                .map_err(io_error)?;
            let path = self.entry(revision);
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await
                .map_err(io_error)?;
            let result = async {
                file.write_all(&bytes).await.map_err(io_error)?;
                file.sync_all().await.map_err(io_error)?;
                Ok(())
            }
            .await;
            drop(file);
            if result.is_err() {
                let _ = tokio::fs::remove_file(&path).await;
            }
            result
        })
    }
}
