// SPDX-License-Identifier: GPL-3.0-only

//! Linux-only interoperability test for WebDAV mutations.
//!
//! The test is ignored by default. Set `TERMERA_WEBDAV_URL` to a collection on a
//! real WebDAV server, then run:
//!
//! ```sh
//! TERMERA_WEBDAV_URL=http://127.0.0.1:8080/ \
//! cargo test --locked -p termera-test-fixtures --test webdav -- --ignored
//! ```
//!
//! `.github/workflows/webdav-mutations.yml` starts a disposable WsgiDAV server
//! on loopback for this test. Only anonymous plain HTTP is exercised; the
//! provider requires HTTPS when credentials are supplied.

#![cfg(target_os = "linux")]

use std::{
    num::NonZeroU32,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext, TenantId, UserId,
    files::{FileName, FilePath, FileProvider, FileReader, MAX_READ_BYTES},
};
use termera_protocols::webdav::WebDavFiles;
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

const TEST_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_BYTES: usize = 2 * 1024 * 1024 + 17;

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

fn path(name: &str) -> FilePath {
    FilePath::default().join(FileName::new(name).unwrap())
}

fn fixture_url() -> String {
    std::env::var("TERMERA_WEBDAV_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .expect("TERMERA_WEBDAV_URL must name a WebDAV collection")
}

fn unique_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "{prefix}-{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

async fn names(files: &WebDavFiles, directory: &FilePath) -> Vec<String> {
    let mut reader = files.open_directory(request(1), directory).await.unwrap();
    let mut names = Vec::new();
    loop {
        let page = reader.next_page(request(1)).await.unwrap();
        for entry in page.entries {
            names.push(entry.name.as_os_str().to_string_lossy().into_owned());
        }
        if !page.has_more {
            return names;
        }
    }
}

fn has_staging_entry(names: &[String]) -> bool {
    names
        .iter()
        .any(|name| name.starts_with(".termera-upload-"))
}

async fn read_all(files: &WebDavFiles, file: &FilePath) -> Vec<u8> {
    let limit = NonZeroU32::new(MAX_READ_BYTES).unwrap();
    let mut bytes = Vec::new();
    loop {
        let chunk = files
            .read_range(request(1), file, bytes.len() as u64, limit)
            .await
            .unwrap();
        if chunk.is_empty() {
            return bytes;
        }
        bytes.extend_from_slice(&chunk);
        assert!(bytes.len() <= UPLOAD_BYTES + 1);
    }
}

struct StallingSource {
    cancel: CancellationToken,
}

impl FileReader for StallingSource {
    fn size(&self) -> Option<u64> {
        Some(UPLOAD_BYTES as u64)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        _: u64,
        _: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            self.cancel.cancel();
            std::future::pending().await
        })
    }
}

#[tokio::test]
#[ignore = "requires TERMERA_WEBDAV_URL to name a loopback WebDAV collection"]
async fn mutates_a_real_webdav_collection() {
    tokio::time::timeout(TEST_TIMEOUT, scenario())
        .await
        .expect("the WebDAV fixture timed out");
}

async fn scenario() {
    let stop = CancellationToken::new();
    let files = WebDavFiles::new(owner(1), &fixture_url(), None, &stop).unwrap();
    let directory = path(&unique_name("termera-webdav"));

    files
        .create_directory(request(1), &directory)
        .await
        .unwrap();
    assert_eq!(
        files.create_directory(request(1), &directory).await,
        Err(Error::Conflict),
        "MKCOL must refuse an existing collection"
    );
    assert!(
        names(&files, &FilePath::default()).await.contains(
            &directory.components()[0]
                .as_os_str()
                .to_string_lossy()
                .into_owned()
        )
    );

    // Publish a new file through a hidden staging sibling. Nothing may exist at
    // the destination before the MOVE, and no staging entry may survive.
    let local = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..UPLOAD_BYTES).map(|index| (index % 251) as u8).collect();
    std::fs::write(local.path().join("source"), &data).unwrap();
    let local_files =
        termera_files::LocalFiles::open(local.path(), owner(1), Handle::current()).unwrap();
    let uploaded = directory.join(FileName::new("uploaded.bin").unwrap());
    let mut source = local_files
        .open_read(request(1), &path("source"))
        .await
        .unwrap();
    let (progress, received) = watch::channel(0);
    assert_eq!(
        files
            .upload_new_file(request(1), &uploaded, &mut source, &stop, progress)
            .await,
        Ok(data.len() as u64)
    );
    assert_eq!(*received.borrow(), data.len() as u64);
    assert_eq!(read_all(&files, &uploaded).await, data);
    let listed = names(&files, &directory).await;
    assert!(listed.contains(&"uploaded.bin".to_owned()));
    assert!(
        !has_staging_entry(&listed),
        "staging entry survived: {listed:?}"
    );

    // A second upload to the same name must not replace the first file.
    let mut duplicate = local_files
        .open_read(request(1), &path("source"))
        .await
        .unwrap();
    let (progress, _) = watch::channel(0);
    assert_eq!(
        files
            .upload_new_file(request(1), &uploaded, &mut duplicate, &stop, progress)
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(read_all(&files, &uploaded).await, data);
    assert!(!has_staging_entry(&names(&files, &directory).await));

    // Rename publishes a vacant name only.
    let renamed = directory.join(FileName::new("renamed.bin").unwrap());
    files
        .rename_new(request(1), &uploaded, &renamed)
        .await
        .unwrap();
    assert_eq!(read_all(&files, &renamed).await, data);
    let listed = names(&files, &directory).await;
    assert!(listed.contains(&"renamed.bin".to_owned()));
    assert!(!listed.contains(&"uploaded.bin".to_owned()));

    std::fs::write(local.path().join("occupied"), b"occupied").unwrap();
    let occupied = directory.join(FileName::new("occupied.txt").unwrap());
    let mut source = local_files
        .open_read(request(1), &path("occupied"))
        .await
        .unwrap();
    let (progress, _) = watch::channel(0);
    files
        .upload_new_file(request(1), &occupied, &mut source, &stop, progress)
        .await
        .unwrap();
    assert_eq!(
        files.rename_new(request(1), &renamed, &occupied).await,
        Err(Error::Conflict),
        "MOVE must refuse an existing destination"
    );
    assert_eq!(read_all(&files, &renamed).await, data);
    assert_eq!(read_all(&files, &occupied).await, b"occupied");

    // A conditional replacement keeps the bytes in sync with the snapshot.
    std::fs::write(local.path().join("notes"), b"old").unwrap();
    let notes = directory.join(FileName::new("notes.txt").unwrap());
    let mut source = local_files
        .open_read(request(1), &path("notes"))
        .await
        .unwrap();
    let (progress, _) = watch::channel(0);
    files
        .upload_new_file(request(1), &notes, &mut source, &stop, progress)
        .await
        .unwrap();
    files
        .replace_small_file(request(1), &notes, b"old", b"new", &stop)
        .await
        .unwrap();
    assert_eq!(read_all(&files, &notes).await, b"new");
    assert_eq!(
        files
            .replace_small_file(request(1), &notes, b"stale", b"nope", &stop)
            .await,
        Err(Error::Conflict),
        "a stale snapshot must not replace the file"
    );
    assert_eq!(read_all(&files, &notes).await, b"new");

    // Deletion refuses a non-empty collection and reports missing entries.
    files.remove_file(request(1), &notes).await.unwrap();
    assert_eq!(
        files.remove_file(request(1), &notes).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        files.remove_directory(request(1), &directory).await,
        Err(Error::Conflict),
        "a non-empty collection must not be deleted"
    );

    // Cancellation removes the staging entry and never publishes a destination.
    let cancelled = directory.join(FileName::new("cancelled.bin").unwrap());
    let cancel = CancellationToken::new();
    let (progress, _) = watch::channel(0);
    let mut source = StallingSource {
        cancel: cancel.clone(),
    };
    assert_eq!(
        files
            .upload_new_file(request(1), &cancelled, &mut source, &cancel, progress)
            .await,
        Err(Error::Cancelled)
    );
    let listed = names(&files, &directory).await;
    assert!(!listed.contains(&"cancelled.bin".to_owned()));
    assert!(
        !has_staging_entry(&listed),
        "staging entry survived: {listed:?}"
    );

    for name in ["renamed.bin", "occupied.txt"] {
        files
            .remove_file(request(1), &directory.join(FileName::new(name).unwrap()))
            .await
            .unwrap();
    }
    files
        .remove_directory(request(1), &directory)
        .await
        .unwrap();
    assert!(
        !names(&files, &FilePath::default()).await.contains(
            &directory.components()[0]
                .as_os_str()
                .to_string_lossy()
                .into_owned()
        )
    );
}
