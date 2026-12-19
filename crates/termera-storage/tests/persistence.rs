// SPDX-License-Identifier: GPL-3.0-only

use std::{
    fs,
    num::NonZeroU16,
    time::{Duration, Instant},
};

use tempfile::tempdir;
use termera_domain::{
    ConnectionId, ConnectionProfile, ConnectionTarget, Error, LocalePreference, Owner,
    RequestContext, SecretRef, Store, TenantId, UserId,
};
use termera_security::Passphrase;
use termera_storage::{
    RecentConnection, SavedWorkspace, SqliteStore, decrypt_configuration, encrypt_configuration,
};
use tokio::runtime::Handle;

fn owner(tenant: u128, user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(tenant).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(tenant: u128, user: u128) -> RequestContext<'static> {
    RequestContext::new(
        owner(tenant, user),
        Instant::now() + Duration::from_secs(10),
        &|| false,
    )
}

fn profile(id: u128, name: &str, credential: Option<SecretRef>) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(id).unwrap(),
        name.into(),
        ConnectionTarget::Ssh {
            host: "2001:db8::1".into(),
            port: NonZeroU16::new(2222).unwrap(),
            username: Some("operator".into()),
        },
        credential,
    )
    .unwrap()
}

#[tokio::test]
async fn scoped_data_survives_reopen() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("config.sqlite3");
    let profile = profile(u128::MAX, "生产服务", Some(SecretRef::new(100).unwrap()));
    let id = profile.id();
    let locale = LocalePreference::explicit("zh-Hans").unwrap();
    let workspace = SavedWorkspace::new("On call".into(), vec![id, id]).unwrap();
    let recent = RecentConnection {
        profile: id,
        opened_at_unix_seconds: 23,
    };
    {
        let store = SqliteStore::open(&path, Handle::current()).unwrap();
        store
            .save_connection(request(1, 1), profile.clone())
            .await
            .unwrap();
        store
            .save_locale_preference(request(1, 1), locale.clone())
            .await
            .unwrap();
        store
            .save_workspace(request(1, 1), workspace.clone())
            .await
            .unwrap();
        store
            .record_connection_opened(request(1, 1), recent)
            .await
            .unwrap();
        store
            .record_connection_opened(
                request(1, 1),
                RecentConnection {
                    opened_at_unix_seconds: 8,
                    ..recent
                },
            )
            .await
            .unwrap();
    }

    let store = SqliteStore::open(&path, Handle::current()).unwrap();
    assert_eq!(
        store.list_connections(request(1, 1)).await.unwrap(),
        vec![profile]
    );
    assert_eq!(
        store.locale_preference(request(1, 1)).await.unwrap(),
        locale
    );
    assert_eq!(
        store.workspaces(request(1, 1)).await.unwrap(),
        vec![workspace.clone()]
    );
    assert_eq!(
        store.recent_connections(request(1, 1)).await.unwrap(),
        vec![recent]
    );
    for (tenant, user) in [(2, 1), (1, 2)] {
        assert_eq!(
            store.connection(request(tenant, user), id).await,
            Err(Error::NotFound)
        );
        assert_eq!(
            store
                .locale_preference(request(tenant, user))
                .await
                .unwrap()
                .tag(),
            None
        );
        assert!(
            store
                .workspaces(request(tenant, user))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .recent_connections(request(tenant, user))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .save_workspace(request(tenant, user), workspace.clone())
                .await,
            Err(Error::NotFound)
        );
    }

    store
        .save_locale_preference(request(1, 1), LocalePreference::default())
        .await
        .unwrap();
    assert_eq!(
        store.locale_preference(request(1, 1)).await.unwrap().tag(),
        None
    );
    assert!(fs::read(path).unwrap().starts_with(b"SQLite format 3\0"));
}

#[tokio::test]
async fn archive_conflicts_and_invalid_versions_leave_existing_data_intact() {
    let source = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let destination = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let new = profile(1, "New connection", None);
    let original = profile(2, "Local edit", Some(SecretRef::new(25).unwrap()));
    source
        .save_connection(request(1, 1), new.clone())
        .await
        .unwrap();
    source
        .save_connection(request(1, 1), profile(2, "Imported edit", None))
        .await
        .unwrap();
    destination
        .save_connection(request(1, 1), original.clone())
        .await
        .unwrap();

    let data = source.export_configuration(request(1, 1)).await.unwrap();
    assert_eq!(
        destination
            .import_configuration(request(1, 1), data.clone())
            .await,
        Err(Error::Conflict),
    );
    assert_eq!(
        destination.list_connections(request(1, 1)).await.unwrap(),
        vec![original.clone()],
    );

    let mut encoded: serde_json::Value = serde_json::from_slice(&data).unwrap();
    encoded["version"] = serde_json::json!(3);
    assert_eq!(
        destination
            .import_configuration(request(1, 1), serde_json::to_vec(&encoded).unwrap())
            .await,
        Err(Error::Unsupported),
    );
    encoded["version"] = serde_json::json!(1);
    encoded["connections"][0]["credential"] = serde_json::json!("unrecognized-data");
    assert_eq!(
        destination
            .import_configuration(request(1, 1), serde_json::to_vec(&encoded).unwrap())
            .await,
        Err(Error::InvalidInput),
    );
    assert_eq!(
        destination.list_connections(request(1, 1)).await.unwrap(),
        vec![original]
    );
}

#[tokio::test]
async fn encrypted_archive_round_trips_metadata_and_strips_credential_references() {
    let source = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let target = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let reference = SecretRef::new(123).unwrap();
    let original = profile(1, "Fixture deployment", Some(reference));
    let locale = LocalePreference::explicit("zh-Hans").unwrap();
    let workspace = SavedWorkspace::new("Deployment".into(), vec![original.id()]).unwrap();
    source
        .save_connection(request(1, 1), original.clone())
        .await
        .unwrap();
    source
        .save_locale_preference(request(1, 1), locale.clone())
        .await
        .unwrap();
    source
        .save_workspace(request(1, 1), workspace.clone())
        .await
        .unwrap();

    let data = source.export_configuration(request(1, 1)).await.unwrap();
    assert!(!String::from_utf8_lossy(&data).contains(&reference.to_string()));
    let (encrypted, decoded) = tokio::task::spawn_blocking(move || {
        let passphrase = Passphrase::new("fixture-only test passphrase".into()).unwrap();
        let encrypted = encrypt_configuration(&data, &passphrase).unwrap();
        let decoded = decrypt_configuration(&encrypted, &passphrase).unwrap();
        (encrypted, decoded)
    })
    .await
    .unwrap();
    assert!(encrypted.starts_with(b"age-encryption.org/v1\n"));
    assert!(
        !encrypted
            .windows(original.name().len())
            .any(|bytes| bytes == original.name().as_bytes())
    );
    target
        .import_configuration(request(2, 2), decoded)
        .await
        .unwrap();
    let copied = target
        .connection(request(2, 2), original.id())
        .await
        .unwrap();
    assert_eq!(copied.name(), original.name());
    assert_eq!(copied.target(), original.target());
    assert_eq!(copied.credential(), None);
    assert_eq!(
        target.locale_preference(request(2, 2)).await.unwrap(),
        locale
    );
    assert_eq!(
        target.workspaces(request(2, 2)).await.unwrap(),
        vec![workspace]
    );
    assert!(
        target
            .list_connections(request(1, 1))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn cancellation_and_expired_deadlines_prevent_writes() {
    let store = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let cancelled = RequestContext::new(
        owner(1, 1),
        Instant::now() + Duration::from_secs(1),
        &|| true,
    );
    let expired = RequestContext::new(owner(1, 1), Instant::now(), &|| false);
    assert_eq!(
        store
            .save_connection(cancelled, profile(1, "Cancelled", None))
            .await,
        Err(Error::Cancelled),
    );
    assert_eq!(
        store
            .save_connection(expired, profile(2, "Expired", None))
            .await,
        Err(Error::DeadlineExceeded),
    );
    assert!(
        store
            .list_connections(request(1, 1))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn remote_file_targets_survive_a_reopen_without_losing_fields() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("config.sqlite3");
    let port = NonZeroU16::new(21).unwrap();
    let targets = [
        ConnectionTarget::Ftp {
            host: "ftp.example".into(),
            port,
            username: "operator".into(),
            explicit_tls: true,
        },
        ConnectionTarget::Ftp {
            host: "legacy.example".into(),
            port,
            username: "anonymous".into(),
            explicit_tls: false,
        },
        ConnectionTarget::WebDav {
            url: "https://dav.example/remote.php/dav/files/me/".into(),
            username: "operator".into(),
        },
        ConnectionTarget::Rdp {
            host: "rdp.example".into(),
            port: NonZeroU16::new(3389).unwrap(),
            username: "operator".into(),
            domain: "EXAMPLE".into(),
        },
        ConnectionTarget::Spice {
            host: "spice.example".into(),
            port: NonZeroU16::new(5930).unwrap(),
        },
        ConnectionTarget::X11 {
            host: "ssh.example".into(),
            port: NonZeroU16::new(2222).unwrap(),
            username: Some("operator".into()),
        },
        ConnectionTarget::S3 {
            endpoint: "https://s3.example:9000".into(),
            region: "eu-west-2".into(),
            bucket: "backups".into(),
            prefix: "logs/2026".into(),
            access_key: "termera-test-access-key".into(),
        },
    ];
    let profiles: Vec<_> = targets
        .into_iter()
        .enumerate()
        .map(|(index, target)| {
            ConnectionProfile::new(
                ConnectionId::new(index as u128 + 1).unwrap(),
                format!("Remote {index}"),
                target,
                Some(SecretRef::new(index as u128 + 10).unwrap()),
            )
            .unwrap()
        })
        .collect();
    {
        let store = SqliteStore::open(&path, Handle::current()).unwrap();
        for profile in &profiles {
            store
                .save_connection(request(1, 1), profile.clone())
                .await
                .unwrap();
        }
    }
    let store = SqliteStore::open(&path, Handle::current()).unwrap();
    let restored = store.list_connections(request(1, 1)).await.unwrap();
    assert_eq!(restored.len(), profiles.len());
    for profile in &profiles {
        let restarted = restored
            .iter()
            .find(|item| item.id() == profile.id())
            .unwrap();
        assert_eq!(restarted, profile);
    }
    assert_eq!(
        store.list_connections(request(1, 2)).await.unwrap().len(),
        0
    );
}

#[tokio::test]
async fn reviewed_pins_are_owner_scoped_and_removal_fails_after_rotation() {
    use termera_domain::{HostKeyStore, SshEndpoint};
    let store = SqliteStore::open(":memory:", Handle::current()).unwrap();
    let endpoint = |port| SshEndpoint::new("Demo.Example", NonZeroU16::new(port).unwrap()).unwrap();
    for (tenant, user, port, key) in [(1, 1, 2222, 3), (1, 2, 22, 4), (2, 1, 22, 5), (1, 1, 22, 6)]
    {
        store
            .set_trusted_host_key(
                request(tenant, user),
                &endpoint(port),
                None,
                Some([key; 32]),
            )
            .await
            .unwrap();
    }
    let snapshot = store.trusted_hosts(request(1, 1)).await.unwrap();
    assert_eq!(
        snapshot,
        [(endpoint(22), [6; 32]), (endpoint(2222), [3; 32])]
    );
    let (host, pin) = &snapshot[0];
    store
        .set_trusted_host_key(request(1, 1), host, Some(*pin), Some([7; 32]))
        .await
        .unwrap();
    assert_eq!(
        store
            .set_trusted_host_key(request(1, 1), host, Some(*pin), None)
            .await,
        Err(Error::Conflict)
    );
    store
        .set_trusted_host_key(request(1, 1), &snapshot[1].0, Some(snapshot[1].1), None)
        .await
        .unwrap();
    assert_eq!(
        store.trusted_hosts(request(1, 1)).await.unwrap(),
        [(endpoint(22), [7; 32])]
    );
    assert_eq!(
        store.trusted_hosts(request(1, 2)).await.unwrap(),
        [(endpoint(22), [4; 32])]
    );
}
