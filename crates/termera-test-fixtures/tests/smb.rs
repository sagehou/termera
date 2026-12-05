// SPDX-License-Identifier: GPL-3.0-only

//! Interoperability with a loopback Samba server requiring SMB3 encryption.

#![cfg(target_os = "linux")]

use std::{
    collections::BTreeMap,
    env,
    net::SocketAddr,
    num::{NonZeroU16, NonZeroU32},
    sync::Arc,
    time::{Duration, Instant},
};

use termera_domain::{
    Error, Owner, RequestContext, SecretRef, TenantId, UserId,
    files::{FileKind, FileName, FilePath, FileProvider, MAX_READ_BYTES},
};
use termera_protocols::smb::{SmbAccount, SmbEndpoint, SmbFiles, SmbOptions, SmbShare};
use termera_security::{SecretBytes, SecretStore};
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
        Instant::now() + Duration::from_secs(20),
        &|| false,
    )
}

struct Credentials(SecretBytes);

impl SecretStore for Credentials {
    fn read(&self, scope: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
        if scope != owner(1) || reference != SecretRef::new(1).unwrap() {
            return Err(Error::NotFound);
        }
        SecretBytes::new(SecretBytes::as_bytes(&self.0).to_vec())
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

#[tokio::test]
#[ignore = "requires the TERMERA_SMB_* loopback Samba fixture"]
async fn interoperates_with_encrypted_samba() {
    let address: SocketAddr = env::var("TERMERA_SMB_FIXTURE").unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let endpoint = SmbEndpoint::new(
        &address.ip().to_string(),
        NonZeroU16::new(address.port()).unwrap(),
    )
    .unwrap();
    let share = SmbShare::new(env::var("TERMERA_SMB_SHARE").unwrap()).unwrap();
    let username = env::var("TERMERA_SMB_USER").unwrap();
    let account = SmbAccount::new(username, SecretRef::new(1).unwrap()).unwrap();
    let password = env::var("TERMERA_SMB_PASSWORD")
        .unwrap_or_else(|_| panic!("TERMERA_SMB_PASSWORD must be present and UTF-8"));
    let stop = CancellationToken::new();
    let provider = SmbFiles::new(
        Arc::new(Credentials(
            SecretBytes::new(password.into_bytes()).unwrap(),
        )),
        owner(1),
        endpoint.clone(),
        share.clone(),
        account.clone(),
        SmbOptions,
        &stop,
    )
    .unwrap();

    let root = FilePath::default();
    let nested = root.join(FileName::new("nested").unwrap());
    let file = nested.join(FileName::new("range.bin").unwrap());
    let limit = NonZeroU32::new(MAX_READ_BYTES).unwrap();

    let mut listing = provider.open_directory(request(1), &root).await.unwrap();
    assert_eq!(
        listing.next_page(request(2)).await.unwrap_err(),
        Error::NotFound
    );
    let mut entries = BTreeMap::new();
    for index in 0..5 {
        let page = listing.next_page(request(1)).await.unwrap();
        assert!(page.entries.len() <= 128);
        for entry in page.entries {
            let name = entry.name.as_os_str().to_str().unwrap().to_owned();
            assert!(entries.insert(name, (entry.kind, entry.size)).is_none());
        }
        if !page.has_more {
            assert!(index >= 2);
            break;
        }
        assert!(index < 4);
    }
    assert_eq!(entries.len(), 259);
    assert_eq!(entries["nested"], (FileKind::Directory, None));
    assert_eq!(entries["empty"], (FileKind::Directory, None));
    for index in 0..257 {
        assert_eq!(
            entries[&format!("entry-{index:03}.txt")],
            (FileKind::File, Some(1))
        );
    }
    assert!(
        listing
            .next_page(request(1))
            .await
            .unwrap()
            .entries
            .is_empty()
    );

    let empty = root.join(FileName::new("empty").unwrap());
    let mut listing = provider.open_directory(request(1), &empty).await.unwrap();
    let page = listing.next_page(request(1)).await.unwrap();
    assert!(page.entries.is_empty());
    assert!(!page.has_more);

    assert_eq!(
        provider
            .read_range(request(1), &file, 0, limit)
            .await
            .unwrap(),
        vec![0; MAX_READ_BYTES as usize]
    );
    assert_eq!(
        provider
            .read_range(request(1), &file, u64::from(MAX_READ_BYTES), limit)
            .await
            .unwrap(),
        b"end of range"
    );
    assert!(
        provider
            .read_range(request(1), &file, u64::MAX, limit)
            .await
            .unwrap()
            .is_empty()
    );
    let missing = nested.join(FileName::new("missing.txt").unwrap());
    assert_eq!(
        provider.read_range(request(1), &missing, 0, limit).await,
        Err(Error::NotFound)
    );

    let bad_password = SmbFiles::new(
        Arc::new(Credentials(
            SecretBytes::new(b"invalid-fixture-credential".to_vec()).unwrap(),
        )),
        owner(1),
        endpoint,
        share,
        account,
        SmbOptions,
        &stop,
    )
    .unwrap();
    assert_eq!(
        bad_password.read_range(request(1), &file, 0, limit).await,
        Err(Error::AuthenticationFailed)
    );

    let mut listing = provider.open_directory(request(1), &root).await.unwrap();
    stop.cancel();
    assert_eq!(
        listing.next_page(request(1)).await.unwrap_err(),
        Error::Cancelled
    );
}
