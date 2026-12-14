// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_domain::{
    Capability, CapabilityFuture, ConnectionId, ConnectionProfile, ConnectionTarget, Owner,
    RequestContext, Session, SessionId, TenantId, UserId,
};
use termera_native::Application;
use termera_server::v1::{OpenSession, Service};
use termera_session::{ConnectMode, Connector, SessionManager, SessionPolicy, Transport};
use termera_test_fixtures::MemoryStore;
use tokio::{
    io::{AsyncWriteExt, duplex},
    runtime::Handle,
    time::timeout,
};

struct FixtureConnector;

impl Connector for FixtureConnector {
    fn capabilities(&self, _: &ConnectionTarget) -> &[Capability] {
        &[Capability::Terminal]
    }

    fn connect<'a>(
        &'a self,
        _: Session,
        _: &'a ConnectionProfile,
        _: ConnectMode,
    ) -> CapabilityFuture<'a, Box<dyn Transport>> {
        Box::pin(async {
            let (stream, mut peer) = duplex(128);
            peer.write_all(b"fixture output").await.unwrap();
            Ok(Box::new(stream) as Box<dyn Transport>)
        })
    }
}

#[tokio::test]
async fn opening_via_web_v1_starts_the_managed_transport() {
    let owner = Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(2).unwrap(),
    };
    let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(3), &|| false);
    let manager = Arc::new(SessionManager::new(
        Handle::current(),
        Arc::new(FixtureConnector),
        SessionPolicy {
            max_retries: 0,
            ..Default::default()
        },
    ));
    let app = Application::new(Arc::new(MemoryStore::default()), manager.clone());
    let id = ConnectionId::new(1).unwrap();
    let profile = ConnectionProfile::new(
        id,
        "Fixture".into(),
        ConnectionTarget::LocalShell {
            shell: termera_domain::LocalShellKind::Default,
        },
        None,
    )
    .unwrap();
    app.save_connection(request, profile).await.unwrap();
    let started = Service::new(&app)
        .open_session(
            request,
            OpenSession {
                connection_id: &id.to_string(),
                capability: "terminal",
            },
        )
        .await
        .unwrap();
    let session_id: SessionId = started.id.parse().unwrap();
    let mut subscription = manager.subscribe(owner, session_id).unwrap();
    let event = timeout(Duration::from_secs(2), subscription.output.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.bytes(), b"fixture output");
    assert_eq!(event.generation, 1);
    assert_eq!(
        manager.snapshot(owner, session_id).unwrap().connection_id,
        id
    );
    manager.shutdown().await.unwrap();
}
