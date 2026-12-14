// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_domain::{
    Capability, ConnectionId, ConnectionProfile, ConnectionTarget, Owner, RequestContext,
    SecretRef, TenantId, UserId,
};
use termera_native::Application;
use termera_storage::SqliteStore;
use termera_test_fixtures::MockSessionProvider;
use tokio::runtime::Handle;

#[tokio::test]
async fn application_starts_a_session_from_a_sqlite_profile() {
    let owner = Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(2).unwrap(),
    };
    let request = RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &|| false);
    let provider = Arc::new(MockSessionProvider::default());
    let store = Arc::new(SqliteStore::open(":memory:", Handle::current()).unwrap());
    let app = Application::new(store, provider.clone());
    let id = ConnectionId::new(1).unwrap();
    let reference = SecretRef::new(2).unwrap();
    let profile = ConnectionProfile::new(
        id,
        "Local fixture".into(),
        ConnectionTarget::LocalShell {
            shell: termera_domain::LocalShellKind::Default,
        },
        Some(reference),
    )
    .unwrap();

    app.save_connection(request, profile).await.unwrap();
    app.open_session(request, id, Capability::Terminal)
        .await
        .unwrap();
    let started = provider.last_start().unwrap();
    assert_eq!(started.owner, owner);
    assert_eq!(started.connection_id, id);
    assert_eq!(started.credential, Some(reference));
}
