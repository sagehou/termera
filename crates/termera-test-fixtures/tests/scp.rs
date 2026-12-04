// SPDX-License-Identifier: GPL-3.0-only

//! Exercise the legacy OpenSSH scp process behind a loopback SSH fixture.

#![cfg(target_os = "linux")]

#[path = "scp/server.rs"]
mod server;

use std::{
    ffi::OsString,
    fs,
    num::{NonZeroU16, NonZeroU32},
    os::unix::{
        ffi::OsStringExt,
        fs::{PermissionsExt, symlink},
    },
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use russh::keys::{Algorithm, PrivateKey, ssh_key::LineEnding};
use termera_domain::{
    CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error, HostKeyStore,
    Owner, RequestContext, SecretRef, SshEndpoint, TenantId, UserId,
    files::{FileName, FilePath, FileReader, MAX_READ_BYTES},
};
use termera_files::LocalFiles;
use termera_protocols::ssh::{Authentication, ScpFiles, SshOptions, SshProvider};
use termera_security::{SecretBytes, SecretStore};
use termera_storage::SqliteStore;
use tokio::{
    runtime::Handle,
    sync::watch,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(user: u128) -> RequestContext<'static> {
    RequestContext::new(
        owner(user),
        Instant::now() + Duration::from_secs(30),
        &|| false,
    )
}

fn name(value: impl Into<OsString>) -> FileName {
    FileName::new(value).unwrap()
}

fn path(value: &str) -> FilePath {
    FilePath::default().join(name(value))
}

fn key_ref() -> SecretRef {
    SecretRef::new(1).unwrap()
}

struct TestKey(SecretBytes);

impl SecretStore for TestKey {
    fn read(&self, scope: Owner, id: SecretRef) -> Result<SecretBytes, Error> {
        if scope != owner(1) || id != key_ref() {
            return Err(Error::NotFound);
        }
        SecretBytes::new(self.0.as_bytes().to_vec())
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

async fn setup(root: &Path, stop: &CancellationToken) -> (server::Server, ScpFiles) {
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let server = server::Server::start(root, key.public_key().clone()).await;
    let host = server.address.ip().to_string();
    let port = NonZeroU16::new(server.address.port()).unwrap();
    let endpoint = SshEndpoint::new(&host, port).unwrap();
    let store = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
    store
        .set_trusted_host_key(request(1), &endpoint, None, Some(server.pin))
        .await
        .unwrap();
    let encoded = key.to_openssh(LineEnding::LF).unwrap();
    let secret = SecretBytes::new(encoded.as_bytes().to_vec()).unwrap();
    let profile = ConnectionProfile::new(
        ConnectionId::new(1).unwrap(),
        "OpenSSH SCP fixture".into(),
        ConnectionTarget::Ssh {
            host,
            port,
            username: Some(server::USER.into()),
        },
        Some(key_ref()),
    )
    .unwrap();
    let provider = ScpFiles::new(
        SshProvider::new(store, Arc::new(TestKey(secret))),
        owner(1),
        profile,
        SshOptions {
            auth: Authentication::Key { passphrase: None },
            ..Default::default()
        },
        stop,
    )
    .unwrap();
    (server, provider)
}

#[tokio::test]
#[ignore = "requires OpenSSH scp on Linux"]
async fn transfers_through_openssh_and_the_local_file_provider() {
    let remote = tempfile::tempdir().unwrap();
    let local_root = tempfile::tempdir().unwrap();
    let stop = CancellationToken::new();
    let (_server, scp) = setup(remote.path(), &stop).await;
    let local = LocalFiles::open(local_root.path(), owner(1), Handle::current()).unwrap();

    let folder = "folder with 'quotes'";
    fs::create_dir(remote.path().join(folder)).unwrap();
    fs::create_dir(local_root.path().join(folder)).unwrap();
    let binary_name = name(OsString::from_vec(b"binary-\xff".to_vec()));
    let large: Vec<u8> = (0..2 * MAX_READ_BYTES + 17)
        .map(|index| (index % 251) as u8)
        .collect();
    for (name, bytes) in [
        (name("empty"), Vec::new()),
        (name("name with 'quotes' and $(literal)"), large),
        (binary_name, b"raw filename".to_vec()),
    ] {
        let local_source = FilePath::default().join(name.clone());
        let remote_path = path(folder).join(name.clone());
        let destination = remote.path().join(folder).join(name.as_os_str());
        fs::write(local_root.path().join(name.as_os_str()), &bytes).unwrap();
        let mut source = local.open_read(request(1), &local_source).await.unwrap();
        let (progress, copied) = watch::channel(0);
        assert_eq!(
            scp.upload_new_file(request(1), &remote_path, &mut source, &stop, progress)
                .await,
            Ok(bytes.len() as u64)
        );
        assert_eq!(*copied.borrow(), bytes.len() as u64);
        assert_eq!(fs::read(&destination).unwrap(), bytes);
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let local_destination = path(folder).join(name.clone());
        let mut source = scp.open_read(request(1), &remote_path).await.unwrap();
        assert_eq!(source.size(), Some(bytes.len() as u64));
        assert_eq!(
            source.read_range(request(1), 1, NonZeroU32::MIN).await,
            Err(Error::Unsupported)
        );
        let (progress, copied) = watch::channel(0);
        assert_eq!(
            local
                .receive_new_file(request(1), &local_destination, &mut source, &stop, progress)
                .await,
            Ok(bytes.len() as u64)
        );
        assert_eq!(*copied.borrow(), bytes.len() as u64);
        assert_eq!(
            fs::read(local_root.path().join(folder).join(name.as_os_str())).unwrap(),
            bytes
        );
    }
    assert!(staging_is_empty(&remote.path().join(folder)));
    assert_eq!(
        scp.open_read(request(2), &path(folder)).await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        scp.open_read(request(1), &path("missing")).await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        scp.open_read(request(1), &path(folder)).await.err(),
        Some(Error::Unsupported)
    );
}

struct Source<F> {
    size: u64,
    read: F,
}

impl<F> FileReader for Source<F>
where
    F: FnMut(u64) -> Result<Vec<u8>, Error> + Send,
{
    fn size(&self) -> Option<u64> {
        Some(self.size)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        offset: u64,
        _: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(std::future::ready((self.read)(offset)))
    }
}

#[tokio::test]
#[ignore = "requires OpenSSH scp on Linux"]
async fn upload_conflicts_and_interruptions_leave_no_published_partial() {
    let remote = tempfile::tempdir().unwrap();
    let root = remote.path();
    let stop = CancellationToken::new();
    let (_server, scp) = setup(root, &stop).await;

    fs::write(root.join("occupied"), b"original").unwrap();
    fs::create_dir(root.join("directory")).unwrap();
    symlink("occupied", root.join("link")).unwrap();
    symlink("missing-target", root.join("dangling")).unwrap();
    for destination in ["occupied", "directory", "link", "dangling"] {
        let mut source = Source {
            size: 1,
            read: |_| panic!("occupied name accepted"),
        };
        assert_eq!(
            scp.upload_new_file(
                request(1),
                &path(destination),
                &mut source,
                &stop,
                watch::channel(0).0
            )
            .await,
            Err(Error::Conflict)
        );
    }
    assert_eq!(fs::read(root.join("occupied")).unwrap(), b"original");
    assert!(root.join("directory").read_dir().unwrap().next().is_none());
    assert!(!root.join("missing-target").exists());

    let racing = root.join("race");
    let mut source = Source {
        size: 1,
        read: |_| {
            fs::create_dir(&racing).unwrap();
            Ok(vec![b'x'])
        },
    };
    assert_eq!(
        scp.upload_new_file(
            request(1),
            &path("race"),
            &mut source,
            &stop,
            watch::channel(0).0
        )
        .await,
        Err(Error::Conflict)
    );
    assert!(racing.read_dir().unwrap().next().is_none());

    let mut source = Source {
        size: u64::from(MAX_READ_BYTES) + 1,
        read: |offset| {
            Ok(if offset == 0 {
                vec![7; MAX_READ_BYTES as usize]
            } else {
                Vec::new()
            })
        },
    };
    assert_eq!(
        scp.upload_new_file(
            request(1),
            &path("short"),
            &mut source,
            &stop,
            watch::channel(0).0
        )
        .await,
        Err(Error::Unavailable)
    );

    let cancel = CancellationToken::new();
    let mut source = Source {
        size: u64::from(MAX_READ_BYTES) + 1,
        read: |offset| {
            if offset == 0 {
                Ok(vec![7; MAX_READ_BYTES as usize])
            } else {
                cancel.cancel();
                Err(Error::Cancelled)
            }
        },
    };
    assert_eq!(
        scp.upload_new_file(
            request(1),
            &path("cancelled"),
            &mut source,
            &cancel,
            watch::channel(0).0
        )
        .await,
        Err(Error::Cancelled)
    );
    assert!(!root.join("short").exists());
    assert!(!root.join("cancelled").exists());
    timeout(Duration::from_secs(5), async {
        while !staging_is_empty(root) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("OpenSSH shell removed staged files");

    let mut download = scp.open_read(request(1), &path("occupied")).await.unwrap();
    stop.cancel();
    assert_eq!(
        download.read_range(request(1), 0, NonZeroU32::MIN).await,
        Err(Error::Cancelled)
    );
}

fn staging_is_empty(root: &Path) -> bool {
    fs::read_dir(root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".termera-scp.")
    })
}
