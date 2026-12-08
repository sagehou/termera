// SPDX-License-Identifier: GPL-3.0-only

#[allow(dead_code)]
#[path = "ssh/server.rs"]
mod server;

use std::{
    net::SocketAddr,
    num::NonZeroU16,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use termera_domain::{
    ConnectionId, ConnectionProfile, ConnectionTarget, Error, HostKeyStore, Owner, RequestContext,
    SecretRef, SshEndpoint, TenantId, UserId,
};
use termera_protocols::ssh::{Authentication, SshOptions, SshProvider, X11Display, X11Options};
use termera_security::{SecretBytes, SecretStore};
use termera_storage::SqliteStore;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    runtime::Handle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use server::{PASSWORD, USER};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn request() -> RequestContext<'static> {
    RequestContext::new(owner(), Instant::now() + TEST_TIMEOUT, &|| false)
}

fn endpoint(address: SocketAddr) -> SshEndpoint {
    SshEndpoint::new(
        &address.ip().to_string(),
        NonZeroU16::new(address.port()).unwrap(),
    )
    .unwrap()
}

fn profile(address: SocketAddr, secret: SecretRef) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(7).unwrap(),
        "X11 fixture".into(),
        ConnectionTarget::X11 {
            host: address.ip().to_string(),
            port: NonZeroU16::new(address.port()).unwrap(),
            username: Some(USER.into()),
        },
        Some(secret),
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

#[tokio::test]
async fn an_ssh_x11_channel_is_bridged_to_the_local_display() {
    let payload = b"termera-x11-fixture-payload".to_vec();
    let server = server::Server::start_with_x11(payload.clone()).await;
    let store = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
    store
        .set_trusted_host_key(request(), &endpoint(server.address), None, Some(server.pin))
        .await
        .unwrap();
    let vault = Arc::new(Vault::default());
    let secret = SecretRef::new(1).unwrap();
    vault
        .write(
            owner(),
            secret,
            &SecretBytes::new(PASSWORD.as_bytes().to_vec()).unwrap(),
        )
        .unwrap();
    let provider = SshProvider::new(store, vault);
    let stop = CancellationToken::new();
    let options = SshOptions {
        auth: Authentication::Password,
        x11: true,
        ..Default::default()
    };
    let connection = provider
        .connect(owner(), &profile(server.address, secret), &options, &stop)
        .await
        .unwrap();
    let forwarding = connection
        .open_x11(X11Options::default(), &stop)
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let display = X11Display::tcp("127.0.0.1", listener.local_addr().unwrap().port()).unwrap();
    let xserver = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut received = vec![0; payload.len()];
        socket.read_exact(&mut received).await.unwrap();
        assert_eq!(received, payload);
        socket.write_all(&payload).await.unwrap();
    });
    let bridge = tokio::spawn(forwarding.run(display));

    timeout(TEST_TIMEOUT, async {
        while !server
            .x11_completed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the X11 channel was not bridged");
    stop.cancel();
    let _ = timeout(TEST_TIMEOUT, bridge).await;
    xserver.await.unwrap();
}

#[tokio::test]
async fn x11_forwarding_requires_the_connection_option() {
    let server = server::Server::start_with_x11(Vec::new()).await;
    let store = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
    store
        .set_trusted_host_key(request(), &endpoint(server.address), None, Some(server.pin))
        .await
        .unwrap();
    let vault = Arc::new(Vault::default());
    let secret = SecretRef::new(1).unwrap();
    vault
        .write(
            owner(),
            secret,
            &SecretBytes::new(PASSWORD.as_bytes().to_vec()).unwrap(),
        )
        .unwrap();
    let provider = SshProvider::new(store, vault);
    let stop = CancellationToken::new();
    let connection = provider
        .connect(
            owner(),
            &profile(server.address, secret),
            &SshOptions::default(),
            &stop,
        )
        .await
        .unwrap();
    assert_eq!(
        connection
            .open_x11(X11Options::default(), &stop)
            .await
            .err(),
        Some(Error::Unsupported)
    );
    stop.cancel();
}
