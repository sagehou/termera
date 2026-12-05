// SPDX-License-Identifier: GPL-3.0-only

use futures_util::stream;
use termera_domain::{TenantId, UserId};
use termera_security::SecretBytes;

use super::*;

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

fn path(value: &str) -> FilePath {
    FilePath::default().join(FileName::new(value).unwrap())
}

#[test]
fn validates_endpoint_share_and_account() {
    let port = NonZeroU16::new(445).unwrap();
    for host in [
        "",
        ".",
        "foo..bar",
        "host:445",
        "user@host",
        "//host",
        "host name",
    ] {
        assert_eq!(SmbEndpoint::new(host, port), Err(Error::InvalidInput));
    }
    assert_eq!(
        SmbEndpoint::new("HOST.Example", port).unwrap().host(),
        "host.example"
    );
    assert_eq!(
        SmbEndpoint::new("2001:DB8::1", port).unwrap().host(),
        "2001:db8::1"
    );
    for share in [
        "",
        "..",
        "IPC$",
        "ipc$",
        "share/other",
        "share\\other",
        "share:",
        "share.",
    ] {
        assert_eq!(SmbShare::new(share), Err(Error::InvalidInput));
    }
    assert_eq!(SmbShare::new("a".repeat(81)), Err(Error::InvalidInput));
    assert_eq!(SmbShare::new("资料").unwrap().name(), "资料");
    let credential = SecretRef::new(1).unwrap();
    for user in [
        "",
        " ",
        "DOMAIN\\",
        "@domain",
        "guest\nuser",
        "DOMAIN\\user\\domain",
    ] {
        assert_eq!(SmbAccount::new(user, credential), Err(Error::InvalidInput));
    }
    assert_eq!(
        SmbAccount::new("DOMAIN\\user", credential)
            .unwrap()
            .username(),
        "DOMAIN\\user"
    );
}

#[test]
fn validates_paths_and_passwords() {
    assert_eq!(remote_path(&FilePath::default()).unwrap(), "");
    let nested = path("资料").join(FileName::new("report.txt").unwrap());
    assert_eq!(remote_path(&nested).unwrap(), "资料\\report.txt");
    for component in [
        "..",
        "dir\\name",
        "file:stream",
        "*.txt",
        "name.",
        "name ",
        "a\nb",
    ] {
        assert!(!valid_component(component, 255));
        if let Ok(name) = FileName::new(component) {
            assert_eq!(
                remote_path(&FilePath::default().join(name)),
                Err(Error::InvalidInput)
            );
        }
    }
    assert_eq!(
        remote_path(&path(&"é".repeat(256))),
        Err(Error::InvalidInput)
    );
    let component = FileName::new("x".repeat(255)).unwrap();
    let mut long = FilePath::default();
    for _ in 0..16 {
        long = long.join(component.clone());
    }
    assert_eq!(remote_path(&long).unwrap().len(), 4095);
    assert_eq!(remote_path(&long.join(component)), Err(Error::InvalidInput));
    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let name = FileName::new(OsString::from_vec(vec![0xff])).unwrap();
        assert_eq!(
            remote_path(&FilePath::default().join(name)),
            Err(Error::InvalidInput)
        );
    }
    for bytes in [
        b"".as_slice(),
        b"bad\0password",
        &[0xff],
        &[b'x'; MAX_PASSWORD_BYTES + 1],
    ] {
        assert_eq!(valid_password(bytes), Err(Error::AuthenticationFailed));
    }
    let text = "word 密码";
    assert_eq!(valid_password(str::as_bytes(text)), Ok(text));
}

#[test]
fn configuration_requires_authenticated_smb3_and_caps_received_frames() {
    let config = SmbOptions.connection();
    assert_eq!(config.min_dialect, Some(Dialect::Smb030));
    assert_eq!(config.timeout(), Duration::from_secs(10));
    assert_eq!(config.encryption_mode, EncryptionMode::Required);
    assert!(!config.allow_unsigned_guest_access);
    assert!(config.smb2_only_negotiate);
    let limit = FrameLimit::new();
    let size = SMB_ENVELOPE_BYTES + 8 + DIRECTORY_BUFFER as usize;
    limit.set(size);
    assert_eq!(limit.body_len((size as u32).to_be_bytes()).unwrap(), size);
    assert!(limit.body_len([0, 0, 0, 0]).is_err());
    assert!(limit.body_len((size as u32 + 1).to_be_bytes()).is_err());
    assert_eq!(
        limit.map_error(smb::Error::ConnectionStopped),
        Error::ResourceExhausted
    );
}

struct NoCredentials;

impl SecretStore for NoCredentials {
    fn read(&self, _: Owner, _: SecretRef) -> Result<SecretBytes, Error> {
        panic!("credentials should not be read for a rejected request")
    }

    fn write(&self, _: Owner, _: SecretRef, _: &SecretBytes) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn delete(&self, _: Owner, _: SecretRef) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}

#[tokio::test]
async fn rejects_out_of_scope_requests_and_enforces_admission_and_read_bounds() {
    let stop = CancellationToken::new();
    let provider = SmbFiles::new(
        Arc::new(NoCredentials),
        owner(1),
        SmbEndpoint::new("127.0.0.1", NonZeroU16::new(445).unwrap()).unwrap(),
        SmbShare::new("share").unwrap(),
        SmbAccount::new("test", SecretRef::new(1).unwrap()).unwrap(),
        SmbOptions,
        &stop,
    )
    .unwrap();
    let file = path("hello.txt");
    let one = NonZeroU32::new(1).unwrap();
    assert_eq!(
        provider.read_range(request(2), &file, 0, one).await,
        Err(Error::NotFound)
    );
    let too_large = NonZeroU32::new(MAX_READ_BYTES + 1).unwrap();
    assert_eq!(
        provider.read_range(request(1), &file, 0, too_large).await,
        Err(Error::InvalidInput)
    );
    let _permits: Vec<_> = (0..8)
        .map(|_| provider.slots.try_acquire().unwrap())
        .collect();
    assert_eq!(
        provider.read_range(request(1), &file, 0, one).await,
        Err(Error::ResourceExhausted)
    );
    let expired = RequestContext::new(owner(1), Instant::now(), &|| false);
    assert_eq!(
        provider.read_range(expired, &file, 0, one).await,
        Err(Error::DeadlineExceeded)
    );
    stop.cancel();
    assert_eq!(
        provider.read_range(request(1), &file, 0, one).await,
        Err(Error::Cancelled)
    );
}

#[tokio::test]
async fn assembles_bounded_pages_without_losing_lookahead() {
    let entry = |index: usize| {
        Record::Entry(FileEntry {
            name: FileName::new(index.to_string()).unwrap(),
            kind: FileKind::File,
            size: Some(1),
        })
    };
    let mut records = stream::iter(
        (0..PAGE_ENTRIES)
            .map(|_| Ok(Record::Skip))
            .chain((0..PAGE_ENTRIES * 2).map(|index| Ok(entry(index))))
            .chain([Ok(Record::End)]),
    );
    let mut lookahead = None;
    let skipped = assemble_page(&mut records, &mut lookahead).await.unwrap();
    assert!(skipped.entries.is_empty());
    assert!(skipped.has_more);
    let first = assemble_page(&mut records, &mut lookahead).await.unwrap();
    assert_eq!(first.entries.len(), 128);
    assert_eq!(first.entries[0].name.as_os_str(), "0");
    assert_eq!(first.entries[127].name.as_os_str(), "127");
    assert!(first.has_more);
    let last = assemble_page(&mut records, &mut lookahead).await.unwrap();
    assert_eq!(last.entries.len(), 128);
    assert_eq!(last.entries[0].name.as_os_str(), "128");
    assert_eq!(last.entries[127].name.as_os_str(), "255");
    assert!(!last.has_more);
    let error = assemble_page(&mut stream::iter([Err(Error::PermissionDenied)]), &mut None).await;
    assert_eq!(error, Err(Error::PermissionDenied));
}

#[tokio::test]
async fn pending_reply_observes_caller_and_shutdown() {
    let (send, receive) = oneshot::channel::<Result<(), Error>>();
    let stop = CancellationToken::new();
    let request = RequestContext::new(owner(1), Instant::now() + Duration::from_secs(20), &|| true);
    assert_eq!(wait(request, &stop, receive).await, Err(Error::Cancelled));
    drop(send);

    let (_send, receive) = oneshot::channel::<Result<(), Error>>();
    stop.cancel();
    assert_eq!(
        wait(self::request(1), &stop, receive).await,
        Err(Error::Cancelled)
    );
}

#[test]
fn maps_smb_errors_to_domain_errors() {
    for (code, expected) in [
        (Status::U32_LOGON_FAILURE, Error::AuthenticationFailed),
        (Status::U32_ACCESS_DENIED, Error::PermissionDenied),
        (Status::U32_BAD_NETWORK_NAME, Error::NotFound),
        (Status::U32_OBJECT_NAME_NOT_FOUND, Error::NotFound),
        (Status::U32_PATH_NOT_COVERED, Error::Unsupported),
        (Status::U32_BUFFER_TOO_SMALL, Error::ResourceExhausted),
        (Status::U32_IO_TIMEOUT, Error::DeadlineExceeded),
        (Status::U32_CANCELLED, Error::Cancelled),
        (u32::MAX, Error::Unavailable),
    ] {
        assert_eq!(
            smb_error(smb::Error::UnexpectedMessageStatus(code)),
            expected
        );
    }
    assert!(matches!(
        directory_record(Err(smb::Error::UnexpectedMessageStatus(
            Status::U32_NO_MORE_FILES
        ))),
        Ok(Record::End)
    ));
    assert_eq!(smb_error(smb::Error::ConnectionStopped), Error::Unavailable);
}
