// SPDX-License-Identifier: GPL-3.0-only

use std::{
    future::Future,
    num::{NonZeroU16, NonZeroU64},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use termera_native::{
    Application,
    domain::{
        Capability, ConnectionId, ConnectionProfile, ConnectionTarget, Error, LocalePreference,
        Owner, RequestContext, SecretRef, SessionEvent, SessionId, SessionState, TenantId, UserId,
    },
};
use termera_server::v1;
use termera_session::SessionEvents;
use termera_test_fixtures::{MemoryStore, MockSessionProvider, ObservedStart};

fn ready<T>(future: impl Future<Output = T> + Send) -> T {
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("The in-memory fixture returned pending"),
    }
}

fn owner(tenant: u128, user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(tenant).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn request(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &|| false)
}

fn application() -> (Application, Arc<MockSessionProvider>) {
    let sessions = Arc::new(MockSessionProvider::default());
    let app = Application::new(Arc::new(MemoryStore::default()), sessions.clone());
    (app, sessions)
}

fn ssh(name: &str) -> ConnectionProfile {
    ConnectionProfile::new(
        ConnectionId::new(u128::MAX).unwrap(),
        name.into(),
        ConnectionTarget::Ssh {
            host: "fixture.example".into(),
            port: NonZeroU16::new(22).unwrap(),
            username: Some("fixture-user".into()),
        },
        Some(SecretRef::new(12).unwrap()),
    )
    .unwrap()
}

#[test]
fn native_and_v1_share_capability_discovery_and_session_creation() {
    let (app, sessions) = application();
    let web = v1::Service::new(&app);
    let scope = owner(1, 2);
    let profile = ssh("Shared test endpoint");
    let id = profile.id();
    assert_eq!(v1::PATH_PREFIX, "/api/v1");
    ready(app.save_connection(request(scope), profile.clone())).unwrap();

    let native = ready(app.list_connections(request(scope))).unwrap();
    assert_eq!(native[0].profile, profile);
    assert_eq!(
        native[0].capabilities,
        [Capability::Terminal, Capability::FileTransfer]
    );
    let web_connections = ready(web.list_connections(request(scope))).unwrap();
    assert_eq!(
        web_connections,
        [v1::Connection {
            id: id.to_string(),
            name: profile.name().to_owned(),
            protocol: "ssh",
            capabilities: vec!["terminal", "file_transfer"],
        }]
    );

    let native_session = ready(app.open_session(request(scope), id, Capability::Terminal)).unwrap();
    let web_session = ready(web.open_session(
        request(scope),
        v1::OpenSession {
            connection_id: &id.to_string(),
            capability: "terminal",
        },
    ))
    .unwrap();
    assert_eq!(native_session.owner, scope);
    assert_eq!(native_session.state, SessionState::Created);
    assert_eq!(web_session.state.name, "created");
    assert_eq!(
        web_session.connection_id,
        native_session.connection_id.to_string()
    );
    assert_eq!(web_session.capability, "terminal");
    assert_eq!(web_session.id.parse::<SessionId>(), SessionId::new(2));
    assert_ne!(web_session.id, native_session.id.to_string());
    assert_eq!(sessions.start_count(), 2);
    assert_eq!(
        sessions.last_start(),
        Some(ObservedStart {
            owner: scope,
            connection_id: id,
            capability: Capability::Terminal,
            credential: profile.credential()
        })
    );
}

#[test]
fn v1_and_native_preserve_resource_ownership() {
    let (app, sessions) = application();
    let web = v1::Service::new(&app);
    let first = owner(1, 2);
    let second = owner(2, 2);
    let other_user = owner(1, 3);
    let profile = ssh("First tenant");
    let id = profile.id();
    ready(app.save_connection(request(first), profile)).unwrap();

    for wrong_owner in [second, other_user] {
        assert!(
            ready(web.list_connections(request(wrong_owner)))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            ready(app.open_session(request(wrong_owner), id, Capability::Terminal)),
            Err(Error::NotFound)
        );
        assert_eq!(
            ready(web.open_session(
                request(wrong_owner),
                v1::OpenSession {
                    connection_id: &id.to_string(),
                    capability: "terminal"
                }
            ))
            .unwrap_err()
            .code,
            "not_found"
        );
    }
    assert_eq!(sessions.start_count(), 0);
    ready(app.save_connection(request(second), ssh("Second tenant"))).unwrap();
    assert_eq!(
        ready(web.list_connections(request(first))).unwrap()[0].name,
        "First tenant"
    );
    assert_eq!(
        ready(web.list_connections(request(second))).unwrap()[0].name,
        "Second tenant"
    );
}

#[test]
fn cancellation_deadline_and_unsupported_capabilities_never_start_a_session() {
    let (app, sessions) = application();
    let web = v1::Service::new(&app);
    let scope = owner(1, 1);
    let profile = ssh("Requests");
    let id = profile.id();
    ready(app.save_connection(request(scope), profile)).unwrap();
    let cancelled = AtomicBool::new(false);
    let cancellation = || cancelled.load(Ordering::Acquire);
    let ctx = RequestContext::new(
        scope,
        Instant::now() + Duration::from_secs(5),
        &cancellation,
    );
    let open = app.open_session(ctx, id, Capability::Terminal);
    cancelled.store(true, Ordering::Release);
    assert_eq!(ready(open), Err(Error::Cancelled));

    let expired = RequestContext::new(scope, Instant::now(), &|| false);
    let id_text = id.to_string();
    assert_eq!(
        ready(web.open_session(
            expired,
            v1::OpenSession {
                connection_id: &id_text,
                capability: "terminal"
            }
        ))
        .unwrap_err()
        .code,
        "deadline_exceeded"
    );
    for (connection_id, capability, code) in [
        ("bad-id", "terminal", "invalid_input"),
        (&id_text, "unknown", "unsupported"),
        (&id_text, "remote_desktop", "unsupported"),
    ] {
        assert_eq!(
            ready(web.open_session(
                request(scope),
                v1::OpenSession {
                    connection_id,
                    capability
                }
            ))
            .unwrap_err()
            .code,
            code
        );
    }
    assert_eq!(sessions.start_count(), 0);
}

#[test]
fn locale_override_can_be_saved_and_cleared_within_one_scope() {
    let (app, _) = application();
    let first = owner(1, 1);
    let second = owner(1, 2);
    assert_eq!(
        ready(app.locale_preference(request(first))).unwrap().tag(),
        None
    );
    let selected = LocalePreference::explicit("zh-Hans").unwrap();
    ready(app.save_locale_preference(request(first), selected.clone())).unwrap();
    assert_eq!(ready(app.locale_preference(request(first))), Ok(selected));
    assert_eq!(
        ready(app.locale_preference(request(second))).unwrap().tag(),
        None
    );
    let cancelled = RequestContext::new(first, Instant::now() + Duration::from_secs(5), &|| true);
    assert_eq!(
        ready(app.save_locale_preference(cancelled, LocalePreference::default())),
        Err(Error::Cancelled)
    );
    assert_eq!(
        ready(app.locale_preference(request(first))).unwrap().tag(),
        Some("zh-Hans")
    );
    ready(app.save_locale_preference(request(first), LocalePreference::default())).unwrap();
    assert_eq!(
        ready(app.locale_preference(request(first))).unwrap().tag(),
        None
    );
}

#[test]
fn event_mapping_is_scoped_and_preserves_sequence_precision() {
    let scope = owner(1, 1);
    let id = SessionId::new(u128::MAX).unwrap();
    let mut events = SessionEvents::new(scope, id);
    let event = events
        .state_changed(SessionState::Failed(Error::Unavailable))
        .unwrap();
    for other in [owner(2, 1), owner(1, 2)] {
        assert_eq!(
            v1::Event::for_owner(other, event).unwrap_err().code,
            "not_found"
        );
    }
    let wire = v1::Event::for_owner(scope, event).unwrap();
    assert_eq!(wire.kind, "session.state_changed");
    assert_eq!(wire.session_id, id.to_string());
    assert_eq!(wire.sequence, "1");
    assert_eq!(
        wire.state,
        v1::State {
            name: "failed",
            error: Some(v1::ErrorResponse {
                code: "unavailable"
            })
        }
    );
    let high = SessionEvent {
        sequence: NonZeroU64::MAX,
        ..event
    };
    assert_eq!(
        v1::Event::for_owner(scope, high).unwrap().sequence,
        u64::MAX.to_string()
    );
}
