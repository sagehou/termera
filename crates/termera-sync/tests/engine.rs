// SPDX-License-Identifier: GPL-3.0-only

use std::{
    num::NonZeroU16,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::{
    CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, Owner,
    RequestContext, Store, TenantId, UserId,
};
use termera_security::Passphrase;
use termera_storage::SqliteStore;
use termera_sync::{
    ConfigurationArchive, DeviceId, InMemoryJournal, LocalDirectoryStore, RevisionId,
    RevisionStore, SyncAction, SyncEngine, SyncJournal, SyncTransportKind, transport_support,
};
use tokio::runtime::Handle;

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn request<'a>() -> RequestContext<'a> {
    RequestContext::new(owner(), Instant::now() + Duration::from_secs(300), &|| {
        false
    })
}

fn profile(id: u128, name: &str) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(id).unwrap(),
        name.into(),
        ConnectionTarget::Ssh {
            host: "2001:db8::1".into(),
            port: NonZeroU16::new(22).unwrap(),
            username: Some("operator".into()),
        },
        None,
    )
    .unwrap()
}

fn passphrase() -> Arc<Passphrase> {
    Arc::new(Passphrase::new("sync integration passphrase".into()).unwrap())
}

struct Device {
    store: Arc<SqliteStore>,
    engine: SyncEngine,
    journal: Arc<InMemoryJournal>,
}

fn device(
    transport: Arc<dyn RevisionStore>,
    journal: Arc<InMemoryJournal>,
    device: &str,
    passphrase: Arc<Passphrase>,
) -> Device {
    let store = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
    let archive: Arc<dyn ConfigurationArchive> = store.clone();
    let engine = SyncEngine::new(
        transport,
        archive,
        journal.clone(),
        passphrase,
        DeviceId::from_hex(device).unwrap(),
    );
    Device {
        store,
        engine,
        journal,
    }
}

#[tokio::test]
async fn publishes_encrypted_revisions_and_adopts_them_on_another_device() {
    let directory = tempfile::tempdir().unwrap();
    let transport: Arc<dyn RevisionStore> = Arc::new(LocalDirectoryStore::new(directory.path()));
    let passphrase = passphrase();
    let first = device(
        transport.clone(),
        Arc::new(InMemoryJournal::default()),
        "1111111111111111",
        passphrase.clone(),
    );
    let second = device(
        transport.clone(),
        Arc::new(InMemoryJournal::default()),
        "2222222222222222",
        passphrase,
    );
    first
        .store
        .save_connection(request(), profile(1, "Alpha"))
        .await
        .unwrap();

    let published = first.engine.sync(request()).await.unwrap();
    assert_eq!(published.action, SyncAction::Published);
    assert_eq!(published.conflicts, Vec::new());
    assert!(published.revision.is_some());
    assert_eq!(
        first.engine.sync(request()).await.unwrap().action,
        SyncAction::Unchanged
    );

    let adopted = second.engine.sync(request()).await.unwrap();
    assert_eq!(adopted.action, SyncAction::Adopted);
    assert_eq!(adopted.revision, published.revision);
    assert_eq!(
        second.store.list_connections(request()).await.unwrap()[0].name(),
        "Alpha"
    );

    first
        .store
        .save_connection(request(), profile(1, "Beta"))
        .await
        .unwrap();
    let updated = first.engine.sync(request()).await.unwrap();
    assert_eq!(updated.action, SyncAction::Published);
    assert_ne!(updated.revision, published.revision);
    assert_eq!(
        second.engine.sync(request()).await.unwrap().action,
        SyncAction::Adopted
    );
    assert_eq!(
        second.store.list_connections(request()).await.unwrap()[0].name(),
        "Beta"
    );

    for entry in std::fs::read_dir(directory.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert_eq!(&bytes[..4], b"TSYN");
        assert!(!bytes.windows(6).any(|window| window == b"Alpha"));
        assert!(!bytes.windows(5).any(|window| window == b"Beta"));
        assert!(!bytes.windows(11).any(|window| window == b"connections"));
    }
    assert_eq!(first.engine.audit().len(), 3);
    assert!(
        first
            .engine
            .audit()
            .iter()
            .all(|entry| entry.error.is_none())
    );
}

struct FailingStore {
    inner: Arc<LocalDirectoryStore>,
    fail_create: AtomicBool,
}

impl RevisionStore for FailingStore {
    fn list<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, Vec<RevisionId>> {
        self.inner.list(request)
    }

    fn read<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: &'a RevisionId,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        self.inner.read(request, revision)
    }

    fn create<'a>(
        &'a self,
        request: RequestContext<'a>,
        revision: RevisionId,
        bytes: Vec<u8>,
    ) -> CapabilityFuture<'a, ()> {
        if self.fail_create.load(Ordering::SeqCst) {
            return Box::pin(async move { Err(Error::Unavailable) });
        }
        self.inner.create(request, revision, bytes)
    }
}

#[tokio::test]
async fn an_interrupted_upload_resumes_without_duplicating_or_losing_changes() {
    let directory = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalDirectoryStore::new(directory.path()));
    let failing = Arc::new(FailingStore {
        inner: local,
        fail_create: AtomicBool::new(false),
    });
    let passphrase = passphrase();
    let first = device(
        failing.clone(),
        Arc::new(InMemoryJournal::default()),
        "1111111111111111",
        passphrase.clone(),
    );
    let second = device(
        failing.clone(),
        Arc::new(InMemoryJournal::default()),
        "2222222222222222",
        passphrase.clone(),
    );
    first
        .store
        .save_connection(request(), profile(1, "First"))
        .await
        .unwrap();
    first
        .store
        .save_connection(request(), profile(2, "Shared"))
        .await
        .unwrap();
    first.engine.sync(request()).await.unwrap();
    second.engine.sync(request()).await.unwrap();

    first
        .store
        .save_connection(request(), profile(1, "First changed"))
        .await
        .unwrap();
    second
        .store
        .save_connection(request(), profile(2, "Second changed"))
        .await
        .unwrap();
    let second_revision = second
        .engine
        .sync(request())
        .await
        .unwrap()
        .revision
        .unwrap();

    failing.fail_create.store(true, Ordering::SeqCst);
    assert_eq!(first.engine.sync(request()).await, Err(Error::Unavailable));
    let journal = first.journal.load(request()).await.unwrap().unwrap();
    let pending = journal.pending.as_ref().unwrap();
    assert!(pending.applied);
    assert_eq!(pending.uploaded, None);
    assert_eq!(pending.remote, Some(second_revision));
    let names = first.store.list_connections(request()).await.unwrap();
    assert!(
        names
            .iter()
            .any(|profile| profile.name() == "First changed")
    );
    assert!(
        names
            .iter()
            .any(|profile| profile.name() == "Second changed")
    );

    failing.fail_create.store(false, Ordering::SeqCst);
    let resumed = first.engine.sync(request()).await.unwrap();
    assert_eq!(resumed.action, SyncAction::Published);
    assert!(resumed.conflicts.is_empty());
    let journal = first.journal.load(request()).await.unwrap().unwrap();
    assert!(journal.pending.is_none());
    assert_eq!(journal.base_revision, resumed.revision);
    assert_eq!(failing.list(request()).await.unwrap().len(), 3);

    second.engine.sync(request()).await.unwrap();
    let names = second.store.list_connections(request()).await.unwrap();
    assert!(
        names
            .iter()
            .any(|profile| profile.name() == "First changed")
    );
    assert!(
        names
            .iter()
            .any(|profile| profile.name() == "Second changed")
    );
}

#[tokio::test]
async fn conflicting_edits_are_reported_and_keep_local_data() {
    let directory = tempfile::tempdir().unwrap();
    let transport: Arc<dyn RevisionStore> = Arc::new(LocalDirectoryStore::new(directory.path()));
    let passphrase = passphrase();
    let first = device(
        transport.clone(),
        Arc::new(InMemoryJournal::default()),
        "1111111111111111",
        passphrase.clone(),
    );
    let second = device(
        transport.clone(),
        Arc::new(InMemoryJournal::default()),
        "2222222222222222",
        passphrase,
    );
    first
        .store
        .save_connection(request(), profile(1, "Base"))
        .await
        .unwrap();
    first.engine.sync(request()).await.unwrap();
    second.engine.sync(request()).await.unwrap();

    first
        .store
        .save_connection(request(), profile(1, "First wins"))
        .await
        .unwrap();
    first.engine.sync(request()).await.unwrap();
    second
        .store
        .save_connection(request(), profile(1, "Second wins"))
        .await
        .unwrap();
    let outcome = second.engine.sync(request()).await.unwrap();
    assert_eq!(outcome.action, SyncAction::Published);
    assert_eq!(outcome.conflicts.len(), 1);
    assert_eq!(outcome.conflicts[0].section, "connections");
    assert_eq!(
        second.store.list_connections(request()).await.unwrap()[0].name(),
        "Second wins"
    );

    first.engine.sync(request()).await.unwrap();
    assert_eq!(
        first.store.list_connections(request()).await.unwrap()[0].name(),
        "Second wins"
    );
    assert_eq!(transport.list(request()).await.unwrap().len(), 3);
}

#[test]
fn smb_is_reported_unavailable_until_its_dependency_is_released() {
    let support = transport_support();
    let smb = support
        .iter()
        .find(|entry| entry.kind == SyncTransportKind::Smb)
        .unwrap();
    assert!(!smb.available);
    assert!(smb.reason.unwrap().contains("#63"));
    assert!(
        support
            .iter()
            .filter(|entry| entry.kind != SyncTransportKind::Smb)
            .all(|entry| entry.available)
    );
}

#[tokio::test]
async fn git_transport_commits_and_reads_revisions() {
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("git is unavailable; skipping the local Git fixture");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let bare = directory.path().join("remote.git");
    let work = directory.path().join("work");
    git(directory.path(), &["init", "--bare", "remote.git"]);
    git(
        directory.path(),
        &["clone", "--quiet", "remote.git", "work"],
    );
    git(&work, &["branch", "-M", "main"]);
    std::fs::write(work.join("README.md"), b"fixture").unwrap();
    git(&work, &["add", "README.md"]);
    git(
        &work,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ],
    );
    git(&work, &["push", "--quiet", "origin", "main"]);

    let store = termera_sync::GitRevisionStore::new(
        &work,
        "termera-sync",
        "origin",
        "main",
        tokio_util::sync::CancellationToken::new(),
    )
    .unwrap();
    let device = DeviceId::from_hex("3333333333333333").unwrap();
    let revision = RevisionId::new(1, device).unwrap();
    store
        .create(request(), revision, b"first".to_vec())
        .await
        .unwrap();
    assert_eq!(store.list(request()).await.unwrap(), vec![revision]);
    assert_eq!(
        store.read(request(), &revision).await.unwrap(),
        b"first".to_vec()
    );
    let second = RevisionId::new(2, device).unwrap();
    store
        .create(request(), second, b"second".to_vec())
        .await
        .unwrap();
    assert_eq!(store.list(request()).await.unwrap(), vec![revision, second]);
    let bare_path = bare.join("refs/heads/main");
    assert!(bare_path.exists());
}

fn git(cwd: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}
