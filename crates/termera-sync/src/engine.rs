// SPDX-License-Identifier: GPL-3.0-only

//! Three-way, encrypted configuration sync over append-only revisions.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use termera_domain::{CapabilityFuture, Error, RequestContext};
use termera_security::Passphrase;
use termera_storage::{
    ConfigurationConflict, MergedConfiguration, SqliteStore, merge_configuration,
};

use crate::{
    journal::{Journal, PendingSync, SyncJournal},
    revision::{
        DeviceId, RevisionId, decode_revision, encode_revision, encrypt_archive, sorted_revisions,
    },
    transport::RevisionStore,
};

const MAX_ATTEMPTS: usize = 4;
const MAX_AUDIT_ENTRIES: usize = 128;

pub use termera_storage::ConfigurationConflict as SyncConflict;

/// The application's local configuration, exported and replaced atomically.
pub trait ConfigurationArchive: Send + Sync {
    fn export<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<u8>>;

    fn replace<'a>(
        &'a self,
        request: RequestContext<'a>,
        merged: Vec<u8>,
    ) -> CapabilityFuture<'a, ()>;
}

impl ConfigurationArchive for SqliteStore {
    fn export<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(self.export_configuration(request))
    }

    fn replace<'a>(
        &'a self,
        request: RequestContext<'a>,
        merged: Vec<u8>,
    ) -> CapabilityFuture<'a, ()> {
        Box::pin(self.replace_configuration(request, merged))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncAction {
    Unchanged,
    Adopted,
    Published,
}

impl SyncAction {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Adopted => "adopted",
            Self::Published => "published",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncOutcome {
    pub action: SyncAction,
    pub revision: Option<RevisionId>,
    pub conflicts: Vec<ConfigurationConflict>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncAuditEntry {
    pub at_unix_seconds: u64,
    pub action: &'static str,
    pub revision: Option<String>,
    pub conflicts: usize,
    pub error: Option<&'static str>,
}

/// Coordinates the local archive, the encrypted revision store, and the resume journal.
pub struct SyncEngine {
    store: Arc<dyn RevisionStore>,
    archive: Arc<dyn ConfigurationArchive>,
    journal: Arc<dyn SyncJournal>,
    passphrase: Arc<Passphrase>,
    device: DeviceId,
    audit: Mutex<VecDeque<SyncAuditEntry>>,
}

impl SyncEngine {
    pub fn new(
        store: Arc<dyn RevisionStore>,
        archive: Arc<dyn ConfigurationArchive>,
        journal: Arc<dyn SyncJournal>,
        passphrase: Arc<Passphrase>,
        device: DeviceId,
    ) -> Self {
        Self {
            store,
            archive,
            journal,
            passphrase,
            device,
            audit: Mutex::new(VecDeque::new()),
        }
    }

    /// Run one sync. A failure leaves the resume journal in place, so the next
    /// call continues from the last confirmed stage.
    pub async fn sync(&self, request: RequestContext<'_>) -> Result<SyncOutcome, Error> {
        request.check()?;
        let mut journal = self.journal.load(request).await?.unwrap_or_default();
        let mut local = self.archive.export(request).await?;
        let result = self.run(request, &mut journal, &mut local).await;
        self.record(&result);
        result
    }

    pub fn audit(&self) -> Vec<SyncAuditEntry> {
        self.audit
            .lock()
            .map(|audit| audit.iter().cloned().collect())
            .unwrap_or_default()
    }

    async fn run(
        &self,
        request: RequestContext<'_>,
        journal: &mut Journal,
        local: &mut Vec<u8>,
    ) -> Result<SyncOutcome, Error> {
        for _ in 0..MAX_ATTEMPTS {
            request.check()?;
            let latest = self.latest(request).await?;
            if let Some(pending) = journal.pending.as_ref().cloned() {
                if !self.can_resume(&pending, latest) {
                    journal.pending = None;
                    self.journal.save(request, journal.clone()).await?;
                } else {
                    if !pending.applied {
                        self.archive
                            .replace(request, pending.merged.clone())
                            .await?;
                        *local = pending.merged.clone();
                        if let Some(state) = journal.pending.as_mut() {
                            state.applied = true;
                        }
                        self.journal.save(request, journal.clone()).await?;
                    }
                    if let (Some(uploaded), Some(meta)) = (pending.uploaded, latest) {
                        if uploaded == meta {
                            self.commit(request, journal, meta, &pending.merged).await?;
                            return Ok(SyncOutcome {
                                action: SyncAction::Published,
                                revision: Some(meta),
                                conflicts: Vec::new(),
                            });
                        }
                    }
                    let revision = self
                        .publish(request, journal, &pending.merged, latest)
                        .await?;
                    return Ok(SyncOutcome {
                        action: SyncAction::Published,
                        revision: Some(revision),
                        conflicts: Vec::new(),
                    });
                }
            }

            let latest = self.latest(request).await?;
            match latest {
                None => {
                    let revision = self
                        .publish(request, journal, local.as_slice(), None)
                        .await?;
                    return Ok(SyncOutcome {
                        action: SyncAction::Published,
                        revision: Some(revision),
                        conflicts: Vec::new(),
                    });
                }
                Some(meta) => {
                    if journal.base_revision == Some(meta)
                        && journal.base_archive.as_deref() == Some(local.as_slice())
                    {
                        return Ok(SyncOutcome {
                            action: SyncAction::Unchanged,
                            revision: Some(meta),
                            conflicts: Vec::new(),
                        });
                    }
                    if journal.base_revision == Some(meta) {
                        let revision = self
                            .publish(request, journal, local.as_slice(), Some(meta))
                            .await?;
                        return Ok(SyncOutcome {
                            action: SyncAction::Published,
                            revision: Some(revision),
                            conflicts: Vec::new(),
                        });
                    }

                    let received = self.store.read(request, &meta).await?;
                    let decoded = decode_revision(&received)?;
                    if decoded.header.id()? != meta {
                        return Err(Error::InvalidInput);
                    }
                    let remote = self.decrypt(decoded.ciphertext).await?;
                    let merged = self
                        .merge(journal.base_archive.clone(), local.clone(), remote.clone())
                        .await?;
                    let conflicts = merged.conflicts.clone();
                    if merged.encoded == remote {
                        if *local != remote {
                            self.archive
                                .replace(request, merged.encoded.clone())
                                .await?;
                            *local = merged.encoded.clone();
                        }
                        self.commit(request, journal, meta, &merged.encoded).await?;
                        return Ok(SyncOutcome {
                            action: SyncAction::Adopted,
                            revision: Some(meta),
                            conflicts,
                        });
                    }
                    if *local != merged.encoded {
                        self.archive
                            .replace(request, merged.encoded.clone())
                            .await?;
                        *local = merged.encoded.clone();
                    }
                    journal.pending = Some(PendingSync {
                        remote: Some(meta),
                        merged: merged.encoded.clone(),
                        uploaded: None,
                        applied: true,
                    });
                    self.journal.save(request, journal.clone()).await?;
                    let revision = self
                        .publish(request, journal, &merged.encoded, Some(meta))
                        .await?;
                    return Ok(SyncOutcome {
                        action: SyncAction::Published,
                        revision: Some(revision),
                        conflicts,
                    });
                }
            }
        }
        Err(Error::Conflict)
    }

    fn can_resume(&self, pending: &PendingSync, latest: Option<RevisionId>) -> bool {
        match latest {
            None => true,
            Some(meta) => {
                pending.uploaded == Some(meta)
                    || pending.remote == Some(meta)
                    || pending.remote.is_some_and(|remote| meta < remote)
            }
        }
    }

    async fn publish(
        &self,
        request: RequestContext<'_>,
        journal: &mut Journal,
        archive: &[u8],
        parent: Option<RevisionId>,
    ) -> Result<RevisionId, Error> {
        if journal.pending.is_none() {
            journal.pending = Some(PendingSync {
                remote: parent,
                merged: archive.to_vec(),
                uploaded: None,
                applied: true,
            });
            self.journal.save(request, journal.clone()).await?;
        }
        let mut revisions = self.revisions(request).await?;
        let mut number = revisions
            .last()
            .map_or(1, |revision| revision.number().saturating_add(1));
        for _ in 0..3 {
            let revision = RevisionId::new(number, self.device).map_err(|_| Error::Conflict)?;
            if revisions.contains(&revision) {
                let received = self.store.read(request, &revision).await?;
                let decoded = decode_revision(&received)?;
                if decoded.header.id()? != revision {
                    return Err(Error::InvalidInput);
                }
                let existing = self.decrypt(decoded.ciphertext).await?;
                if existing.as_slice() == archive {
                    return self
                        .finish_publish(request, journal, revision, archive)
                        .await;
                }
                number = number.checked_add(1).ok_or(Error::Conflict)?;
                continue;
            }

            let ciphertext = self.encrypt(archive.to_vec()).await?;
            let encoded = encode_revision(
                revision,
                parent.into_iter().collect(),
                now_unix_seconds(),
                &ciphertext,
            )?;
            match self.store.create(request, revision, encoded).await {
                Ok(()) => {
                    return self
                        .finish_publish(request, journal, revision, archive)
                        .await;
                }
                Err(Error::Conflict) => {
                    revisions = self.revisions(request).await?;
                    if revisions.contains(&revision) {
                        let received = self.store.read(request, &revision).await?;
                        let decoded = decode_revision(&received)?;
                        if decoded.header.id()? != revision {
                            return Err(Error::InvalidInput);
                        }
                        let existing = self.decrypt(decoded.ciphertext).await?;
                        if existing.as_slice() == archive {
                            return self
                                .finish_publish(request, journal, revision, archive)
                                .await;
                        }
                    }
                    number = number.checked_add(1).ok_or(Error::Conflict)?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::Conflict)
    }

    async fn finish_publish(
        &self,
        request: RequestContext<'_>,
        journal: &mut Journal,
        revision: RevisionId,
        archive: &[u8],
    ) -> Result<RevisionId, Error> {
        if let Some(pending) = journal.pending.as_mut() {
            pending.uploaded = Some(revision);
        }
        self.journal.save(request, journal.clone()).await?;
        self.commit(request, journal, revision, archive).await?;
        Ok(revision)
    }

    async fn commit(
        &self,
        request: RequestContext<'_>,
        journal: &mut Journal,
        revision: RevisionId,
        archive: &[u8],
    ) -> Result<(), Error> {
        journal.base_revision = Some(revision);
        journal.base_archive = Some(archive.to_vec());
        journal.pending = None;
        self.journal.save(request, journal.clone()).await
    }

    async fn latest(&self, request: RequestContext<'_>) -> Result<Option<RevisionId>, Error> {
        Ok(self.revisions(request).await?.last().copied())
    }

    async fn revisions(&self, request: RequestContext<'_>) -> Result<Vec<RevisionId>, Error> {
        let revisions = self.store.list(request).await?;
        sorted_revisions(revisions)
    }

    async fn encrypt(&self, archive: Vec<u8>) -> Result<Vec<u8>, Error> {
        let passphrase = Arc::clone(&self.passphrase);
        tokio::task::spawn_blocking(move || encrypt_archive(&archive, &passphrase))
            .await
            .map_err(|_| Error::Internal)?
    }

    async fn decrypt(&self, ciphertext: Vec<u8>) -> Result<Vec<u8>, Error> {
        let passphrase = Arc::clone(&self.passphrase);
        tokio::task::spawn_blocking(move || {
            crate::revision::decrypt_archive(&ciphertext, &passphrase)
        })
        .await
        .map_err(|_| Error::Internal)?
    }

    async fn merge(
        &self,
        base: Option<Vec<u8>>,
        local: Vec<u8>,
        remote: Vec<u8>,
    ) -> Result<MergedConfiguration, Error> {
        tokio::task::spawn_blocking(move || merge_configuration(base.as_deref(), &local, &remote))
            .await
            .map_err(|_| Error::Internal)?
    }

    fn record(&self, result: &Result<SyncOutcome, Error>) {
        let entry = match result {
            Ok(outcome) => SyncAuditEntry {
                at_unix_seconds: now_unix_seconds(),
                action: outcome.action.code(),
                revision: outcome.revision.map(RevisionId::file_name),
                conflicts: outcome.conflicts.len(),
                error: None,
            },
            Err(error) => SyncAuditEntry {
                at_unix_seconds: now_unix_seconds(),
                action: "failed",
                revision: None,
                conflicts: 0,
                error: Some(error.code()),
            },
        };
        if let Ok(mut audit) = self.audit.lock() {
            if audit.len() >= MAX_AUDIT_ENTRIES {
                audit.pop_front();
            }
            audit.push_back(entry);
        }
    }
}

fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}
