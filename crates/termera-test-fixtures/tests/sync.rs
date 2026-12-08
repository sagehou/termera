// SPDX-License-Identifier: GPL-3.0-only

//! Linux interoperability tests for the sync transports.
//!
//! WebDAV and S3 tests are ignored by default. Set the same fixture variables
//! used by the file-provider workflows, then run:
//!
//! ```sh
//! TERMERA_WEBDAV_URL=http://127.0.0.1:8080/ \
//! cargo test --locked -p termera-test-fixtures --test sync -- --ignored
//! ```

#![cfg(target_os = "linux")]

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use termera_domain::{
    Error, Owner, RequestContext, TenantId, UserId,
    files::{FileName, FilePath},
};
use termera_protocols::{
    s3::{S3Config, S3Credentials, S3Files},
    webdav::WebDavFiles,
};
use termera_security::SecretBytes;
use termera_sync::{
    DeviceId, RevisionId, RevisionStore, S3RevisionStore, WebDavRevisionStore,
};
use tokio_util::sync::CancellationToken;

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn request() -> RequestContext<'static> {
    RequestContext::new(owner(), Instant::now() + Duration::from_secs(60), &|| false)
}

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required"))
}

fn unique_device() -> DeviceId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let value = nanos
        ^ (u64::from(std::process::id()) << 32)
        ^ COUNTER.fetch_add(1, Ordering::Relaxed);
    DeviceId::from_hex(&format!("{value:016x}")).unwrap()
}

#[tokio::test]
#[ignore = "requires TERMERA_WEBDAV_URL to name a loopback WebDAV collection"]
async fn webdav_revision_store_round_trips() {
    let url = variable("TERMERA_WEBDAV_URL");
    let stop = CancellationToken::new();
    let files = WebDavFiles::new(owner(), &url, None, &stop).unwrap();
    let store = WebDavRevisionStore::new(files, FilePath::default(), stop.clone());
    let device = unique_device();
    let first = RevisionId::new(1, device).unwrap();
    let second = RevisionId::new(2, device).unwrap();

    store
        .create(request(), first, b"first revision".to_vec())
        .await
        .unwrap();
    store
        .create(request(), second, b"second revision".to_vec())
        .await
        .unwrap();
    assert_eq!(store.list(request()).await.unwrap(), vec![first, second]);
    assert_eq!(
        store.read(request(), &first).await.unwrap(),
        b"first revision".to_vec()
    );
    assert_eq!(
        store
            .create(request(), first, b"replacement".to_vec())
            .await,
        Err(Error::Conflict)
    );

    let cleanup = WebDavFiles::new(owner(), &url, None, &stop).unwrap();
    for revision in [first, second] {
        let path =
            FilePath::default().join(FileName::new(revision.file_name()).unwrap());
        cleanup.remove_file(request(), &path).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires the MinIO fixture described in docs/FILES.md"]
async fn s3_revision_store_round_trips() {
    let endpoint = variable("TERMERA_S3_URL");
    let bucket = variable("TERMERA_S3_BUCKET");
    let ca = PathBuf::from(variable("TERMERA_S3_CA_CERT"));
    let ca = std::fs::read(ca).unwrap();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let prefix = format!("termera-sync-{nanos}");
    let config = S3Config::new(&endpoint, "us-east-1", &bucket, &prefix)
        .unwrap()
        .with_root_certificate(&ca)
        .unwrap()
        .with_verified_conditional_put();
    let credentials = S3Credentials::new(
        owner(),
        SecretBytes::new(variable("TERMERA_S3_ACCESS_KEY_ID").into_bytes()).unwrap(),
        SecretBytes::new(variable("TERMERA_S3_SECRET_ACCESS_KEY").into_bytes()).unwrap(),
        None,
    )
    .unwrap();
    let stop = CancellationToken::new();
    let files = S3Files::new(config, credentials, &stop).unwrap();
    let store = S3RevisionStore::new(files, FilePath::default(), stop.clone());
    let device = unique_device();
    let first = RevisionId::new(1, device).unwrap();
    let second = RevisionId::new(2, device).unwrap();

    store
        .create(request(), first, b"first revision".to_vec())
        .await
        .unwrap();
    store
        .create(request(), second, b"second revision".to_vec())
        .await
        .unwrap();
    assert_eq!(store.list(request()).await.unwrap(), vec![first, second]);
    assert_eq!(
        store.read(request(), &first).await.unwrap(),
        b"first revision".to_vec()
    );
    assert_eq!(
        store
            .create(request(), first, b"replacement".to_vec())
            .await,
        Err(Error::Conflict)
    );
}
