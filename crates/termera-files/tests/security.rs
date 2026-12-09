// SPDX-License-Identifier: GPL-3.0-only

//! P22 path traversal and owner isolation regression for local files.

#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

use std::{
    fs,
    num::NonZeroU32,
    time::{Duration, Instant},
};

use termera_domain::{
    Error, Owner, RequestContext, TenantId, UserId,
    files::{FileName, FilePath, FileProvider},
};
use termera_files::LocalFiles;
use tokio::runtime::Handle;

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

#[test]
fn file_names_reject_traversal_and_absolute_forms() {
    for invalid in [
        "",
        ".",
        "..",
        "../outside",
        "a/b",
        "a/../b",
        "/etc/passwd",
        "a\0b",
    ] {
        assert_eq!(FileName::new(invalid), Err(Error::InvalidInput));
    }

    #[cfg(windows)]
    for invalid in ["C:name", "C:\\Windows", "dir\\name", "\\\\server\\share"] {
        assert_eq!(FileName::new(invalid), Err(Error::InvalidInput));
    }

    let name = FileName::new("inside").unwrap();
    let path = FilePath::default().join(name);
    assert_eq!(path.components().len(), 1);
}

#[tokio::test]
async fn a_foreign_owner_cannot_read_or_list_the_selected_root() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("inside"), b"data").unwrap();
    let provider = LocalFiles::open(directory.path(), owner(1), Handle::current()).unwrap();
    let never = || false;
    let deadline = Instant::now() + Duration::from_secs(5);
    let request = RequestContext::new(owner(2), deadline, &never);
    assert_eq!(
        provider
            .open_directory(request, &FilePath::default())
            .await
            .err(),
        Some(Error::NotFound)
    );
    let path = FilePath::default().join(FileName::new("inside").unwrap());
    let limit = NonZeroU32::new(8).unwrap();
    assert_eq!(
        provider.read_range(request, &path, 0, limit).await,
        Err(Error::NotFound)
    );
}
