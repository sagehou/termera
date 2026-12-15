// SPDX-License-Identifier: GPL-3.0-only

#[allow(dead_code)]
#[path = "ssh/server.rs"]
mod server;

#[path = "ssh/password.rs"]
mod password;

use std::{
    net::SocketAddr,
    num::{NonZeroU16, NonZeroU32},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use russh::keys::ssh_key::LineEnding;
use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error,
    HostKeyStore, Owner, RequestContext, SecretRef, SessionProvider, SessionState, SshEndpoint,
    SshFingerprint, TenantId, UserId,
    files::{FileKind, FileName, FilePath, FileProvider, FileReader},
};
use termera_protocols::ssh::{
    Authentication, Challenge, ChallengeResponder, JumpHost, SftpFiles, SshOptions, SshProvider,
    TunnelMode, format_fingerprint, inspect_host_key, parse_fingerprint,
};
use termera_security::{SecretBytes, SecretStore};
use termera_session::{SessionManager, SessionPolicy, StateStream};
use termera_storage::SqliteStore;
#[cfg(target_os = "linux")]
use termera_sync::{DeviceId, RevisionId, RevisionStore, SftpRevisionStore};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Handle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use server::{CHALLENGE, PASSWORD, SFTP_FILE_SIZE, Server, USER, key, sftp_file_range};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);
const PAYLOAD: &[u8] = b"fixture payload";
const WRONG_PASSWORD: &str = "incorrect-fixture-password";

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + TEST_TIMEOUT, &|| false)
}

fn secret_id(id: u128) -> SecretRef {
    SecretRef::new(id).unwrap()
}

fn endpoint(address: SocketAddr) -> SshEndpoint {
    SshEndpoint::new(
        &address.ip().to_string(),
        NonZeroU16::new(address.port()).unwrap(),
    )
    .unwrap()
}

fn profile(address: SocketAddr, reference: Option<SecretRef>) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(u128::from(address.port())).unwrap(),
        "Disposable SSH".to_owned(),
        ConnectionTarget::Ssh {
            host: address.ip().to_string(),
            port: NonZeroU16::new(address.port()).unwrap(),
            username: Some(USER.to_owned()),
        },
        reference,
    )
    .unwrap()
}

#[derive(Default)]
struct Vault {
    entries: Mutex<Vec<(Owner, SecretRef, SecretBytes)>>,
}

impl SecretStore for Vault {
    fn read(&self, owner: Owner, id: SecretRef) -> Result<SecretBytes, Error> {
        let entries = self.entries.lock().unwrap();
        let (_, _, value) = entries
            .iter()
            .find(|entry| (entry.0, entry.1) == (owner, id))
            .ok_or(Error::NotFound)?;
        SecretBytes::new(value.as_bytes().to_vec())
    }

    fn write(&self, owner: Owner, id: SecretRef, secret: &SecretBytes) -> Result<(), Error> {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|entry| (entry.0, entry.1) != (owner, id));
        entries.push((owner, id, SecretBytes::new(secret.as_bytes().to_vec())?));
        Ok(())
    }

    fn delete(&self, owner: Owner, id: SecretRef) -> Result<(), Error> {
        self.entries
            .lock()
            .unwrap()
            .retain(|entry| (entry.0, entry.1) != (owner, id));
        Ok(())
    }
}

struct Harness {
    trust: Arc<SqliteStore>,
    vault: Arc<Vault>,
    provider: SshProvider,
    stop: CancellationToken,
}

impl Harness {
    fn new() -> Self {
        let trust = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
        let vault = Arc::new(Vault::default());
        let provider = SshProvider::new(trust.clone(), vault.clone());
        Self {
            trust,
            vault,
            provider,
            stop: CancellationToken::new(),
        }
    }

    async fn trust(&self, address: SocketAddr, pin: SshFingerprint) {
        self.trust
            .set_trusted_host_key(request(owner(1)), &endpoint(address), None, Some(pin))
            .await
            .unwrap();
    }

    fn credential(&self, id: u128, value: impl AsRef<[u8]>) -> SecretRef {
        let id = secret_id(id);
        self.vault
            .write(
                owner(1),
                id,
                &SecretBytes::new(value.as_ref().to_vec()).unwrap(),
            )
            .unwrap();
        id
    }
}

async fn expect_echo(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) {
    timeout(TEST_TIMEOUT, async {
        stream.write_all(PAYLOAD).await.unwrap();
        let mut received = [0; PAYLOAD.len()];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, PAYLOAD);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sftp_pages_and_ranges_use_the_owned_host_key_and_password() {
    let server = Server::start_with_sftp().await;
    let harness = Harness::new();
    let secret = harness.credential(1, PASSWORD);
    let provider = SftpFiles::new(
        harness.provider.clone(),
        owner(1),
        profile(server.address, Some(secret)),
        SshOptions::default(),
        &harness.stop,
    )
    .unwrap();
    let root = FilePath::default();
    assert!(matches!(
        provider.open_directory(request(owner(2)), &root).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        provider.open_directory(request(owner(1)), &root).await,
        Err(Error::SshHostUnknown)
    ));
    harness.trust(server.address, server.pin).await;

    let mut directory = provider
        .open_directory(request(owner(1)), &root)
        .await
        .unwrap();
    let checks = AtomicUsize::new(0);
    let cancelled = || checks.fetch_add(1, Ordering::Relaxed) != 0;
    let cancelled_wait = RequestContext::new(owner(1), Instant::now() + TEST_TIMEOUT, &cancelled);
    assert_eq!(
        directory.next_page(cancelled_wait).await,
        Err(Error::Cancelled)
    );
    let first = directory.next_page(request(owner(1))).await.unwrap();
    assert_eq!(first.entries.len(), 128);
    assert!(first.has_more);
    assert!(
        first
            .entries
            .iter()
            .all(|entry| entry.kind == FileKind::File)
    );
    assert_eq!(
        directory.next_page(request(owner(2))).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        directory
            .next_page(request(owner(1)))
            .await
            .unwrap()
            .entries
            .len(),
        22
    );
    assert!(
        !directory
            .next_page(request(owner(1)))
            .await
            .unwrap()
            .has_more
    );
    assert!(
        !directory
            .next_page(request(owner(1)))
            .await
            .unwrap()
            .has_more
    );

    let path = root.join(FileName::new("entry-0").unwrap());
    let limit = NonZeroU32::new(6).unwrap();
    let mut file = provider.open_read(request(owner(1)), &path).await.unwrap();
    assert_eq!(file.size(), Some(SFTP_FILE_SIZE as u64));
    assert!(!file.supports_atomic_replace());
    assert_eq!(
        file.read_range(request(owner(1)), 0, limit).await.unwrap(),
        sftp_file_range(0, 6)
    );
    assert_eq!(
        file.read_range(request(owner(1)), 6, limit).await.unwrap(),
        sftp_file_range(6, 6)
    );
    assert!(
        file.read_range(request(owner(1)), SFTP_FILE_SIZE as u64, limit)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 2);
    // The fixture advertises no POSIX rename extension, so a guarded save must
    // fail before it touches the remote entry.
    let expected = sftp_file_range(0, 6);
    assert_eq!(
        provider
            .replace_small_file(
                request(owner(1)),
                &path,
                &expected,
                b"replacement",
                &harness.stop,
            )
            .await,
        Err(Error::Unsupported)
    );
    // This fixture negotiates neither the hard-link nor the fsync extension, so
    // publishing a new upload through the current reader must stay unsupported
    // and must not touch the remote directory.
    let (progress, uploaded) = tokio::sync::watch::channel(0);
    assert_eq!(
        provider
            .upload_new_file(
                request(owner(1)),
                &root.join(FileName::new("uploaded").unwrap()),
                &mut file,
                &harness.stop,
                progress,
            )
            .await,
        Err(Error::Unsupported)
    );
    assert_eq!(*uploaded.borrow(), 0);
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let destination = tempfile::tempdir().unwrap();
        let local =
            termera_files::LocalFiles::open(destination.path(), owner(1), Handle::current())
                .unwrap();
        let (progress, copied) = tokio::sync::watch::channel(0);
        assert_eq!(
            local
                .receive_new_file(request(owner(1)), &path, &mut file, &harness.stop, progress)
                .await,
            Ok(SFTP_FILE_SIZE as u64)
        );
        assert_eq!(*copied.borrow(), SFTP_FILE_SIZE as u64);
        assert_eq!(
            std::fs::read(destination.path().join("entry-0")).unwrap(),
            sftp_file_range(0, SFTP_FILE_SIZE)
        );
    }
    harness.stop.cancel();
    assert_eq!(
        file.read_range(request(owner(1)), 0, limit).await,
        Err(Error::Cancelled)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires the OpenSSH sftp-server executable"]
async fn interoperates_with_openssh_sftp_server() {
    use std::{
        fs,
        os::unix::{
            ffi::OsStringExt,
            fs::{MetadataExt, PermissionsExt},
        },
        path::PathBuf,
    };

    fn staging(directory: &std::path::Path) -> Vec<String> {
        let mut names = fs::read_dir(directory)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(".termera-upload-"))
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    let program = std::env::var_os("TERMERA_OPENSSH_SFTP_SERVER").map_or_else(
        || PathBuf::from("/usr/lib/openssh/sftp-server"),
        PathBuf::from,
    );
    let remote = tempfile::tempdir().unwrap();
    let name = std::ffi::OsString::from_vec(vec![b'f', 0xff]);
    let bytes = b"OpenSSH binary filename fixture";
    fs::write(remote.path().join(&name), bytes).unwrap();
    let server = Server::start_with_openssh(program, remote.path().to_owned()).await;
    let harness = Harness::new();
    harness.trust(server.address, server.pin).await;
    let secret = harness.credential(1, PASSWORD);
    let provider = SftpFiles::new(
        harness.provider.clone(),
        owner(1),
        profile(server.address, Some(secret)),
        SshOptions::default(),
        &harness.stop,
    )
    .unwrap();
    let root = FilePath::default();
    let mut reader = provider
        .open_directory(request(owner(1)), &root)
        .await
        .unwrap();
    let page = reader.next_page(request(owner(1))).await.unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].name.as_os_str(), name);
    let path = root.join(page.entries[0].name.clone());
    let limit = NonZeroU32::new(64).unwrap();
    assert_eq!(
        provider
            .read_range(request(owner(1)), &path, 0, limit)
            .await
            .unwrap(),
        bytes
    );
    assert!(!reader.next_page(request(owner(1))).await.unwrap().has_more);

    let local = tempfile::tempdir().unwrap();
    let source = FilePath::default().join(FileName::new("source").unwrap());
    let destination = FilePath::default().join(FileName::new("uploaded").unwrap());
    let data = sftp_file_range(0, 2 * 1024 * 1024 + 17);
    fs::write(local.path().join("source"), &data).unwrap();
    let local_files =
        termera_files::LocalFiles::open(local.path(), owner(1), Handle::current()).unwrap();
    let mut input = local_files
        .open_read(request(owner(1)), &source)
        .await
        .unwrap();
    let (progress, received) = tokio::sync::watch::channel(0);
    assert_eq!(
        provider
            .upload_new_file(
                request(owner(1)),
                &destination,
                &mut input,
                &harness.stop,
                progress.clone()
            )
            .await,
        Ok(data.len() as u64)
    );
    let uploaded = remote.path().join("uploaded");
    assert_eq!(*received.borrow(), data.len() as u64);
    assert_eq!(fs::read(&uploaded).unwrap(), data);
    assert_eq!(
        fs::metadata(&uploaded).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        provider
            .upload_new_file(
                request(owner(1)),
                &destination,
                &mut input,
                &harness.stop,
                progress
            )
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(fs::read(uploaded).unwrap(), data);

    enum UploadInterruption {
        Cancel(CancellationToken),
        EndOfFile,
        Stall,
    }

    struct PartialSource(UploadInterruption);

    impl FileReader for PartialSource {
        fn size(&self) -> Option<u64> {
            Some(96 * 1024)
        }

        fn read_range<'a>(
            &'a mut self,
            _: RequestContext<'a>,
            offset: u64,
            limit: NonZeroU32,
        ) -> CapabilityFuture<'a, Vec<u8>> {
            Box::pin(async move {
                if offset == 0 {
                    return Ok(vec![7; limit.get() as usize]);
                }
                match &self.0 {
                    UploadInterruption::Cancel(cancel) => {
                        cancel.cancel();
                        Err(Error::Cancelled)
                    }
                    UploadInterruption::EndOfFile => Ok(Vec::new()),
                    UploadInterruption::Stall => std::future::pending().await,
                }
            })
        }
    }

    let cancel = CancellationToken::new();
    let mut input = PartialSource(UploadInterruption::Cancel(cancel.clone()));
    let target = FilePath::default().join(FileName::new("cancelled").unwrap());
    let (progress, received) = tokio::sync::watch::channel(0);
    assert_eq!(
        provider
            .upload_new_file(request(owner(1)), &target, &mut input, &cancel, progress)
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(*received.borrow(), 32 * 1024);
    assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 2);

    let mut short = PartialSource(UploadInterruption::EndOfFile);
    let truncated = FilePath::default().join(FileName::new("truncated").unwrap());
    let (progress, received) = tokio::sync::watch::channel(0);
    assert_eq!(
        provider
            .upload_new_file(
                request(owner(1)),
                &truncated,
                &mut short,
                &harness.stop,
                progress
            )
            .await,
        Err(Error::Unavailable)
    );
    // The first chunk reached the server before the source ended early; the
    // destination never appeared and no staging entry survived the attempt.
    assert_eq!(*received.borrow(), 32 * 1024);
    assert!(!remote.path().join("truncated").exists());
    let mut names: Vec<std::ffi::OsString> = fs::read_dir(remote.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, vec![name.clone(), "uploaded".into()]);

    let mut stalled = PartialSource(UploadInterruption::Stall);
    let abandoned = root.join(FileName::new("abandoned").unwrap());
    let (progress, mut received) = tokio::sync::watch::channel(0);
    let mut upload = Box::pin(provider.upload_new_file(
        request(owner(1)),
        &abandoned,
        &mut stalled,
        &harness.stop,
        progress,
    ));
    tokio::select! {
        result = &mut upload => panic!("upload ended before abandonment: {result:?}"),
        ready = timeout(TEST_TIMEOUT, received.changed()) => ready.unwrap().unwrap(),
    }
    assert_eq!(*received.borrow_and_update(), 32 * 1024);
    assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 3);
    drop(upload);
    timeout(TEST_TIMEOUT, async {
        while fs::read_dir(remote.path()).unwrap().count() != 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!remote.path().join("abandoned").exists());

    let directory = root.join(FileName::new("archive").unwrap());
    provider
        .create_directory(request(owner(1)), &directory)
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(remote.path().join("archive"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        provider
            .rename_new(request(owner(1)), &destination, &path)
            .await,
        Err(Error::Conflict)
    );
    let moved = directory.join(FileName::new("saved").unwrap());
    provider
        .rename_new(request(owner(1)), &destination, &moved)
        .await
        .unwrap();
    assert!(!remote.path().join("uploaded").exists());
    assert_eq!(fs::read(remote.path().join("archive/saved")).unwrap(), data);
    assert!(
        provider
            .remove_directory(request(owner(1)), &directory)
            .await
            .is_err()
    );
    provider
        .remove_file(request(owner(1)), &moved)
        .await
        .unwrap();
    provider
        .remove_directory(request(owner(1)), &directory)
        .await
        .unwrap();
    assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 1);

    // A same-name save publishes a complete draft over the original while the
    // staged copy keeps the original permissions and ownership. A stale
    // snapshot or a symlink is rejected without changing the destination.
    let original = remote.path().join(&name);
    fs::set_permissions(&original, fs::Permissions::from_mode(0o640)).unwrap();
    let before = fs::metadata(&original).unwrap();
    let identity = (before.uid(), before.gid());
    assert_eq!(before.permissions().mode() & 0o777, 0o640);
    let replacement = (0..40 * 1024 + 7)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    provider
        .replace_small_file(request(owner(1)), &path, bytes, &replacement, &harness.stop)
        .await
        .unwrap();
    let after = fs::metadata(&original).unwrap();
    assert_eq!(fs::read(&original).unwrap(), replacement);
    assert_eq!(after.permissions().mode() & 0o777, 0o640);
    assert_eq!((after.uid(), after.gid()), identity);
    assert!(staging(remote.path()).is_empty());

    let mut stale = replacement.clone();
    stale[0] ^= 0xff;
    assert_eq!(
        provider
            .replace_small_file(
                request(owner(1)),
                &path,
                &stale,
                b"stale replacement must not publish",
                &harness.stop,
            )
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(fs::read(&original).unwrap(), replacement);
    assert!(staging(remote.path()).is_empty());

    let link = remote.path().join("symlink");
    std::os::unix::fs::symlink(&original, &link).unwrap();
    let link_path = root.join(FileName::new("symlink").unwrap());
    assert_eq!(
        provider
            .replace_small_file(
                request(owner(1)),
                &link_path,
                &replacement,
                b"symlink replacement must not publish",
                &harness.stop,
            )
            .await,
        Err(Error::Conflict)
    );
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&original).unwrap(), replacement);
    fs::remove_file(&link).unwrap();
    assert!(staging(remote.path()).is_empty());
    assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 1);

    let resumed = Arc::new(
        SftpFiles::new(
            harness.provider.clone(),
            owner(1),
            profile(server.address, Some(secret)),
            SshOptions::default(),
            &harness.stop,
        )
        .unwrap(),
    );
    exercise_resumable_openssh_transfers(
        resumed,
        remote.path(),
        server.authenticated_passwords.as_ref(),
        &harness.stop,
    )
    .await;

    // The sync adapter publishes revision files through the same create-only
    // SFTP upload path used by the file workspace.
    let sync_provider = SftpFiles::new(
        harness.provider.clone(),
        owner(1),
        profile(server.address, Some(secret)),
        SshOptions::default(),
        &harness.stop,
    )
    .unwrap();
    let sync = SftpRevisionStore::new(sync_provider, FilePath::default(), harness.stop.clone());
    let revision = RevisionId::new(1, DeviceId::from_hex("4444444444444444").unwrap()).unwrap();
    sync.create(request(owner(1)), revision, b"sync revision".to_vec())
        .await
        .unwrap();
    assert_eq!(sync.list(request(owner(1))).await.unwrap(), vec![revision]);
    assert_eq!(
        sync.read(request(owner(1)), &revision).await.unwrap(),
        b"sync revision".to_vec()
    );

    async fn exercise_resumable_openssh_transfers(
        sftp: Arc<SftpFiles>,
        remote: &std::path::Path,
        authenticated_passwords: &AtomicUsize,
        stop: &CancellationToken,
    ) {
        use std::{fs, os::unix::fs::PermissionsExt};

        fn staging(directory: &std::path::Path, prefix: &str) -> Vec<String> {
            let mut names = std::fs::read_dir(directory)
                .unwrap()
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter(|name| name.starts_with(prefix))
                .collect::<Vec<_>>();
            names.sort();
            names
        }

        struct Interrupted<R> {
            inner: R,
            cancel: CancellationToken,
            reads: usize,
        }

        impl<R: FileReader> FileReader for Interrupted<R> {
            fn size(&self) -> Option<u64> {
                self.inner.size()
            }

            fn read_range<'a>(
                &'a mut self,
                request: RequestContext<'a>,
                offset: u64,
                limit: NonZeroU32,
            ) -> CapabilityFuture<'a, Vec<u8>> {
                if self.reads > 0 {
                    self.cancel.cancel();
                    return Box::pin(async { Err(Error::Cancelled) });
                }
                self.reads += 1;
                self.inner.read_range(request, offset, limit)
            }
        }

        let destination = FilePath::default().join(FileName::new("resumed").unwrap());
        let expected = vec![7_u8; 96 * 1024];
        let size = expected.len() as u64;
        let failure = CancellationToken::new();
        let mut source = PartialSource(UploadInterruption::Cancel(failure.clone()));
        let (progress, received) = tokio::sync::watch::channel(0_u64);
        let mut upload = sftp
            .start_upload(request(owner(1)), &destination, size)
            .unwrap();
        assert_eq!(upload.offset(), 0);
        let connected = authenticated_passwords.load(Ordering::Relaxed);
        assert_eq!(
            upload
                .send(request(owner(1)), &mut source, &failure, progress.clone())
                .await,
            Err(Error::Cancelled)
        );
        assert_eq!(upload.offset(), 32 * 1024);
        assert_eq!(*received.borrow(), 32 * 1024);
        assert!(authenticated_passwords.load(Ordering::Relaxed) > connected);
        assert!(!remote.join("resumed").exists());
        let partial = staging(remote, ".termera-upload-");
        assert_eq!(partial.len(), 1);
        let partial = remote.join(&partial[0]);
        assert_eq!(
            fs::metadata(&partial).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read(&partial).unwrap(), &expected[..32 * 1024]);

        let local = tempfile::tempdir().unwrap();
        let local_source = FilePath::default().join(FileName::new("source").unwrap());
        fs::write(local.path().join("source"), &expected).unwrap();
        let files =
            termera_files::LocalFiles::open(local.path(), owner(1), Handle::current()).unwrap();
        let mut source = files
            .open_read(request(owner(1)), &local_source)
            .await
            .unwrap();
        let connected = authenticated_passwords.load(Ordering::Relaxed);
        assert_eq!(
            upload
                .send(request(owner(1)), &mut source, stop, progress)
                .await,
            Ok(size)
        );
        assert!(authenticated_passwords.load(Ordering::Relaxed) > connected);
        assert_eq!(*received.borrow(), size);
        assert_eq!(fs::read(remote.join("resumed")).unwrap(), expected);
        assert_eq!(
            fs::metadata(remote.join("resumed"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(staging(remote, ".termera-upload-").is_empty());

        let download = tempfile::tempdir().unwrap();
        let local_target = FilePath::default().join(FileName::new("downloaded").unwrap());
        let files =
            termera_files::LocalFiles::open(download.path(), owner(1), Handle::current()).unwrap();
        let mut transfer = files
            .start_transfer(request(owner(1)), &local_target, size)
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let mut interrupted = Interrupted {
            inner: sftp
                .open_read(request(owner(1)), &destination)
                .await
                .unwrap(),
            cancel: cancel.clone(),
            reads: 0,
        };
        let (progress, received) = tokio::sync::watch::channel(0_u64);
        assert_eq!(
            transfer
                .receive(
                    request(owner(1)),
                    &mut interrupted,
                    &cancel,
                    progress.clone()
                )
                .await,
            Err(Error::Cancelled)
        );
        let staged = *received.borrow();
        assert!(staged > 0);
        assert_eq!(transfer.offset(), staged);
        assert!(!download.path().join("downloaded").exists());
        assert_eq!(staging(download.path(), ".termera-copy-").len(), 1);

        let connected = authenticated_passwords.load(Ordering::Relaxed);
        let mut source = sftp
            .open_read(request(owner(1)), &destination)
            .await
            .unwrap();
        assert!(authenticated_passwords.load(Ordering::Relaxed) > connected);
        assert_eq!(
            transfer
                .receive(request(owner(1)), &mut source, stop, progress)
                .await,
            Ok(size)
        );
        assert_eq!(*received.borrow(), size);
        assert_eq!(
            fs::read(download.path().join("downloaded")).unwrap(),
            expected
        );
        assert!(staging(download.path(), ".termera-copy-").is_empty());
    }
}

#[tokio::test]
async fn unknown_and_changed_host_keys_stop_before_credentials() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    let options = SshOptions::default();
    let id = h.credential(1, PASSWORD);
    let profile = profile(server.address, Some(id));
    let host = endpoint(server.address);
    let wrong = [5; 32];
    let connect = || h.provider.connect(owner(1), &profile, &options, &h.stop);
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
    let observed = inspect_host_key(&host, &h.stop).await.unwrap();
    assert_eq!(observed, server.pin);
    assert_eq!(
        parse_fingerprint(&format_fingerprint(observed)),
        Ok(observed)
    );
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
    h.trust(server.address, wrong).await;
    assert_eq!(connect().await.err(), Some(Error::SshHostKeyChanged));
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 0);
    assert_eq!(
        h.trust
            .trusted_host_key(request(owner(2)), &host)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        h.trust
            .set_trusted_host_key(request(owner(1)), &host, None, Some(server.pin))
            .await,
        Err(Error::Conflict)
    );
    h.trust
        .set_trusted_host_key(request(owner(1)), &host, Some(wrong), Some(server.pin))
        .await
        .unwrap();
    let mut shell = connect().await.unwrap().open_shell(&h.stop).await.unwrap();
    expect_echo(&mut shell).await;
    h.trust
        .set_trusted_host_key(request(owner(1)), &host, Some(server.pin), None)
        .await
        .unwrap();
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
}

#[tokio::test]
async fn rejected_password_and_encrypted_private_key_use_vault_references() {
    let key = key();
    let server = Server::start(Some(key.public_key().clone()), None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let password = profile(server.address, Some(h.credential(1, WRONG_PASSWORD)));
    let verdict = h
        .provider
        .connect(owner(1), &password, &SshOptions::default(), &h.stop)
        .await;
    assert_eq!(verdict.err(), Some(Error::AuthenticationFailed));
    let passphrase = "disposable-key-passphrase";
    let encrypted_key = key
        .encrypt(&mut rand::rng(), passphrase)
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    let profile = profile(
        server.address,
        Some(h.credential(2, encrypted_key.as_bytes())),
    );
    let auth = Authentication::Key {
        passphrase: Some(h.credential(3, passphrase)),
    };
    let options = SshOptions {
        auth,
        ..Default::default()
    };
    let connection = h
        .provider
        .connect(owner(1), &profile, &options, &h.stop)
        .await
        .unwrap();
    let mut sftp_transport = connection.open_sftp(&h.stop).await.unwrap();
    expect_echo(&mut sftp_transport).await;
    let wrong = SshOptions {
        auth: Authentication::Key {
            passphrase: Some(secret_id(1)),
        },
        ..Default::default()
    };
    let denied = h
        .provider
        .connect(owner(1), &profile, &wrong, &h.stop)
        .await;
    assert_eq!(denied.err(), Some(Error::AuthenticationFailed));
}

#[tokio::test]
async fn authentication_and_channel_payloads_stay_out_of_debug_logs() {
    use std::sync::atomic::AtomicBool;

    struct Logs(AtomicBool);
    impl log::Log for Logs {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            let message = record.args().to_string();
            if [
                PASSWORD,
                WRONG_PASSWORD,
                CHALLENGE,
                "BEGIN OPENSSH PRIVATE KEY",
                "fixture payload",
            ]
            .iter()
            .any(|value| message.contains(value))
            {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        fn flush(&self) {}
    }
    static LOGS: Logs = Logs(AtomicBool::new(false));
    log::set_logger(&LOGS).unwrap();
    log::set_max_level(log::LevelFilter::Debug);

    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let password = h.credential(1, PASSWORD);
    let profile = profile(server.address, Some(password));
    let mut shell = h
        .provider
        .connect(owner(1), &profile, &SshOptions::default(), &h.stop)
        .await
        .unwrap()
        .open_shell(&h.stop)
        .await
        .unwrap();
    expect_echo(&mut shell).await;
    let options = SshOptions {
        auth: Authentication::KeyboardInteractive(Arc::new(Responder(CHALLENGE))),
        ..Default::default()
    };
    h.provider
        .connect(owner(1), &profile, &options, &h.stop)
        .await
        .unwrap();
    assert!(!LOGS.0.load(Ordering::Relaxed));
}

struct Responder(&'static str);

impl ChallengeResponder for Responder {
    fn respond(
        &self,
        scope: Owner,
        challenge: Challenge,
    ) -> CapabilityFuture<'_, Vec<SecretBytes>> {
        Box::pin(async move {
            assert_eq!(scope, owner(1));
            assert_eq!(challenge.prompts.len(), 1);
            assert_eq!(challenge.prompts[0].label, "Code");
            assert!(!challenge.prompts[0].echo);
            Ok(vec![SecretBytes::new(self.0.as_bytes().to_vec())?])
        })
    }
}

#[tokio::test]
async fn keyboard_interactive_returns_success_and_failure() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, None);
    for (code, expected) in [
        (CHALLENGE, None),
        ("incorrect-fixture-code", Some(Error::AuthenticationFailed)),
    ] {
        let options = SshOptions {
            auth: Authentication::KeyboardInteractive(Arc::new(Responder(code))),
            ..Default::default()
        };
        let outcome = h
            .provider
            .connect(owner(1), &profile, &options, &h.stop)
            .await;
        assert_eq!(outcome.err(), expected);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn openssh_agent_uses_the_selected_session_bound_key() {
    use russh::keys::{HashAlg, agent::client::AgentClient};
    use std::process::{Child, Command, Stdio};
    struct Agent(Child);
    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("agent");
    let _agent = Agent(
        Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut agent = timeout(TEST_TIMEOUT, async {
        loop {
            if let Ok(agent) = AgentClient::connect_uds(&socket).await {
                break agent;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let key = key();
    let public_key = key.public_key().clone();
    agent.add_identity(&key, &[]).await.unwrap();
    let pin = parse_fingerprint(&public_key.fingerprint(HashAlg::Sha256).to_string()).unwrap();
    assert_eq!(pin, server::fingerprint(&public_key));
    let server = Server::start(Some(public_key), None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, None);
    let options = SshOptions {
        auth: Authentication::Agent {
            fingerprint: pin,
            socket: Some(socket),
        },
        ..Default::default()
    };
    let mut shell = h
        .provider
        .connect(owner(1), &profile, &options, &h.stop)
        .await
        .unwrap()
        .open_shell(&h.stop)
        .await
        .unwrap();
    expect_echo(&mut shell).await;
}

#[tokio::test]
async fn authenticated_jump_host_connects_only_to_a_pinned_destination() {
    let target = Server::start(None, None).await;
    let jump = Server::start(None, Some(target.address)).await;
    let h = Harness::new();
    let password = h.credential(1, PASSWORD);
    h.trust(jump.address, jump.pin).await;
    let profile_target = profile(target.address, Some(password));
    let options = SshOptions {
        jumps: vec![JumpHost {
            profile: profile(jump.address, Some(password)),
            auth: Authentication::Password,
        }],
        ..Default::default()
    };
    let connect = || {
        h.provider
            .connect(owner(1), &profile_target, &options, &h.stop)
    };
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
    assert_eq!(jump.authenticated_passwords.load(Ordering::Relaxed), 0);
    h.trust(target.address, target.pin).await;
    let mut shell = connect().await.unwrap().open_shell(&h.stop).await.unwrap();
    expect_echo(&mut shell).await;
    assert_eq!(jump.forwarded_connections.load(Ordering::Relaxed), 1);
    assert_eq!(target.authenticated_passwords.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn local_remote_and_dynamic_tunnels_relay_bytes_and_close_on_request() {
    let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_address = echo.local_addr().unwrap();
    let echo_tasks = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut socket, _) = echo.accept().await.unwrap();
            let mut input = [0; PAYLOAD.len()];
            socket.read_exact(&mut input).await.unwrap();
            socket.write_all(&input).await.unwrap();
        }
    });
    let server = Server::start(None, Some(echo_address)).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, Some(h.credential(1, PASSWORD)));
    let options = SshOptions::default();
    for (mode, dynamic) in [
        (
            TunnelMode::Local {
                port: 0,
                destination: endpoint(echo_address),
            },
            false,
        ),
        (
            TunnelMode::Remote {
                port: 0,
                destination: echo_address,
            },
            false,
        ),
        (TunnelMode::Dynamic { port: 0 }, true),
    ] {
        let tunnel = h
            .provider
            .connect(owner(1), &profile, &options, &h.stop)
            .await
            .unwrap()
            .forward(mode, &h.stop)
            .await
            .unwrap();
        let address = tunnel.address();
        let mut socket = timeout(TEST_TIMEOUT, TcpStream::connect(address))
            .await
            .unwrap()
            .unwrap();
        if dynamic {
            timeout(TEST_TIMEOUT, async {
                socket.write_all(&[5, 1, 0]).await.unwrap();
                let mut method = [0; 2];
                socket.read_exact(&mut method).await.unwrap();
                assert_eq!(method, [5, 0]);
                socket
                    .write_all(b"\x05\x01\x00\x03\x09localhost")
                    .await
                    .unwrap();
                socket.write_u16(echo_address.port()).await.unwrap();
                let mut reply = [0; 10];
                socket.read_exact(&mut reply).await.unwrap();
                assert_eq!(&reply[..4], &[5, 0, 0, 1]);
            })
            .await
            .unwrap();
        }
        expect_echo(&mut socket).await;
        tunnel.close().await.unwrap();
        assert!(TcpStream::connect(address).await.is_err());
    }
    timeout(TEST_TIMEOUT, echo_tasks).await.unwrap().unwrap();
    assert_eq!(server.forwarded_connections.load(Ordering::Relaxed), 2);
}

async fn await_state(
    states: &mut StateStream,
    check: impl Fn(SessionState) -> bool,
) -> SessionState {
    timeout(TEST_TIMEOUT, async {
        if check(states.current().state) {
            return states.current().state;
        }
        loop {
            let state = states.recv().await.unwrap().state;
            if check(state) {
                return state;
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn network_loss_requires_a_fresh_session_without_replaying_input() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, Some(h.credential(1, PASSWORD)));
    let manager = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(h.provider.connector(|_, _| Ok(SshOptions::default()))),
        SessionPolicy {
            retry_delay: Duration::from_millis(10),
            ..Default::default()
        },
    ));
    let app = termera_native::Application::new(h.trust.clone(), manager.clone());
    let profile_id = profile.id();
    app.save_connection(request(owner(1)), profile)
        .await
        .unwrap();
    let first = app
        .open_session(request(owner(1)), profile_id, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut first = manager.subscribe(owner(1), first).unwrap();
    await_state(&mut first.state, |state| state == SessionState::Active).await;
    let old_id = first.state.current().session_id;
    manager.send_input(owner(1), old_id, PAYLOAD).unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, first.output.recv())
            .await
            .unwrap()
            .unwrap()
            .bytes(),
        PAYLOAD
    );
    server.cut_network().await;
    assert_eq!(
        await_state(&mut first.state, |state| matches!(
            state,
            SessionState::Failed(_)
        ))
        .await,
        SessionState::Failed(Error::Unsupported)
    );
    let new_id = app
        .open_session(request(owner(1)), profile_id, Capability::Terminal)
        .await
        .unwrap()
        .id;
    assert_ne!(old_id, new_id);
    let mut second = manager.subscribe(owner(1), new_id).unwrap();
    await_state(&mut second.state, |state| state == SessionState::Active).await;
    manager.send_input(owner(1), new_id, b"fresh").unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, second.output.recv())
            .await
            .unwrap()
            .unwrap()
            .bytes(),
        b"fresh"
    );
    manager.shutdown().await.unwrap();
}

#[cfg(feature = "terminal-runtime")]
#[tokio::test]
async fn ssh_output_keeps_its_terminal_and_style_through_detachment() {
    use termera_terminal::{TerminalInput, TerminalRuntime};

    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let runtime = TerminalRuntime::new().unwrap();
    let ssh = Arc::new(h.provider.connector(|_, _| Ok(SshOptions::default())));
    let manager = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(runtime.connector(ssh)),
        SessionPolicy::default(),
    ));
    let app = termera_native::Application::new(h.trust.clone(), manager.clone());
    let profile = profile(server.address, Some(h.credential(1, PASSWORD)));
    let profile_id = profile.id();
    app.save_connection(request(owner(1)), profile)
        .await
        .unwrap();
    let id = app
        .open_session(request(owner(1)), profile_id, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut state = manager.subscribe(owner(1), id).unwrap().state;
    await_state(&mut state, |state| state == SessionState::Active).await;
    let first_view = runtime.attach(owner(1), id).unwrap();
    drop(first_view);
    manager
        .send_input(owner(1), id, b"\x1b[38;2;7;8;9m")
        .unwrap();
    // Wait for the echoed escape sequence to go through the raw output path.
    let mut output = manager.subscribe(owner(1), id).unwrap().output;
    // The marker also ensures the latest viewport is caused by this connection.
    manager.send_input(owner(1), id, b"|").unwrap();
    timeout(TEST_TIMEOUT, async {
        while !output.recv().await.unwrap().bytes().contains(&b'|') {}
    })
    .await
    .unwrap();
    runtime
        .input(owner(1), id, TerminalInput::Commit("界".into()))
        .await
        .unwrap();
    let mut view = runtime.attach(owner(1), id).unwrap();
    timeout(TEST_TIMEOUT, async {
        loop {
            if let Some(frame) = view.borrow_and_update().as_ref()
                && let Some(glyph) = frame.rows[0].glyphs.iter().find(|glyph| glyph.text == "界")
            {
                assert_eq!((glyph.column, glyph.width, glyph.color), (1, 2, [7, 8, 9]));
                break;
            }
            view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    runtime
        .input(
            owner(1),
            id,
            TerminalInput::Resize {
                columns: 96,
                rows: 32,
            },
        )
        .await
        .unwrap();
    timeout(TEST_TIMEOUT, async {
        let mut seen = Vec::new();
        while !seen.ends_with(b"\r\npty:96,32,864,576\r\n") {
            seen.extend_from_slice(output.recv().await.unwrap().bytes());
            assert!(seen.len() <= 4096);
        }
    })
    .await
    .unwrap();
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 1);
    manager.shutdown().await.unwrap();
    runtime.shutdown().unwrap();
}

#[tokio::test]
async fn cancellation_and_timeout_release_a_socket_during_key_exchange() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let h = Harness::new();
    h.trust(address, [1; 32]).await;
    let profile = profile(address, Some(h.credential(1, PASSWORD)));
    let provider = h.provider.clone();
    let stop = h.stop.clone();
    let first_profile = profile.clone();
    let connecting = tokio::spawn(async move {
        provider
            .connect(owner(1), &first_profile, &SshOptions::default(), &stop)
            .await
            .err()
    });
    let (mut stalled, _) = timeout(TEST_TIMEOUT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    stalled.write_all(b"SSH-2.0-disposable\r\n").await.unwrap();
    let mut prefix = [0; 64];
    timeout(TEST_TIMEOUT, stalled.read_exact(&mut prefix))
        .await
        .unwrap()
        .unwrap();
    h.stop.cancel();
    assert_eq!(connecting.await.unwrap(), Some(Error::Cancelled));
    timeout(TEST_TIMEOUT, stalled.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();

    let manager = SessionManager::new(
        Handle::current(),
        Arc::new(h.provider.connector(|_, _| Ok(SshOptions::default()))),
        SessionPolicy {
            connect_timeout: Duration::from_millis(200),
            max_retries: 0,
            ..Default::default()
        },
    );
    let id = manager
        .start(request(owner(1)), profile, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut states = manager.subscribe(owner(1), id).unwrap().state;
    let (mut stalled, _) = timeout(TEST_TIMEOUT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        await_state(&mut states, |state| matches!(
            state,
            SessionState::Failed(_)
        ))
        .await,
        SessionState::Failed(Error::DeadlineExceeded)
    );
    timeout(TEST_TIMEOUT, stalled.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    manager.shutdown().await.unwrap();
}

#[cfg(feature = "native-terminal")]
#[tokio::test]
async fn native_login_binds_trust_and_credentials_to_one_attempt() {
    use termera_domain::Store;
    use termera_terminal::TerminalRuntime;

    let server = Server::start(None, None).await;
    let h = Harness::new();
    let saved = profile(server.address, None);
    let id = saved.id();
    let user = owner(1);
    h.trust
        .save_connection(request(user), saved.clone())
        .await
        .unwrap();
    let runtime = TerminalRuntime::new().unwrap();
    let default = h.provider.connector(|_, _| Ok(SshOptions::default()));
    let manager = SessionManager::new(
        Handle::current(),
        Arc::new(runtime.connector(Arc::new(default))),
        SessionPolicy::default(),
    );
    let start = |pin, secret: &str| {
        let source = termera_native::ssh_terminal(
            user,
            &saved,
            h.trust.clone(),
            USER,
            secret,
            &format_fingerprint(pin),
        )
        .unwrap();
        manager
            .start_with_connector(
                Arc::new(runtime.connector(source)),
                request(user),
                saved.clone(),
                Capability::Terminal,
            )
            .unwrap()
            .id
    };
    let wrong = start([0; 32], PASSWORD);
    let mut state = manager.subscribe(user, wrong).unwrap().state;
    let failure = await_state(&mut state, |s| matches!(s, SessionState::Failed(_))).await;
    assert_eq!(failure, SessionState::Failed(Error::SshHostKeyChanged));
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 0);

    let active = start(server.pin, PASSWORD);
    let mut state = manager.subscribe(user, active).unwrap().state;
    await_state(&mut state, |s| s == SessionState::Active).await;
    assert!(manager.subscribe(owner(2), active).is_err());
    let rejected = start(server.pin, WRONG_PASSWORD);
    let mut state = manager.subscribe(user, rejected).unwrap().state;
    let failure = await_state(&mut state, |s| matches!(s, SessionState::Failed(_))).await;
    assert_eq!(failure, SessionState::Failed(Error::AuthenticationFailed));
    assert_eq!(h.trust.connection(request(user), id).await.unwrap(), saved);
    h.trust.delete_connection(request(user), id).await.unwrap();
    assert_eq!(
        h.trust.connection(request(user), id).await,
        Err(Error::NotFound)
    );
    let mut output = manager.subscribe(user, active).unwrap().output;
    let marker = format!("live-{}", server.address.port());
    manager.send_input(user, active, marker.as_bytes()).unwrap();
    timeout(TEST_TIMEOUT, async {
        let mut seen = Vec::new();
        while !seen.ends_with(marker.as_bytes()) {
            seen.extend_from_slice(output.recv().await.unwrap().bytes());
        }
    })
    .await
    .unwrap();
    manager.close(user, active).await.unwrap();
    manager.shutdown().await.unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[tokio::test]
async fn interrupted_sftp_transfers_retry_without_overwriting() {
    struct Interrupt<'a>(&'a mut dyn FileReader, CancellationToken);

    impl FileReader for Interrupt<'_> {
        fn size(&self) -> Option<u64> {
            self.0.size()
        }

        fn read_range<'a>(
            &'a mut self,
            request: RequestContext<'a>,
            offset: u64,
            limit: NonZeroU32,
        ) -> CapabilityFuture<'a, Vec<u8>> {
            if offset != 0 {
                self.1.cancel();
                return Box::pin(async { Err(Error::Cancelled) });
            }
            self.0.read_range(request, offset, limit)
        }
    }

    let published = Arc::new(Mutex::new(None));
    let server = Server::start_with_uploads(published.clone()).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let user = owner(1);
    let remote = SftpFiles::new(
        h.provider.clone(),
        user,
        profile(server.address, Some(h.credential(1, PASSWORD))),
        SshOptions::default(),
        &h.stop,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local = termera_files::LocalFiles::open(dir.path(), user, Handle::current()).unwrap();
    let path = |name: &str| FilePath::default().join(FileName::new(name).unwrap());
    let progress = || tokio::sync::watch::channel(0).0;
    let source = path("entry-0");
    let target = path("uploaded");
    let mut file = remote.open_read(request(user), &source).await.unwrap();
    let stop = CancellationToken::new();
    let mut interrupted = Interrupt(&mut file, stop.clone());
    assert_eq!(
        local
            .receive_new_file(request(user), &source, &mut interrupted, &stop, progress())
            .await,
        Err(Error::Cancelled)
    );
    assert!(!dir.path().join("entry-0").exists());
    local
        .receive_new_file(request(user), &source, &mut file, &h.stop, progress())
        .await
        .unwrap();
    let data = std::fs::read(dir.path().join("entry-0")).unwrap();
    assert!(data == sftp_file_range(0, SFTP_FILE_SIZE));

    let mut file = local.open_read(request(user), &source).await.unwrap();
    let stop = CancellationToken::new();
    let mut interrupted = Interrupt(&mut file, stop.clone());
    assert_eq!(
        remote
            .upload_new_file(request(user), &target, &mut interrupted, &stop, progress())
            .await,
        Err(Error::Cancelled)
    );
    assert!(published.lock().unwrap().is_none());
    remote
        .upload_new_file(request(user), &target, &mut file, &h.stop, progress())
        .await
        .unwrap();
    assert_eq!(
        remote
            .upload_new_file(request(user), &target, &mut file, &h.stop, progress())
            .await,
        Err(Error::Conflict)
    );
    assert!(published.lock().unwrap().as_ref() == Some(&data));
}
