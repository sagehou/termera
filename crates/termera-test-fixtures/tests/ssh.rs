// SPDX-License-Identifier: GPL-3.0-only

#[path = "ssh/server.rs"]
mod server;

use std::{
    net::SocketAddr,
    num::NonZeroU16,
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

use russh::keys::ssh_key::LineEnding;
use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Error,
    HostKeyStore, Owner, RequestContext, SecretRef, SessionProvider, SessionState, SshEndpoint,
    SshFingerprint, TenantId, UserId,
};
use termera_protocols::ssh::{
    Authentication, Challenge, ChallengeResponder, JumpHost, SshOptions, SshProvider, TunnelMode,
    format_fingerprint, inspect_host_key, parse_fingerprint,
};
use termera_security::{SecretBytes, SecretStore};
use termera_session::{SessionManager, SessionPolicy, StateStream};
use termera_storage::SqliteStore;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Handle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use server::{CHALLENGE, PASSWORD, Server, USER, key};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);
const PAYLOAD: &[u8] = b"fixture payload";
const WRONG_PASSWORD: &str = "incorrect-fixture-password";

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + TEST_TIMEOUT, &|| false)
}

fn secret_id(id: u128) -> SecretRef {
    SecretRef::new(id).unwrap()
}

fn endpoint(address: SocketAddr) -> SshEndpoint {
    SshEndpoint::new(
        &address.ip().to_string(),
        NonZeroU16::new(address.port()).unwrap(),
    )
    .unwrap()
}

fn profile(address: SocketAddr, reference: Option<SecretRef>) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(u128::from(address.port())).unwrap(),
        "Disposable SSH".to_owned(),
        ConnectionTarget::Ssh {
            host: address.ip().to_string(),
            port: NonZeroU16::new(address.port()).unwrap(),
            username: Some(USER.to_owned()),
        },
        reference,
    )
    .unwrap()
}

#[derive(Default)]
struct Vault {
    entries: Mutex<Vec<(Owner, SecretRef, SecretBytes)>>,
}

impl SecretStore for Vault {
    fn read(&self, owner: Owner, id: SecretRef) -> Result<SecretBytes, Error> {
        let entries = self.entries.lock().unwrap();
        let (_, _, value) = entries
            .iter()
            .find(|entry| (entry.0, entry.1) == (owner, id))
            .ok_or(Error::NotFound)?;
        SecretBytes::new(value.as_bytes().to_vec())
    }

    fn write(&self, owner: Owner, id: SecretRef, secret: &SecretBytes) -> Result<(), Error> {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|entry| (entry.0, entry.1) != (owner, id));
        entries.push((owner, id, SecretBytes::new(secret.as_bytes().to_vec())?));
        Ok(())
    }

    fn delete(&self, owner: Owner, id: SecretRef) -> Result<(), Error> {
        self.entries
            .lock()
            .unwrap()
            .retain(|entry| (entry.0, entry.1) != (owner, id));
        Ok(())
    }
}

struct Harness {
    trust: Arc<SqliteStore>,
    vault: Arc<Vault>,
    provider: SshProvider,
    stop: CancellationToken,
}

impl Harness {
    fn new() -> Self {
        let trust = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
        let vault = Arc::new(Vault::default());
        let provider = SshProvider::new(trust.clone(), vault.clone());
        Self {
            trust,
            vault,
            provider,
            stop: CancellationToken::new(),
        }
    }

    async fn trust(&self, address: SocketAddr, pin: SshFingerprint) {
        self.trust
            .set_trusted_host_key(request(owner(1)), &endpoint(address), None, Some(pin))
            .await
            .unwrap();
    }

    fn credential(&self, id: u128, value: impl AsRef<[u8]>) -> SecretRef {
        let id = secret_id(id);
        self.vault
            .write(
                owner(1),
                id,
                &SecretBytes::new(value.as_ref().to_vec()).unwrap(),
            )
            .unwrap();
        id
    }
}

async fn expect_echo(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) {
    timeout(TEST_TIMEOUT, async {
        stream.write_all(PAYLOAD).await.unwrap();
        let mut received = [0; PAYLOAD.len()];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, PAYLOAD);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unknown_and_changed_host_keys_stop_before_credentials() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    let options = SshOptions::default();
    let id = h.credential(1, PASSWORD);
    let profile = profile(server.address, Some(id));
    let host = endpoint(server.address);
    let wrong = [5; 32];
    let connect = || h.provider.connect(owner(1), &profile, &options, &h.stop);
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
    let observed = inspect_host_key(&host, &h.stop).await.unwrap();
    assert_eq!(observed, server.pin);
    assert_eq!(
        parse_fingerprint(&format_fingerprint(observed)),
        Ok(observed)
    );
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
    h.trust(server.address, wrong).await;
    assert_eq!(connect().await.err(), Some(Error::SshHostKeyChanged));
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 0);
    assert_eq!(
        h.trust
            .trusted_host_key(request(owner(2)), &host)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        h.trust
            .set_trusted_host_key(request(owner(1)), &host, None, Some(server.pin))
            .await,
        Err(Error::Conflict)
    );
    h.trust
        .set_trusted_host_key(request(owner(1)), &host, Some(wrong), Some(server.pin))
        .await
        .unwrap();
    let mut shell = connect().await.unwrap().open_shell(&h.stop).await.unwrap();
    expect_echo(&mut shell).await;
    h.trust
        .set_trusted_host_key(request(owner(1)), &host, Some(server.pin), None)
        .await
        .unwrap();
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
}

#[tokio::test]
async fn rejected_password_and_encrypted_private_key_use_vault_references() {
    let key = key();
    let server = Server::start(Some(key.public_key().clone()), None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let password = profile(server.address, Some(h.credential(1, WRONG_PASSWORD)));
    let verdict = h
        .provider
        .connect(owner(1), &password, &SshOptions::default(), &h.stop)
        .await;
    assert_eq!(verdict.err(), Some(Error::AuthenticationFailed));
    let passphrase = "disposable-key-passphrase";
    let encrypted_key = key
        .encrypt(&mut rand::rng(), passphrase)
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    let profile = profile(
        server.address,
        Some(h.credential(2, encrypted_key.as_bytes())),
    );
    let auth = Authentication::Key {
        passphrase: Some(h.credential(3, passphrase)),
    };
    let options = SshOptions {
        auth,
        ..Default::default()
    };
    let connection = h
        .provider
        .connect(owner(1), &profile, &options, &h.stop)
        .await
        .unwrap();
    let mut sftp_transport = connection.open_sftp(&h.stop).await.unwrap();
    expect_echo(&mut sftp_transport).await;
    let wrong = SshOptions {
        auth: Authentication::Key {
            passphrase: Some(secret_id(1)),
        },
        ..Default::default()
    };
    let denied = h
        .provider
        .connect(owner(1), &profile, &wrong, &h.stop)
        .await;
    assert_eq!(denied.err(), Some(Error::AuthenticationFailed));
}

#[tokio::test]
async fn authentication_and_channel_payloads_stay_out_of_debug_logs() {
    use std::sync::atomic::AtomicBool;

    struct Logs(AtomicBool);
    impl log::Log for Logs {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            let message = record.args().to_string();
            if [
                PASSWORD,
                WRONG_PASSWORD,
                CHALLENGE,
                "BEGIN OPENSSH PRIVATE KEY",
                "fixture payload",
            ]
            .iter()
            .any(|value| message.contains(value))
            {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        fn flush(&self) {}
    }
    static LOGS: Logs = Logs(AtomicBool::new(false));
    log::set_logger(&LOGS).unwrap();
    log::set_max_level(log::LevelFilter::Debug);

    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let password = h.credential(1, PASSWORD);
    let profile = profile(server.address, Some(password));
    let mut shell = h
        .provider
        .connect(owner(1), &profile, &SshOptions::default(), &h.stop)
        .await
        .unwrap()
        .open_shell(&h.stop)
        .await
        .unwrap();
    expect_echo(&mut shell).await;
    let options = SshOptions {
        auth: Authentication::KeyboardInteractive(Arc::new(Responder(CHALLENGE))),
        ..Default::default()
    };
    h.provider
        .connect(owner(1), &profile, &options, &h.stop)
        .await
        .unwrap();
    assert!(!LOGS.0.load(Ordering::Relaxed));
}

struct Responder(&'static str);

impl ChallengeResponder for Responder {
    fn respond(
        &self,
        scope: Owner,
        challenge: Challenge,
    ) -> CapabilityFuture<'_, Vec<SecretBytes>> {
        Box::pin(async move {
            assert_eq!(scope, owner(1));
            assert_eq!(challenge.prompts.len(), 1);
            assert_eq!(challenge.prompts[0].label, "Code");
            assert!(!challenge.prompts[0].echo);
            Ok(vec![SecretBytes::new(self.0.as_bytes().to_vec())?])
        })
    }
}

#[tokio::test]
async fn keyboard_interactive_returns_success_and_failure() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, None);
    for (code, expected) in [
        (CHALLENGE, None),
        ("incorrect-fixture-code", Some(Error::AuthenticationFailed)),
    ] {
        let options = SshOptions {
            auth: Authentication::KeyboardInteractive(Arc::new(Responder(code))),
            ..Default::default()
        };
        let outcome = h
            .provider
            .connect(owner(1), &profile, &options, &h.stop)
            .await;
        assert_eq!(outcome.err(), expected);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn openssh_agent_uses_the_selected_session_bound_key() {
    use russh::keys::{HashAlg, agent::client::AgentClient};
    use std::process::{Child, Command, Stdio};
    struct Agent(Child);
    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("agent");
    let _agent = Agent(
        Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut agent = timeout(TEST_TIMEOUT, async {
        loop {
            if let Ok(agent) = AgentClient::connect_uds(&socket).await {
                break agent;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let key = key();
    let public_key = key.public_key().clone();
    agent.add_identity(&key, &[]).await.unwrap();
    let pin = parse_fingerprint(&public_key.fingerprint(HashAlg::Sha256).to_string()).unwrap();
    assert_eq!(pin, server::fingerprint(&public_key));
    let server = Server::start(Some(public_key), None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, None);
    let options = SshOptions {
        auth: Authentication::Agent {
            fingerprint: pin,
            socket: Some(socket),
        },
        ..Default::default()
    };
    let mut shell = h
        .provider
        .connect(owner(1), &profile, &options, &h.stop)
        .await
        .unwrap()
        .open_shell(&h.stop)
        .await
        .unwrap();
    expect_echo(&mut shell).await;
}

#[tokio::test]
async fn authenticated_jump_host_connects_only_to_a_pinned_destination() {
    let target = Server::start(None, None).await;
    let jump = Server::start(None, Some(target.address)).await;
    let h = Harness::new();
    let password = h.credential(1, PASSWORD);
    h.trust(jump.address, jump.pin).await;
    let profile_target = profile(target.address, Some(password));
    let options = SshOptions {
        jumps: vec![JumpHost {
            profile: profile(jump.address, Some(password)),
            auth: Authentication::Password,
        }],
        ..Default::default()
    };
    let connect = || {
        h.provider
            .connect(owner(1), &profile_target, &options, &h.stop)
    };
    assert_eq!(connect().await.err(), Some(Error::SshHostUnknown));
    assert_eq!(jump.authenticated_passwords.load(Ordering::Relaxed), 0);
    h.trust(target.address, target.pin).await;
    let mut shell = connect().await.unwrap().open_shell(&h.stop).await.unwrap();
    expect_echo(&mut shell).await;
    assert_eq!(jump.forwarded_connections.load(Ordering::Relaxed), 1);
    assert_eq!(target.authenticated_passwords.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn local_remote_and_dynamic_tunnels_relay_bytes_and_close_on_request() {
    let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_address = echo.local_addr().unwrap();
    let echo_tasks = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut socket, _) = echo.accept().await.unwrap();
            let mut input = [0; PAYLOAD.len()];
            socket.read_exact(&mut input).await.unwrap();
            socket.write_all(&input).await.unwrap();
        }
    });
    let server = Server::start(None, Some(echo_address)).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, Some(h.credential(1, PASSWORD)));
    let options = SshOptions::default();
    for (mode, dynamic) in [
        (
            TunnelMode::Local {
                port: 0,
                destination: endpoint(echo_address),
            },
            false,
        ),
        (
            TunnelMode::Remote {
                port: 0,
                destination: echo_address,
            },
            false,
        ),
        (TunnelMode::Dynamic { port: 0 }, true),
    ] {
        let tunnel = h
            .provider
            .connect(owner(1), &profile, &options, &h.stop)
            .await
            .unwrap()
            .forward(mode, &h.stop)
            .await
            .unwrap();
        let address = tunnel.address();
        let mut socket = timeout(TEST_TIMEOUT, TcpStream::connect(address))
            .await
            .unwrap()
            .unwrap();
        if dynamic {
            timeout(TEST_TIMEOUT, async {
                socket.write_all(&[5, 1, 0]).await.unwrap();
                let mut method = [0; 2];
                socket.read_exact(&mut method).await.unwrap();
                assert_eq!(method, [5, 0]);
                socket
                    .write_all(b"\x05\x01\x00\x03\x09localhost")
                    .await
                    .unwrap();
                socket.write_u16(echo_address.port()).await.unwrap();
                let mut reply = [0; 10];
                socket.read_exact(&mut reply).await.unwrap();
                assert_eq!(&reply[..4], &[5, 0, 0, 1]);
            })
            .await
            .unwrap();
        }
        expect_echo(&mut socket).await;
        tunnel.close().await.unwrap();
        assert!(TcpStream::connect(address).await.is_err());
    }
    timeout(TEST_TIMEOUT, echo_tasks).await.unwrap().unwrap();
    assert_eq!(server.forwarded_connections.load(Ordering::Relaxed), 2);
}

async fn await_state(
    states: &mut StateStream,
    check: impl Fn(SessionState) -> bool,
) -> SessionState {
    timeout(TEST_TIMEOUT, async {
        if check(states.current().state) {
            return states.current().state;
        }
        loop {
            let state = states.recv().await.unwrap().state;
            if check(state) {
                return state;
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn network_loss_requires_a_fresh_session_without_replaying_input() {
    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let profile = profile(server.address, Some(h.credential(1, PASSWORD)));
    let manager = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(h.provider.connector(|_, _| Ok(SshOptions::default()))),
        SessionPolicy {
            retry_delay: Duration::from_millis(10),
            ..Default::default()
        },
    ));
    let app = termera_native::Application::new(h.trust.clone(), manager.clone());
    let profile_id = profile.id();
    app.save_connection(request(owner(1)), profile)
        .await
        .unwrap();
    let first = app
        .open_session(request(owner(1)), profile_id, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut first = manager.subscribe(owner(1), first).unwrap();
    await_state(&mut first.state, |state| state == SessionState::Active).await;
    let old_id = first.state.current().session_id;
    manager.send_input(owner(1), old_id, PAYLOAD).unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, first.output.recv())
            .await
            .unwrap()
            .unwrap()
            .bytes(),
        PAYLOAD
    );
    server.cut_network().await;
    assert_eq!(
        await_state(&mut first.state, |state| matches!(
            state,
            SessionState::Failed(_)
        ))
        .await,
        SessionState::Failed(Error::Unsupported)
    );
    let new_id = app
        .open_session(request(owner(1)), profile_id, Capability::Terminal)
        .await
        .unwrap()
        .id;
    assert_ne!(old_id, new_id);
    let mut second = manager.subscribe(owner(1), new_id).unwrap();
    await_state(&mut second.state, |state| state == SessionState::Active).await;
    manager.send_input(owner(1), new_id, b"fresh").unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, second.output.recv())
            .await
            .unwrap()
            .unwrap()
            .bytes(),
        b"fresh"
    );
    manager.shutdown().await.unwrap();
}

#[cfg(feature = "terminal-runtime")]
#[tokio::test]
async fn ssh_output_keeps_its_terminal_and_style_through_detachment() {
    use termera_terminal::{TerminalInput, TerminalRuntime};

    let server = Server::start(None, None).await;
    let h = Harness::new();
    h.trust(server.address, server.pin).await;
    let runtime = TerminalRuntime::new().unwrap();
    let ssh = Arc::new(h.provider.connector(|_, _| Ok(SshOptions::default())));
    let manager = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(runtime.connector(ssh)),
        SessionPolicy::default(),
    ));
    let app = termera_native::Application::new(h.trust.clone(), manager.clone());
    let profile = profile(server.address, Some(h.credential(1, PASSWORD)));
    let profile_id = profile.id();
    app.save_connection(request(owner(1)), profile)
        .await
        .unwrap();
    let id = app
        .open_session(request(owner(1)), profile_id, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut state = manager.subscribe(owner(1), id).unwrap().state;
    await_state(&mut state, |state| state == SessionState::Active).await;
    let first_view = runtime.attach(owner(1), id).unwrap();
    drop(first_view);
    manager
        .send_input(owner(1), id, b"\x1b[38;2;7;8;9m")
        .unwrap();
    // Wait for the echoed escape sequence to go through the raw output path.
    let mut output = manager.subscribe(owner(1), id).unwrap().output;
    // The marker also ensures the latest viewport is caused by this connection.
    manager.send_input(owner(1), id, b"|").unwrap();
    timeout(TEST_TIMEOUT, async {
        while !output.recv().await.unwrap().bytes().contains(&b'|') {}
    })
    .await
    .unwrap();
    runtime
        .input(owner(1), id, TerminalInput::Commit("界".into()))
        .await
        .unwrap();
    let mut view = runtime.attach(owner(1), id).unwrap();
    timeout(TEST_TIMEOUT, async {
        loop {
            if let Some(frame) = view.borrow_and_update().as_ref()
                && let Some(glyph) = frame.rows[0].glyphs.iter().find(|glyph| glyph.text == "界")
            {
                assert_eq!((glyph.column, glyph.width, glyph.color), (1, 2, [7, 8, 9]));
                break;
            }
            view.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    runtime
        .input(
            owner(1),
            id,
            TerminalInput::Resize {
                columns: 96,
                rows: 32,
            },
        )
        .await
        .unwrap();
    timeout(TEST_TIMEOUT, async {
        let mut seen = Vec::new();
        while !seen.ends_with(b"\r\npty:96,32,864,576\r\n") {
            seen.extend_from_slice(output.recv().await.unwrap().bytes());
            assert!(seen.len() <= 4096);
        }
    })
    .await
    .unwrap();
    assert_eq!(server.authenticated_passwords.load(Ordering::Relaxed), 1);
    manager.shutdown().await.unwrap();
    runtime.shutdown().unwrap();
}

#[tokio::test]
async fn cancellation_and_timeout_release_a_socket_during_key_exchange() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let h = Harness::new();
    h.trust(address, [1; 32]).await;
    let profile = profile(address, Some(h.credential(1, PASSWORD)));
    let provider = h.provider.clone();
    let stop = h.stop.clone();
    let first_profile = profile.clone();
    let connecting = tokio::spawn(async move {
        provider
            .connect(owner(1), &first_profile, &SshOptions::default(), &stop)
            .await
            .err()
    });
    let (mut stalled, _) = timeout(TEST_TIMEOUT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    stalled.write_all(b"SSH-2.0-disposable\r\n").await.unwrap();
    let mut prefix = [0; 64];
    timeout(TEST_TIMEOUT, stalled.read_exact(&mut prefix))
        .await
        .unwrap()
        .unwrap();
    h.stop.cancel();
    assert_eq!(connecting.await.unwrap(), Some(Error::Cancelled));
    timeout(TEST_TIMEOUT, stalled.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();

    let manager = SessionManager::new(
        Handle::current(),
        Arc::new(h.provider.connector(|_, _| Ok(SshOptions::default()))),
        SessionPolicy {
            connect_timeout: Duration::from_millis(200),
            max_retries: 0,
            ..Default::default()
        },
    );
    let id = manager
        .start(request(owner(1)), profile, Capability::Terminal)
        .await
        .unwrap()
        .id;
    let mut states = manager.subscribe(owner(1), id).unwrap().state;
    let (mut stalled, _) = timeout(TEST_TIMEOUT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        await_state(&mut states, |state| matches!(
            state,
            SessionState::Failed(_)
        ))
        .await,
        SessionState::Failed(Error::DeadlineExceeded)
    );
    timeout(TEST_TIMEOUT, stalled.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    manager.shutdown().await.unwrap();
}
