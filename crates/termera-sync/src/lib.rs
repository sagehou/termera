// SPDX-License-Identifier: GPL-3.0-only

//! UI-independent encrypted configuration sync for P21 [#18](https://github.com/sagehou/termera/issues/18).
//!
//! The crate models remote storage as an append-only set of named revisions.
//! Every revision contains a small authenticated header and an age-encrypted
//! configuration archive; the passphrase never leaves the client. Local state
//! is merged three ways, conflicts are reported, and a resume journal makes an
//! interrupted download, local apply, or upload safe to repeat.
//!
//! Transports are Git, WebDAV, SFTP, and S3. SMB remains unavailable until the
//! dependency set tracked by #63 is released.
#![forbid(unsafe_code)]

mod engine;
mod journal;
mod revision;
mod transport;

pub use engine::{
    ConfigurationArchive, SyncAction, SyncAuditEntry, SyncConflict, SyncEngine, SyncOutcome,
};
pub use journal::{FileJournal, InMemoryJournal, Journal, PendingSync, SyncJournal};
pub use revision::{
    DecodedRevision, DeviceId, MAX_REVISION_BYTES, MAX_REVISIONS, RevisionHeader, RevisionId,
    decode_revision, decrypt_archive, encode_revision, encrypt_archive, sorted_revisions,
};
pub use transport::{
    GitRevisionStore, LocalDirectoryStore, RevisionStore, S3RevisionStore, SftpRevisionStore,
    SyncTransportKind, TransportSupport, WebDavRevisionStore, transport_support,
};
