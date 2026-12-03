// SPDX-License-Identifier: GPL-3.0-only

#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    num::NonZeroU32,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use termera_domain::{
    Error, Owner, RequestContext, TenantId, UserId,
    files::{FileKind, FileName, FilePath, FileProvider, MAX_READ_BYTES},
};
use termera_files::LocalFiles;
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::CancellationToken;

fn owner(tenant: u128) -> Owner {
    owner_for(tenant, 1)
}

fn owner_for(tenant: u128, user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(tenant).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(tenant: u128) -> RequestContext<'static> {
    request_for(tenant, 1)
}

fn request_for(tenant: u128, user: u128) -> RequestContext<'static> {
    RequestContext::new(
        owner_for(tenant, user),
        Instant::now() + Duration::from_secs(5),
        &|| false,
    )
}

fn expired_request(tenant: u128) -> RequestContext<'static> {
    let deadline = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    RequestContext::new(owner(tenant), deadline, &|| false)
}

fn file(name: impl Into<OsString>) -> FilePath {
    FilePath::default().join(FileName::new(name).unwrap())
}

#[tokio::test]
async fn a_cancelled_page_can_be_retried_without_losing_entries() {
    let directory = tempfile::tempdir().unwrap();
    let names: BTreeSet<OsString> = (0..389)
        .map(|index| format!("file-{index}").into())
        .collect();
    for name in &names {
        fs::write(directory.path().join(name), b"sample").unwrap();
    }
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let mut reader = provider
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    assert_eq!(reader.next_page(request(2)).await, Err(Error::NotFound));

    let checkpoints = AtomicUsize::new(0);
    let cancelled = || checkpoints.fetch_add(1, Ordering::Relaxed) != 0;
    let interrupted = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_secs(5),
        &cancelled,
    );
    assert_eq!(reader.next_page(interrupted).await, Err(Error::Cancelled));

    let mut observed = BTreeSet::new();
    loop {
        let page = reader.next_page(request(1)).await.unwrap();
        assert!(page.entries.len() <= 128);
        for entry in page.entries {
            assert_eq!((entry.kind, entry.size), (FileKind::File, Some(6)));
            assert!(observed.insert(entry.name.as_os_str().to_owned()));
        }
        if !page.has_more {
            break;
        }
    }
    assert_eq!(observed, names);
    assert!(!reader.next_page(request(1)).await.unwrap().has_more);
}

#[tokio::test]
async fn reads_only_the_requested_range_and_rejects_another_owner() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("nested")).unwrap();
    fs::write(directory.path().join("nested/数据"), b"0123456789").unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let path = file("nested").join(FileName::new("数据").unwrap());
    let limit = NonZeroU32::new(3).unwrap();
    assert_eq!(
        provider
            .read_range(request(1), &path, 4, limit)
            .await
            .unwrap(),
        b"456"
    );
    assert!(
        provider
            .read_range(request(1), &path, 10, limit)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        provider.read_range(request(2), &path, 0, limit).await,
        Err(Error::NotFound)
    );
    let oversized = NonZeroU32::new(MAX_READ_BYTES + 1).unwrap();
    assert_eq!(
        provider.read_range(request(1), &path, 0, oversized).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(
        provider
            .read_range(request(1), &file("nested"), 0, limit)
            .await,
        Err(Error::InvalidInput)
    );
}

#[tokio::test]
async fn a_large_local_copy_publishes_complete_bytes_and_refuses_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let size = 2 * 1024 * 1024 + 17;
    let expected = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    fs::write(directory.path().join("source"), &expected).unwrap();
    fs::create_dir(directory.path().join("out")).unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let source = file("source");
    let copy = file("out").join(FileName::new("复制").unwrap());
    let cancel = CancellationToken::new();
    let (progress, state) = watch::channel(0);
    assert_eq!(
        provider
            .copy_new_file(request(2), &source, &copy, &cancel, progress.clone())
            .await,
        Err(Error::NotFound)
    );
    assert_eq!(
        provider
            .copy_new_file(request(1), &source, &copy, &cancel, progress.clone())
            .await,
        Ok(size as u64)
    );
    assert_eq!(*state.borrow(), size as u64);
    assert_eq!(
        fs::read(directory.path().join("out/复制")).unwrap(),
        expected
    );
    assert_eq!(
        provider
            .copy_new_file(request(1), &source, &copy, &cancel, progress.clone())
            .await,
        Err(Error::Conflict)
    );
    cancel.cancel();
    assert_eq!(
        provider
            .copy_new_file(request(1), &source, &file("cancelled"), &cancel, progress)
            .await,
        Err(Error::Cancelled)
    );
    assert!(!directory.path().join("cancelled").exists());
    assert_eq!(
        fs::read_dir(directory.path().join("out")).unwrap().count(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_listed_and_resolved_only_within_the_selected_root() {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("selected");
    fs::create_dir(&root).unwrap();
    fs::create_dir(fixture.path().join("neighbor")).unwrap();
    fs::write(fixture.path().join("neighbor/data"), b"separate directory").unwrap();
    fs::write(root.join("data"), b"selected").unwrap();
    symlink("data", root.join("inside")).unwrap();
    symlink("../neighbor", root.join("outside")).unwrap();
    let provider = LocalFiles::open(&root, owner(1), Handle::current()).unwrap();
    let mut reader = provider
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    let page = reader.next_page(request(1)).await.unwrap();
    assert!(
        page.entries
            .iter()
            .any(|entry| entry.name.as_os_str() == "outside" && entry.kind == FileKind::Symlink)
    );
    assert!(
        provider
            .open_directory(request(1), &file("outside"))
            .await
            .is_err()
    );
    let limit = NonZeroU32::new(64).unwrap();
    let external = file("outside").join(FileName::new("data").unwrap());
    assert!(
        provider
            .read_range(request(1), &external, 0, limit)
            .await
            .is_err()
    );
    assert_eq!(
        provider
            .read_range(request(1), &file("inside"), 0, limit)
            .await
            .unwrap(),
        b"selected"
    );
}

#[tokio::test]
async fn open_listings_are_bounded_and_released_with_their_reader() {
    // The provider allows eight concurrently open directory listings.
    const OPEN_LISTINGS: usize = 8;

    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("entry"), b"sample").unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let mut readers = Vec::with_capacity(OPEN_LISTINGS);
    for _ in 0..OPEN_LISTINGS {
        readers.push(
            provider
                .open_directory(request(1), &FilePath::default())
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        provider
            .open_directory(request(1), &FilePath::default())
            .await
            .err(),
        Some(Error::ResourceExhausted)
    );

    let released = readers.pop().expect("a listing is open");
    drop(released);
    let mut reopened = provider
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    let page = reopened.next_page(request(1)).await.unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].name.as_os_str(), "entry");
    assert!(!page.has_more);
}

#[tokio::test]
async fn another_user_in_the_same_tenant_is_not_found() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("shared"), b"data").unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    // Every path below exists; only the requesting user differs.
    assert_eq!(
        provider
            .open_directory(request_for(1, 2), &FilePath::default())
            .await
            .err(),
        Some(Error::NotFound)
    );
    let mut reader = provider
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    assert_eq!(
        reader.next_page(request_for(1, 2)).await,
        Err(Error::NotFound)
    );
    assert_eq!(reader.next_page(request(1)).await.unwrap().entries.len(), 1);
    let limit = NonZeroU32::new(4).unwrap();
    assert_eq!(
        provider
            .read_range(request_for(1, 2), &file("shared"), 0, limit)
            .await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn expired_requests_fail_with_deadline_exceeded() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("entry"), b"data").unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    assert_eq!(
        provider
            .open_directory(expired_request(1), &FilePath::default())
            .await
            .err(),
        Some(Error::DeadlineExceeded)
    );
    let limit = NonZeroU32::new(4).unwrap();
    assert_eq!(
        provider
            .read_range(expired_request(1), &file("entry"), 0, limit)
            .await,
        Err(Error::DeadlineExceeded)
    );
    let mut reader = provider
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    assert_eq!(
        reader.next_page(expired_request(1)).await,
        Err(Error::DeadlineExceeded)
    );
    assert_eq!(reader.next_page(request(1)).await.unwrap().entries.len(), 1);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_filenames_round_trip_without_utf8() {
    use std::os::unix::ffi::OsStringExt;

    let fixture = tempfile::tempdir().unwrap();
    let name = OsString::from_vec(vec![b'x', 0xff]);
    fs::write(fixture.path().join(&name), b"bytes").unwrap();
    let provider = LocalFiles::open(fixture.path(), owner(1), Handle::current()).unwrap();
    let mut reader = provider
        .open_directory(request(1), &FilePath::default())
        .await
        .unwrap();
    let page = reader.next_page(request(1)).await.unwrap();
    assert_eq!(page.entries[0].name.as_os_str(), name);
    let limit = NonZeroU32::new(5).unwrap();
    assert_eq!(
        provider
            .read_range(request(1), &file(name), 0, limit)
            .await
            .unwrap(),
        b"bytes"
    );
}

#[tokio::test]
async fn mutations_are_owner_scoped_and_directory_removal_is_nonrecursive() {
    let directory = tempfile::tempdir().unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let folder = file("working");
    assert_eq!(
        provider.create_directory(request(2), &folder).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        provider.create_directory(expired_request(1), &folder).await,
        Err(Error::DeadlineExceeded)
    );
    provider
        .create_directory(request(1), &folder)
        .await
        .unwrap();
    assert_eq!(
        provider.create_directory(request(1), &folder).await,
        Err(Error::Conflict)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(directory.path().join("working"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }

    let entry = folder.join(FileName::new("data").unwrap());
    fs::write(directory.path().join("working/data"), b"kept").unwrap();
    assert!(
        provider
            .remove_directory(request(1), &folder)
            .await
            .is_err()
    );
    assert_eq!(
        provider.remove_file(request_for(1, 2), &entry).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        fs::read(directory.path().join("working/data")).unwrap(),
        b"kept"
    );
    assert_eq!(
        provider
            .remove_directory(request(1), &FilePath::default())
            .await,
        Err(Error::InvalidInput)
    );
    provider.remove_file(request(1), &entry).await.unwrap();
    provider
        .remove_directory(request(1), &folder)
        .await
        .unwrap();
    assert!(!directory.path().join("working").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn rename_preserves_a_competing_destination_and_stays_under_the_root() {
    use std::os::unix::fs::symlink;
    use termera_domain::files::FileReader;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"source").unwrap();
    fs::write(root.join("occupied"), b"occupied").unwrap();
    symlink("..", root.join("outside")).unwrap();

    let provider = LocalFiles::open(&root, owner(1), Handle::current()).unwrap();
    let source = file("source");
    let occupied = file("occupied");
    assert_eq!(
        provider.rename_new(request(1), &source, &occupied).await,
        Err(Error::Conflict)
    );
    assert_eq!(fs::read(root.join("occupied")).unwrap(), b"occupied");
    let outside = file("outside").join(FileName::new("escape").unwrap());
    assert!(
        provider
            .rename_new(request(1), &source, &outside)
            .await
            .is_err()
    );
    assert!(!directory.path().join("escape").exists());

    let mut open_file = provider.open_read(request(1), &source).await.unwrap();
    assert_eq!(open_file.size(), Some(6));
    provider
        .rename_new(request(1), &source, &file("moved"))
        .await
        .unwrap();
    fs::write(root.join("source"), b"replacement").unwrap();
    let limit = NonZeroU32::new(6).unwrap();
    assert_eq!(
        open_file.read_range(request_for(1, 2), 0, limit).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        open_file.read_range(request(1), 0, limit).await.unwrap(),
        b"source"
    );
    assert_eq!(fs::read(root.join("moved")).unwrap(), b"source");
}
