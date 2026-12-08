// SPDX-License-Identifier: GPL-3.0-only

//! Local resume state for interrupted syncs.
//!
//! The journal keeps the last committed base archive and any merge that has
//! been applied locally but not yet confirmed remotely. Both archives are
//! encrypted at rest with the user's sync passphrase.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use termera_domain::{CapabilityFuture, Error, Owner, RequestContext};
use termera_security::Passphrase;

use crate::revision::RevisionId;

const FORMAT: &str = "termera-sync-journal";
const VERSION: u32 = 1;
const MAX_INDEX_BYTES: usize = 8 * 1024;
const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;

/// A merge that must survive a process restart.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingSync {
    /// The remote revision the merge started from, if any.
    pub remote: Option<RevisionId>,
    /// The merged, plaintext configuration archive.
    pub merged: Vec<u8>,
    /// The revision created for `merged`, once the transport confirmed it.
    pub uploaded: Option<RevisionId>,
    /// Whether `merged` has already replaced the local configuration.
    pub applied: bool,
}

/// Durable sync state for one owner and endpoint.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Journal {
    pub base_revision: Option<RevisionId>,
    pub base_archive: Option<Vec<u8>>,
    pub pending: Option<PendingSync>,
}

impl Journal {
    pub fn validate(&self) -> Result<(), Error> {
        if self
            .base_archive
            .as_ref()
            .is_some_and(|archive| archive.len() > MAX_ARCHIVE_BYTES)
        {
            return Err(Error::ResourceExhausted);
        }
        if let Some(pending) = &self.pending {
            if pending.merged.is_empty() || pending.merged.len() > MAX_ARCHIVE_BYTES {
                return Err(Error::ResourceExhausted);
            }
        }
        Ok(())
    }
}

/// Storage for the resume journal.
pub trait SyncJournal: Send + Sync {
    fn load<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Option<Journal>>;

    fn save<'a>(
        &'a self,
        request: RequestContext<'a>,
        journal: Journal,
    ) -> CapabilityFuture<'a, ()>;

    fn clear<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()>;
}

/// Process-local journal for tests and embedded applications.
#[derive(Default)]
pub struct InMemoryJournal {
    journal: Mutex<Option<Journal>>,
}

impl SyncJournal for InMemoryJournal {
    fn load<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Option<Journal>> {
        Box::pin(async move {
            request.check()?;
            self.journal
                .lock()
                .map(|journal| journal.clone())
                .map_err(|_| Error::Internal)
        })
    }

    fn save<'a>(
        &'a self,
        request: RequestContext<'a>,
        journal: Journal,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            journal.validate()?;
            *self.journal.lock().map_err(|_| Error::Internal)? = Some(journal);
            Ok(())
        })
    }

    fn clear<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            *self.journal.lock().map_err(|_| Error::Internal)? = None;
            Ok(())
        })
    }
}

/// Encrypted journal files in an application-owned directory.
pub struct FileJournal {
    directory: PathBuf,
    passphrase: Arc<Passphrase>,
}

impl FileJournal {
    pub fn new(directory: impl Into<PathBuf>, passphrase: Arc<Passphrase>) -> Self {
        Self {
            directory: directory.into(),
            passphrase,
        }
    }

    fn paths(&self, owner: Owner) -> JournalPaths {
        let stem = format!("journal-{}-{}", owner.tenant_id, owner.user_id);
        JournalPaths {
            index: self.directory.join(format!("{stem}.json")),
            base: self.directory.join(format!("{stem}-base.age")),
            merged: self.directory.join(format!("{stem}-merged.age")),
        }
    }

    fn load_blocking(&self, owner: Owner) -> Result<Option<Journal>, Error> {
        let paths = self.paths(owner);
        let index = match read_file(&paths.index, MAX_INDEX_BYTES) {
            Ok(index) => index,
            Err(Error::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        let index: Index = match serde_json::from_slice(&index) {
            Ok(index) => index,
            Err(_) => return Ok(None),
        };
        if index.format != FORMAT || index.version != VERSION {
            return Ok(None);
        }
        if index.base_revision.is_none() && index.base_bytes.is_some() {
            return Ok(None);
        }
        let base_archive = match (&index.base_bytes, index.base_revision) {
            (Some(size), Some(_)) => {
                let encrypted = match read_file(&paths.base, MAX_ARCHIVE_BYTES + 16 * 1024) {
                    Ok(encrypted) => encrypted,
                    Err(_) => return Ok(None),
                };
                let archive = match self.passphrase.decrypt(&encrypted) {
                    Ok(archive) => archive.to_vec(),
                    Err(Error::AuthenticationFailed) => return Err(Error::AuthenticationFailed),
                    Err(_) => return Ok(None),
                };
                if archive.len() != *size || archive.len() > MAX_ARCHIVE_BYTES {
                    return Ok(None);
                }
                Some(archive)
            }
            (None, None) => None,
            _ => return Ok(None),
        };
        let pending = match index.pending {
            Some(pending_index) => {
                let encrypted = match read_file(&paths.merged, MAX_ARCHIVE_BYTES + 16 * 1024) {
                    Ok(encrypted) => encrypted,
                    Err(_) => return Ok(None),
                };
                let merged = match self.passphrase.decrypt(&encrypted) {
                    Ok(merged) => merged.to_vec(),
                    Err(Error::AuthenticationFailed) => return Err(Error::AuthenticationFailed),
                    Err(_) => return Ok(None),
                };
                if merged.len() != pending_index.merged_bytes
                    || merged.is_empty()
                    || merged.len() > MAX_ARCHIVE_BYTES
                {
                    return Ok(None);
                }
                Some(PendingSync {
                    remote: pending_index.remote,
                    merged,
                    uploaded: pending_index.uploaded,
                    applied: pending_index.applied,
                })
            }
            None => None,
        };
        let journal = Journal {
            base_revision: index.base_revision,
            base_archive,
            pending,
        };
        if journal.validate().is_err() {
            return Ok(None);
        }
        Ok(Some(journal))
    }

    fn save_blocking(&self, owner: Owner, journal: &Journal) -> Result<(), Error> {
        journal.validate()?;
        std::fs::create_dir_all(&self.directory).map_err(io_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.directory, std::fs::Permissions::from_mode(0o700))
                .map_err(io_error)?;
        }
        let paths = self.paths(owner);
        match &journal.base_archive {
            Some(archive) => {
                let encrypted = self.passphrase.encrypt(archive)?;
                write_atomic(&paths.base, &encrypted)?;
            }
            None => remove_if_present(&paths.base)?,
        }
        match &journal.pending {
            Some(pending) => {
                let encrypted = self.passphrase.encrypt(&pending.merged)?;
                write_atomic(&paths.merged, &encrypted)?;
            }
            None => remove_if_present(&paths.merged)?,
        }
        let index = Index {
            format: FORMAT.into(),
            version: VERSION,
            base_revision: journal.base_revision,
            base_bytes: journal.base_archive.as_ref().map(Vec::len),
            pending: journal.pending.as_ref().map(|pending| PendingIndex {
                remote: pending.remote,
                uploaded: pending.uploaded,
                applied: pending.applied,
                merged_bytes: pending.merged.len(),
            }),
        };
        let encoded = serde_json::to_vec(&index).map_err(|_| Error::Internal)?;
        if encoded.len() > MAX_INDEX_BYTES {
            return Err(Error::Internal);
        }
        write_atomic(&paths.index, &encoded)
    }

    fn clear_blocking(&self, owner: Owner) -> Result<(), Error> {
        let paths = self.paths(owner);
        remove_if_present(&paths.index)?;
        remove_if_present(&paths.base)?;
        remove_if_present(&paths.merged)
    }
}

impl SyncJournal for FileJournal {
    fn load<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Option<Journal>> {
        Box::pin(async move {
            request.check()?;
            let owner = request.owner();
            let directory = self.directory.clone();
            let passphrase = Arc::clone(&self.passphrase);
            let journal = tokio::task::spawn_blocking(move || {
                FileJournal {
                    directory,
                    passphrase,
                }
                .load_blocking(owner)
            })
            .await
            .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(journal)
        })
    }

    fn save<'a>(
        &'a self,
        request: RequestContext<'a>,
        journal: Journal,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            let owner = request.owner();
            let directory = self.directory.clone();
            let passphrase = Arc::clone(&self.passphrase);
            tokio::task::spawn_blocking(move || {
                FileJournal {
                    directory,
                    passphrase,
                }
                .save_blocking(owner, &journal)
            })
            .await
            .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(())
        })
    }

    fn clear<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            request.check()?;
            let owner = request.owner();
            let directory = self.directory.clone();
            let passphrase = Arc::clone(&self.passphrase);
            tokio::task::spawn_blocking(move || {
                FileJournal {
                    directory,
                    passphrase,
                }
                .clear_blocking(owner)
            })
            .await
            .map_err(|_| Error::Internal)??;
            request.check()?;
            Ok(())
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    format: String,
    version: u32,
    #[serde(default)]
    base_revision: Option<RevisionId>,
    #[serde(default)]
    base_bytes: Option<usize>,
    #[serde(default)]
    pending: Option<PendingIndex>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingIndex {
    #[serde(default)]
    remote: Option<RevisionId>,
    #[serde(default)]
    uploaded: Option<RevisionId>,
    applied: bool,
    merged_bytes: usize,
}

struct JournalPaths {
    index: PathBuf,
    base: PathBuf,
    merged: PathBuf,
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    let metadata = std::fs::metadata(path).map_err(io_error)?;
    let length = usize::try_from(metadata.len()).map_err(|_| Error::ResourceExhausted)?;
    if length > limit {
        return Err(Error::ResourceExhausted);
    }
    std::fs::read(path).map_err(io_error)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let parent = path.parent().ok_or(Error::InvalidInput)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Error::InvalidInput)?;
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let suffix = u64::from_be_bytes(random);
    let temporary = parent.join(format!(".{name}.{suffix:016x}.tmp"));
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(io_error)?;
        file.write_all(bytes).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
    }
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        io_error(error)
    })
}

fn remove_if_present(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

fn io_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound,
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        std::io::ErrorKind::AlreadyExists => Error::Conflict,
        std::io::ErrorKind::InvalidInput => Error::InvalidInput,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use termera_domain::{TenantId, UserId};

    use super::*;
    use crate::revision::DeviceId;

    fn request<'a>() -> RequestContext<'a> {
        RequestContext::new(
            Owner {
                tenant_id: TenantId::new(1).unwrap(),
                user_id: UserId::new(1).unwrap(),
            },
            Instant::now() + Duration::from_secs(300),
            &|| false,
        )
    }

    fn sample() -> Journal {
        let device = DeviceId::from_hex("0123456789abcdef").unwrap();
        Journal {
            base_revision: Some(RevisionId::new(4, device).unwrap()),
            base_archive: Some(b"{}".to_vec()),
            pending: Some(PendingSync {
                remote: Some(RevisionId::new(4, device).unwrap()),
                merged: b"{}".to_vec(),
                uploaded: None,
                applied: false,
            }),
        }
    }

    #[tokio::test]
    async fn encrypted_journal_survives_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let passphrase = Arc::new(Passphrase::new("journal test passphrase".into()).unwrap());
        let journal = FileJournal::new(directory.path(), passphrase.clone());
        let value = sample();
        journal.save(request(), value.clone()).await.unwrap();
        assert_eq!(journal.load(request()).await.unwrap(), Some(value));
        let index = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .unwrap();
        let index = std::fs::read(index).unwrap();
        assert!(!index.windows(3).any(|window| window == b"{}"));
        journal.clear(request()).await.unwrap();
        assert_eq!(journal.load(request()).await.unwrap(), None);
        assert!(!directory.path().join("journal-").exists());
    }

    #[tokio::test]
    async fn a_wrong_passphrase_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let first = Arc::new(Passphrase::new("journal test passphrase".into()).unwrap());
        FileJournal::new(directory.path(), first)
            .save(request(), sample())
            .await
            .unwrap();
        let second = Arc::new(Passphrase::new("different test passphrase".into()).unwrap());
        assert_eq!(
            FileJournal::new(directory.path(), second)
                .load(request())
                .await,
            Err(Error::AuthenticationFailed)
        );
    }
}
