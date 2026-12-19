// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use termera_domain::{Session, SessionId};
use termera_protocols::ssh::{PasswordTerminal, PromptPin};
use termera_session::{ConnectMode, Connector, PtySize};

fn session(saved: &ConnectionProfile) -> Session {
    Session {
        id: SessionId::new(1).unwrap(),
        owner: owner(1),
        connection_id: saved.id(),
        capability: Capability::Terminal,
        state: SessionState::Connecting,
    }
}

#[tokio::test]
async fn one_shot_login_binds_owner_profile_pin_and_resizable_terminal() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    let saved = profile(server.address, None);
    let user = session(&saved);
    let login = |pin, secret: &str| {
        PasswordTerminal::new(user.owner, &saved, h.trust.clone(), USER, secret, pin).unwrap()
    };
    let connector = login(PromptPin::TrustNew(server.pin), PASSWORD);
    let other = Session {
        owner: owner(2),
        ..user
    };
    assert!(matches!(
        connector
            .connect_terminal(other, &saved, ConnectMode::Start)
            .await,
        Err(Error::NotFound)
    ));
    let edited = profile(server.address, Some(secret_id(2)));
    assert!(matches!(
        connector
            .connect_terminal(user, &edited, ConnectMode::Start)
            .await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        connector
            .connect_terminal(user, &saved, ConnectMode::Resume)
            .await,
        Err(Error::Unsupported)
    ));
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 0);
    let mut transport = connector
        .connect_terminal(user, &saved, ConnectMode::Start)
        .await
        .unwrap();
    assert_eq!(
        h.trust
            .trusted_host_key(request(user.owner), &endpoint(server.address))
            .await
            .unwrap(),
        Some(server.pin)
    );
    let text = "一次提交中文🎉".as_bytes();
    timeout(TEST_TIMEOUT, async {
        transport.io.write_all(text).await.unwrap();
        let mut echo = vec![0; text.len()];
        transport.io.read_exact(&mut echo).await.unwrap();
        assert_eq!(echo, text);
        transport.resize_pty.as_ref().unwrap()(PtySize {
            columns: 48,
            rows: 16,
            width_px: 480,
            height_px: 320,
        })
        .await
        .unwrap();
        let expected = b"\r\npty:48,16,480,320\r\n";
        let mut actual = [0; 21];
        transport
            .io
            .read_exact(&mut actual[..expected.len()])
            .await
            .unwrap();
        assert_eq!(&actual[..expected.len()], expected);
    })
    .await
    .unwrap();
    drop(transport);
    assert!(matches!(
        connector
            .connect_terminal(user, &saved, ConnectMode::Start)
            .await,
        Err(Error::AuthenticationFailed)
    ));
    let retry = login(PromptPin::Saved(server.pin), WRONG_PASSWORD);
    assert!(matches!(
        retry
            .connect_terminal(user, &saved, ConnectMode::Start)
            .await,
        Err(Error::AuthenticationFailed)
    ));
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn changed_removed_or_unconfirmed_key_never_receives_a_password() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    let saved = profile(server.address, None);
    let user = session(&saved);
    let login = |pin| {
        PasswordTerminal::new(user.owner, &saved, h.trust.clone(), USER, PASSWORD, pin).unwrap()
    };
    let wrong = [1; 32];
    for (pin, expected) in [
        (PromptPin::TrustNew(wrong), Error::SshHostKeyChanged),
        (PromptPin::Saved(server.pin), Error::SshHostUnknown),
    ] {
        assert_eq!(
            login(pin)
                .connect_terminal(user, &saved, ConnectMode::Start)
                .await
                .err(),
            Some(expected)
        );
    }
    assert_eq!(
        h.trust
            .trusted_host_key(request(user.owner), &endpoint(server.address))
            .await
            .unwrap(),
        None
    );
    h.trust(server.address, wrong).await;
    // Different stored pin, concurrent first-use CAS loss, and a changed key
    // on the wire even though the prompt matches the current store.
    for pin in [
        PromptPin::Saved(server.pin),
        PromptPin::TrustNew(server.pin),
        PromptPin::Saved(wrong),
    ] {
        assert!(matches!(
            login(pin)
                .connect_terminal(user, &saved, ConnectMode::Start)
                .await,
            Err(Error::SshHostKeyChanged)
        ));
    }
    assert_eq!(
        h.trust
            .trusted_host_key(request(user.owner), &endpoint(server.address))
            .await
            .unwrap(),
        Some(wrong)
    );
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn dropping_a_pending_probe_closes_the_socket_without_replaying_or_trusting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let saved = profile(address, None);
    let user = session(&saved);
    let h = Harness::new();
    let connector = PasswordTerminal::new(
        user.owner,
        &saved,
        h.trust.clone(),
        USER,
        PASSWORD,
        PromptPin::TrustNew([0; 32]),
    )
    .unwrap();
    let mut pending = connector.connect_terminal(user, &saved, ConnectMode::Start);
    let (mut socket, _) = tokio::select! {
        _ = &mut pending => panic!("probe completed without handshake"),
        accepted = timeout(TEST_TIMEOUT, listener.accept()) => accepted.unwrap().unwrap(),
    };
    drop(pending);
    timeout(TEST_TIMEOUT, socket.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        h.trust
            .trusted_host_key(request(user.owner), &endpoint(address))
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        connector
            .connect_terminal(user, &saved, ConnectMode::Start)
            .await,
        Err(Error::AuthenticationFailed)
    ));
}

#[tokio::test]
async fn password_file_mount_opens_multiple_channels_without_retaining_credentials() {
    let server = Server::start_with_sftp().await;
    let h = Harness::new();
    let saved = profile(server.address, None);
    let login = || {
        PasswordTerminal::new(
            owner(1),
            &saved,
            h.trust.clone(),
            USER,
            PASSWORD,
            PromptPin::TrustNew(server.pin),
        )
        .unwrap()
    };
    let stop = CancellationToken::new();
    let files = login().open_files(&stop).await.unwrap();
    let root = FilePath::default();
    let path = root.join(FileName::new("entry-0").unwrap());
    let limit = NonZeroU32::new(10).unwrap();
    assert_eq!(
        files.read_range(request(owner(2)), &path, 0, limit).await,
        Err(Error::NotFound)
    );
    let mut directory = files
        .open_directory(request(owner(1)), &root)
        .await
        .unwrap();
    assert!(
        directory
            .next_page(request(owner(1)))
            .await
            .unwrap()
            .has_more
    );
    assert_eq!(
        files
            .read_range(request(owner(1)), &path, 0, limit)
            .await
            .unwrap(),
        sftp_file_range(0, 10)
    );
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 1);
    server.cut_network().await;
    assert!(
        files
            .read_range(request(owner(1)), &path, 0, limit)
            .await
            .is_err()
    );
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 1);
    stop.cancel();
    assert_eq!(
        files.read_range(request(owner(1)), &path, 0, limit).await,
        Err(Error::Cancelled)
    );
    assert!(matches!(
        login().open_files(&stop).await,
        Err(Error::Cancelled)
    ));
}
