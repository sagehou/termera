// SPDX-License-Identifier: GPL-3.0-only

//! Focused tests for resumable local transfers.

use std::{
    fs,
    num::NonZeroU32,
    path::Path,
    time::{Duration, Instant},
};

use termera_domain::{
    CapabilityFuture, Error, Owner, RequestContext, TenantId, UserId,
    files::{FileName, FilePath, FileReader, MAX_READ_BYTES},
};
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

use super::super::LocalFiles;

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &|| false)
}

fn path(name: &str) -> FilePath {
    FilePath::default().join(FileName::new(name).unwrap())
}

fn entries(directory: &Path) -> Vec<String> {
    let mut names = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn staging(directory: &Path) -> Vec<String> {
    entries(directory)
        .into_iter()
        .filter(|name| name.starts_with(".termera-copy-"))
        .collect()
}

fn assert_entries(directory: &Path, expected: &[&str]) {
    let expected = expected
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    assert_eq!(entries(directory), expected);
}

fn bytes(length: usize) -> Vec<u8> {
    (0..length).map(|index| (index % 251) as u8).collect()
}

/// A deterministic reader that fails once after its first chunk.
struct Source {
    data: Vec<u8>,
    failure: Option<Error>,
    served: bool,
}

impl Source {
    fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            failure: None,
            served: false,
        }
    }

    fn interrupted(data: &[u8], failure: Error) -> Self {
        Self {
            data: data.to_vec(),
            failure: Some(failure),
            served: false,
        }
    }
}

impl FileReader for Source {
    fn size(&self) -> Option<u64> {
        Some(self.data.len() as u64)
    }

    fn read_range<'a>(
        &'a mut self,
        _: RequestContext<'a>,
        offset: u64,
        limit: NonZeroU32,
    ) -> CapabilityFuture<'a, Vec<u8>> {
        Box::pin(async move {
            if self.served
                && let Some(failure) = self.failure.take()
            {
                return Err(failure);
            }
            self.served = true;
            let start = usize::try_from(offset).map_err(|_| Error::InvalidInput)?;
            let length = usize::try_from(limit.get()).map_err(|_| Error::InvalidInput)?;
            let end = start.saturating_add(length).min(self.data.len());
            Ok(self.data.get(start..end).unwrap_or_default().to_vec())
        })
    }
}

#[tokio::test]
async fn a_cancelled_transfer_resumes_from_the_acknowledged_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let files = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let content = bytes(MAX_READ_BYTES as usize * 2 + 17);
    let destination = path("destination");
    let mut transfer = files
        .start_transfer(request(owner(1)), &destination, content.len() as u64)
        .await
        .unwrap();
    assert_eq!(transfer.offset(), 0);
    assert_eq!(staging(directory.path()).len(), 1);

    let cancel = CancellationToken::new();
    let (progress, staged) = watch::channel(0_u64);
    let mut source = Source::interrupted(&content, Error::Cancelled);
    assert_eq!(
        transfer
            .receive(request(owner(1)), &mut source, &cancel, progress.clone())
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(transfer.offset(), u64::from(MAX_READ_BYTES));
    assert_eq!(*staged.borrow(), u64::from(MAX_READ_BYTES));
    assert!(!directory.path().join("destination").exists());
    assert_eq!(staging(directory.path()).len(), 1);
    let stage = staging(directory.path()).pop().unwrap();
    assert_eq!(
        fs::read(directory.path().join(stage)).unwrap(),
        &content[..MAX_READ_BYTES as usize]
    );

    let mut source = Source::new(&content);
    assert_eq!(
        transfer
            .receive(request(owner(1)), &mut source, &cancel, progress)
            .await,
        Ok(content.len() as u64)
    );
    assert_eq!(*staged.borrow(), content.len() as u64);
    assert_eq!(
        fs::read(directory.path().join("destination")).unwrap(),
        content
    );
    assert_entries(directory.path(), &["destination"]);
}

#[tokio::test]
async fn a_changed_source_prefix_is_not_accepted_for_resume() {
    let directory = tempfile::tempdir().unwrap();
    let files = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let content = bytes(MAX_READ_BYTES as usize + 17);
    let destination = path("destination");
    let mut transfer = files
        .start_transfer(request(owner(1)), &destination, content.len() as u64)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let (progress, _) = watch::channel(0_u64);
    let mut source = Source::interrupted(&content, Error::Unavailable);
    assert_eq!(
        transfer
            .receive(request(owner(1)), &mut source, &cancel, progress)
            .await,
        Err(Error::Unavailable)
    );
    assert_eq!(transfer.offset(), u64::from(MAX_READ_BYTES));

    let mut changed = content;
    changed[0] ^= 0xff;
    let mut source = Source::new(&changed);
    let (progress, _) = watch::channel(0_u64);
    assert_eq!(
        transfer
            .receive(request(owner(1)), &mut source, &cancel, progress)
            .await,
        Err(Error::SourceChanged)
    );
    assert_eq!(transfer.offset(), u64::from(MAX_READ_BYTES));
    assert!(!directory.path().join("destination").exists());
    drop(transfer);
    assert!(entries(directory.path()).is_empty());
}

#[tokio::test]
async fn an_existing_destination_is_never_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let files = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let destination = directory.path().join("destination");
    let target = path("destination");
    let content = bytes(MAX_READ_BYTES as usize + 1);
    fs::write(&destination, b"already present").unwrap();

    assert_eq!(
        files
            .start_transfer(request(owner(1)), &target, content.len() as u64)
            .await
            .err(),
        Some(Error::Conflict)
    );
    assert_entries(directory.path(), &["destination"]);

    fs::remove_file(&destination).unwrap();
    let mut transfer = files
        .start_transfer(request(owner(1)), &target, content.len() as u64)
        .await
        .unwrap();
    fs::write(&destination, b"created during the transfer").unwrap();
    let cancel = CancellationToken::new();
    let (progress, _) = watch::channel(0_u64);
    let mut source = Source::new(&content);
    assert_eq!(
        transfer
            .receive(request(owner(1)), &mut source, &cancel, progress)
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"created during the transfer"
    );
    assert_entries(directory.path(), &["destination"]);
}

#[tokio::test]
async fn a_cancelled_transfer_is_discarded_without_publishing() {
    let directory = tempfile::tempdir().unwrap();
    let files = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let content = bytes(MAX_READ_BYTES as usize + 17);
    let destination = path("destination");
    let mut transfer = files
        .start_transfer(request(owner(1)), &destination, content.len() as u64)
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let (progress, _) = watch::channel(0_u64);
    let mut source = Source::interrupted(&content, Error::Cancelled);
    assert_eq!(
        transfer
            .receive(request(owner(1)), &mut source, &cancel, progress)
            .await,
        Err(Error::Cancelled)
    );
    assert_eq!(transfer.offset(), u64::from(MAX_READ_BYTES));
    assert_eq!(staging(directory.path()).len(), 1);

    drop(transfer);
    assert!(staging(directory.path()).is_empty());
    assert!(entries(directory.path()).is_empty());
    assert!(!directory.path().join("destination").exists());
}

#[tokio::test]
async fn a_foreign_owner_or_expired_request_cannot_resume() {
    let directory = tempfile::tempdir().unwrap();
    let files = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let content = bytes(MAX_READ_BYTES as usize + 1);
    let destination = path("destination");
    let mut transfer = files
        .start_transfer(request(owner(1)), &destination, content.len() as u64)
        .await
        .unwrap();
    let mut source = Source::new(&content);
    let cancel = CancellationToken::new();
    let (progress, _) = watch::channel(0_u64);
    assert_eq!(
        transfer
            .receive(request(owner(2)), &mut source, &cancel, progress)
            .await,
        Err(Error::NotFound)
    );

    let expired = RequestContext::new(owner(1), Instant::now(), &|| false);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let expired_cancel = CancellationToken::new();
    let (progress, _) = watch::channel(0_u64);
    assert_eq!(
        transfer
            .receive(expired, &mut source, &expired_cancel, progress)
            .await,
        Err(Error::DeadlineExceeded)
    );
    assert_eq!(transfer.offset(), 0);
    drop(transfer);
    assert!(staging(directory.path()).is_empty());
    assert!(!directory.path().join("destination").exists());
}
