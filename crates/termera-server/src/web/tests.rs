// SPDX-License-Identifier: GPL-3.0-only

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
};
use serde_json::Value;
use termera_core::domain::SessionState;
use tokio::time::advance;
use tower::ServiceExt;

use super::*;

const ORIGIN: &str = "http://127.0.0.1:8080";
const CONNECTION: &str = "00000000000000000000000000000001";
const OPEN: &str =
    r#"{"connection_id":"00000000000000000000000000000001","capability":"terminal"}"#;

fn fixture() -> (Arc<Web>, Owner, Owner, String, String) {
    let owner = |tenant| Owner {
        tenant_id: termera_core::domain::TenantId::new(tenant).unwrap(),
        user_id: termera_core::domain::UserId::new(1).unwrap(),
    };
    let (primary, secondary) = (owner(1), owner(2));
    let (first, second) = ("a".repeat(64), "b".repeat(64));
    let credentials = [
        (primary, token_digest(&first).unwrap()),
        (secondary, token_digest(&second).unwrap()),
    ]
    .into();
    let proof = fixture::web(parse_origin(ORIGIN).unwrap(), credentials).unwrap();
    (Arc::new(proof), primary, secondary, first, second)
}

fn request(
    method: Method,
    route: &str,
    token: Option<&str>,
    body: impl Into<Body>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/v1{route}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    request.body(body.into()).unwrap()
}

async fn dispatch(router: &Router, request: Request<Body>) -> Response {
    router.clone().oneshot(request).await.unwrap()
}

#[tokio::test]
async fn license_route_serves_the_full_project_license_without_authentication() {
    let (web, ..) = fixture();
    let router = router(web, PathBuf::new());
    let request = Request::builder()
        .uri("/LICENSE")
        .body(Body::empty())
        .unwrap();
    let response = dispatch(&router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(body.as_ref(), include_bytes!("../../../../LICENSE"));
}

#[test]
fn config_accepts_only_origins_and_decodes_full_digests() {
    for value in [
        "https://example.invalid",
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
    ] {
        assert!(parse_origin(value).is_ok());
    }
    for value in [
        "ftp://example.invalid",
        "http://localhost/",
        "http://user@localhost",
        "localhost:8080",
    ] {
        assert!(parse_origin(value).is_err());
    }
    assert_eq!(decode_digest(&"AB".repeat(32)), Some([0xab; 32]));
    assert_eq!(decode_digest(&"界".repeat(64)), None);
    assert_eq!(decode_digest(&"a".repeat(63)), None);
}

#[tokio::test]
async fn http_authentication_and_session_close_enforce_tenant_scope() {
    let (proof, first, _, first_token, second_token) = fixture();
    let router = router(proof.clone(), PathBuf::new());
    let unauthorized = dispatch(&router, request(Method::GET, "/connections", None, "")).await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let bad_origin = {
        let mut request = request(Method::POST, "/auth", Some(&first_token), "");
        request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://other.invalid"),
        );
        request
    };
    assert_eq!(
        dispatch(&router, bad_origin).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        dispatch(
            &router,
            request(Method::POST, "/auth", Some(&first_token), "")
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let too_large = request(
        Method::POST,
        "/sessions",
        Some(&first_token),
        " ".repeat(4097),
    );
    assert_eq!(
        dispatch(&router, too_large).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let created = dispatch(
        &router,
        request(Method::POST, "/sessions", Some(&first_token), OPEN),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let session: Value =
        serde_json::from_slice(&to_bytes(created.into_body(), 4096).await.unwrap()).unwrap();
    let wire_id = session["id"].as_str().unwrap();
    let (id, lease) = proof.lookup(first, wire_id).unwrap();
    let list = |token| request(Method::GET, "/sessions", token, "");
    assert_eq!(
        dispatch(&router, list(None)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let ours = dispatch(&router, list(Some(&first_token))).await;
    assert_eq!(ours.status(), StatusCode::OK);
    let ours: Value =
        serde_json::from_slice(&to_bytes(ours.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(ours[0]["id"], wire_id);
    let foreign = dispatch(&router, list(Some(&second_token))).await;
    assert_eq!(foreign.status(), StatusCode::OK);
    let foreign = to_bytes(foreign.into_body(), 4096).await.unwrap();
    assert_eq!(foreign.as_ref(), b"[]");
    let attached = lease.claim().unwrap();
    let listed = dispatch(&router, list(Some(&first_token))).await;
    assert_eq!(
        to_bytes(listed.into_body(), 4096).await.unwrap().as_ref(),
        b"[]"
    );
    drop(attached);
    let route = format!("/sessions/{wire_id}");
    let foreign = dispatch(
        &router,
        request(Method::DELETE, &route, Some(&second_token), ""),
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    let ours = dispatch(
        &router,
        request(Method::DELETE, &route, Some(&first_token), ""),
    )
    .await;
    assert_eq!(ours.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        proof.sessions.snapshot(first, id).unwrap().state,
        SessionState::Closed
    );
    assert!(proof.lookup(first, wire_id).is_err());
}

#[tokio::test(start_paused = true)]
async fn one_subscriber_can_resume_and_abandoned_sessions_expire() {
    let (proof, owner, _, _, _) = fixture();
    let open = || {
        proof.open(
            owner,
            v1::OpenSession {
                connection_id: CONNECTION,
                capability: "terminal",
            },
        )
    };
    let user = open().await.unwrap();
    let abandoned = open().await.unwrap();
    let (id, lease) = proof.lookup(owner, &user.id).unwrap();
    let (abandoned_id, unattended) = proof.lookup(owner, &abandoned.id).unwrap();
    let socket = lease.claim().unwrap();
    assert!(matches!(lease.claim(), Err(Error::Conflict)));
    advance(RECONNECT_GRACE).await;
    unattended.finished.cancelled().await;
    assert_eq!(
        proof.sessions.snapshot(owner, abandoned_id).unwrap().state,
        SessionState::Closed
    );
    assert!(proof.lookup(owner, &user.id).is_ok());
    drop(socket);
    advance(RECONNECT_GRACE / 2).await;
    let reconnected = lease.claim().unwrap();
    assert!(proof.sessions.subscribe(owner, id).is_ok());
    drop(reconnected);
    advance(RECONNECT_GRACE).await;
    lease.finished.cancelled().await;
    assert!(proof.lookup(owner, &user.id).is_err());
    assert_eq!(
        proof.sessions.snapshot(owner, id).unwrap().state,
        SessionState::Closed
    );
}

#[tokio::test]
async fn server_shutdown_reclaims_a_session_with_an_attached_stream() {
    let (proof, owner, _, _, _) = fixture();
    let open = proof
        .open(
            owner,
            v1::OpenSession {
                connection_id: CONNECTION,
                capability: "terminal",
            },
        )
        .await
        .unwrap();
    let (id, lease) = proof.lookup(owner, &open.id).unwrap();
    let _attachment = lease.claim().unwrap();
    proof.stop.cancel();
    proof.tasks.close();
    timeout(HTTP_TIMEOUT, proof.tasks.wait()).await.unwrap();
    assert!(lease.stop.is_cancelled());
    assert!(proof.lookup(owner, &open.id).is_err());
    assert_eq!(
        proof.sessions.snapshot(owner, id).unwrap().state,
        SessionState::Closed
    );
}
