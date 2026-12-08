// SPDX-License-Identifier: GPL-3.0-only

//! Adapter tests over a scripted Engine API fixture.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use termera_domain::{ConnectionId, Error, Owner, RequestContext, TenantId, UserId};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::*;
use crate::{
    action::Action,
    exec::ExecRequest,
    logs::{LogOptions, MAX_LOG_BATCH_LINES},
    profile::{AccessPolicy, ContainerProfile, ContainerTls},
    stream::StreamControl,
};

static NEVER: fn() -> bool = || false;

const VERSION: &str = r#"{"ApiVersion":"1.43","MinAPIVersion":"1.24","Version":"24.0.9"}"#;

type Route = (&'static str, Vec<Vec<u8>>);
type RouteTable = Arc<Vec<(String, Mutex<VecDeque<Vec<u8>>>)>>;

fn json_response(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn empty_response(status: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").into_bytes()
}

fn framed(stream: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![stream, 0, 0, 0];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn chunked(body: &[u8], content_type: &str) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n"
    )
    .into_bytes();
    for part in body.chunks(4096) {
        response.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        response.extend_from_slice(part);
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"0\r\n\r\n");
    response
}

/// A scripted HTTP fixture. Each route matches a path prefix and returns its
/// responses in order, repeating the last one.
struct Fixture {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start(routes: Vec<Route>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes: RouteTable = Arc::new(
            routes
                .into_iter()
                .map(|(path, responses)| (path.to_owned(), Mutex::new(responses.into())))
                .collect(),
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buffer = [0_u8; 1024];
                    loop {
                        let Ok(read) = stream.read(&mut buffer).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        head.extend_from_slice(&buffer[..read]);
                        if head.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&head);
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split(' ').nth(1))
                        .unwrap_or_default()
                        .to_owned();
                    recorded.lock().unwrap().push(path.clone());
                    let response = routes
                        .iter()
                        .find(|(prefix, _)| path.starts_with(prefix.as_str()))
                        .map(|(_, responses)| {
                            let mut responses = responses.lock().unwrap();
                            if responses.len() > 1 {
                                responses.pop_front().unwrap()
                            } else {
                                responses
                                    .front()
                                    .cloned()
                                    .unwrap_or_else(|| empty_response("404 Not Found"))
                            }
                        })
                        .unwrap_or_else(|| empty_response("404 Not Found"));
                    let _ = stream.write_all(&response).await;
                    let _ = stream.flush().await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { port, seen, task }
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn paths(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

fn profile_with(port: u16, access: AccessPolicy, id: u128) -> ContainerProfile {
    let endpoint = ContainerEndpoint::tcp(
        "127.0.0.1",
        std::num::NonZeroU16::new(port).unwrap(),
        ContainerTls::Disabled,
    )
    .unwrap();
    ContainerProfile::new(
        ConnectionId::new(id).unwrap(),
        "Fixture",
        ContainerEngine::Docker,
        endpoint,
    )
    .unwrap()
    .with_access(access)
}

fn profile(port: u16, access: AccessPolicy) -> ContainerProfile {
    profile_with(port, access, 5)
}

fn context(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + Duration::from_secs(30), &NEVER)
}

async fn connect(fixture: &Fixture, access: AccessPolicy) -> Box<dyn ContainerConnection> {
    connect_with(fixture, access, 5).await
}

async fn connect_with(
    fixture: &Fixture,
    access: AccessPolicy,
    id: u128,
) -> Box<dyn ContainerConnection> {
    let profile = profile_with(fixture.port(), access, id);
    let provider = DockerProvider::new();
    let request = context(owner(1));
    provider.connect(request, &profile, None).await.unwrap()
}

fn container_list() -> String {
    r#"[
        {"Id":"0123456789abcdef0123456789abcdef","Names":["/web"],"Image":"nginx:1.27",
         "Created":1700000000,"State":"running","Status":"Up 3 minutes",
         "Labels":{"com.example.role":"frontend"},
         "Ports":[{"PrivatePort":80,"PublicPort":8080,"Type":"tcp"}]},
        {"Id":"fedcba9876543210fedcba9876543210","Names":["/db"],"Image":"postgres:17",
         "Created":1700000100,"State":"exited","Status":"Exited (0) 1 minute ago",
         "Labels":{},"Ports":[]}
    ]"#
    .to_owned()
}

#[tokio::test]
async fn the_provider_lists_containers_with_a_negotiated_version() {
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/json",
            vec![json_response(&container_list())],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    assert_eq!(connection.engine(), ContainerEngine::Docker);
    let containers = connection.containers(context(owner(1))).await.unwrap();
    assert_eq!(containers.len(), 2);
    assert_eq!(containers[0].name, "db");
    assert_eq!(containers[0].state, ContainerState::Exited);
    assert_eq!(containers[1].name, "web");
    assert_eq!(containers[1].state, ContainerState::Running);
    assert_eq!(containers[1].short_id(), "0123456789ab");
    assert_eq!(
        containers[1].labels.get("com.example.role").unwrap(),
        "frontend"
    );
    assert_eq!(containers[1].ports[0].private_port, 80);
    assert_eq!(containers[1].ports[0].public_port, Some(8080));
    let paths = fixture.paths();
    assert_eq!(paths[0], "/version");
    assert_eq!(paths[1], "/v1.41/containers/json?all=1");
}

#[tokio::test]
async fn another_owner_is_not_found_and_close_is_final() {
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/json",
            vec![json_response(&container_list())],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    assert_eq!(
        connection.containers(context(owner(2))).await.err(),
        Some(Error::NotFound)
    );
    connection.close(context(owner(1))).await.unwrap();
    assert_eq!(
        connection.containers(context(owner(1))).await.err(),
        Some(Error::Unavailable)
    );
}

#[tokio::test]
async fn a_read_only_profile_refuses_mutations_before_any_request() {
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/json",
            vec![json_response(
                r#"{"Name":"/web","State":{"Status":"running"}}"#,
            )],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadOnly).await;
    let action = Action::stop_container("web", 10).unwrap();
    assert_eq!(
        connection.plan(context(owner(1)), &action).await.err(),
        Some(Error::PermissionDenied)
    );
    assert_eq!(fixture.paths(), vec!["/version".to_owned()]);
    assert!(connection.audit().is_empty());
    assert!(!connection.capabilities().contains(Operation::StopContainer));
    assert!(!connection.capabilities().contains(Operation::Exec));
}

#[tokio::test]
async fn a_read_only_profile_refuses_exec_before_any_request() {
    let fixture = Fixture::start(vec![("/version", vec![json_response(VERSION)])]).await;
    let connection = connect(&fixture, AccessPolicy::ReadOnly).await;
    let control = StreamControl::new();
    let request = ExecRequest::new(vec!["id".into()]).unwrap();
    assert_eq!(
        connection
            .exec(
                context(owner(1)),
                &ResourceRef::container("web").unwrap(),
                request,
                &control,
            )
            .await
            .err(),
        Some(Error::PermissionDenied)
    );
    assert!(!connection.capabilities().contains(Operation::Exec));
    assert_eq!(fixture.paths(), vec!["/version".to_owned()]);
}

#[tokio::test]
async fn plans_require_the_matching_consent_and_a_current_preview() {
    let running = json_response(r#"{"Name":"/web","State":{"Status":"running"}}"#);
    let exited = json_response(r#"{"Name":"/web","State":{"Status":"exited"}}"#);
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/json",
            vec![running.clone(), running, exited],
        ),
        (
            "/v1.41/containers/web/stop",
            vec![empty_response("204 No Content")],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let action = Action::stop_container("web", 10).unwrap();
    let plan = connection.plan(context(owner(1)), &action).await.unwrap();
    assert_eq!(plan.preview(), "container web is running");
    assert!(!plan.destructive());
    assert_eq!(plan.operation(), Operation::StopContainer);

    let consent = Consent::approve(&plan);
    let forged = Consent::forged(consent.token().wrapping_add(1));
    assert_eq!(
        connection
            .apply(context(owner(1)), &plan, forged)
            .await
            .err(),
        Some(Error::InvalidInput)
    );

    let outcome = connection
        .apply(context(owner(1)), &plan, consent)
        .await
        .unwrap();
    assert_eq!(outcome.operation, Operation::StopContainer);
    assert_eq!(outcome.target, "container web");
    let audit = connection.audit().entries();
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0].code, "invalid_input");
    assert_eq!(audit[1].code, "applied");
    assert!(
        fixture
            .paths()
            .contains(&"/v1.41/containers/web/stop?t=10".to_owned())
    );

    // The next plan sees the changed state, so the earlier preview no longer
    // authorizes the action.
    let action = Action::start_container("web").unwrap();
    let plan = connection.plan(context(owner(1)), &action).await.unwrap();
    assert_eq!(plan.preview(), "container web is exited");
}

#[tokio::test]
async fn a_plan_is_bound_to_its_connection() {
    let running = json_response(r#"{"Name":"/web","State":{"Status":"running"}}"#);
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/json",
            vec![running.clone(), running],
        ),
        (
            "/v1.41/containers/web/stop",
            vec![empty_response("204 No Content")],
        ),
    ])
    .await;
    let first = connect_with(&fixture, AccessPolicy::ReadWrite, 5).await;
    let second = connect_with(&fixture, AccessPolicy::ReadWrite, 6).await;
    assert_eq!(first.connection(), ConnectionId::new(5).unwrap());
    assert_ne!(first.connection(), second.connection());

    let plan = first
        .plan(context(owner(1)), &Action::stop_container("web", 5).unwrap())
        .await
        .unwrap();
    assert_eq!(
        second
            .apply(context(owner(1)), &plan, Consent::approve(&plan))
            .await
            .err(),
        Some(Error::InvalidInput)
    );
    let audit = second.audit().entries();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].code, "invalid_input");

    first
        .apply(context(owner(1)), &plan, Consent::approve(&plan))
        .await
        .unwrap();
    let audit = first.audit().entries();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].code, "applied");
}

#[tokio::test]
async fn container_inspection_is_advertised_and_parsed() {
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/json",
            vec![json_response(
                r#"{"Id":"0123456789abcdef0123456789abcdef","Name":"/web",
                    "Created":"2024-01-02T03:04:05.123456789Z",
                    "RestartCount":2,
                    "State":{"Status":"running","StartedAt":"2024-01-02T03:04:06Z",
                             "FinishedAt":"0001-01-01T00:00:00Z","ExitCode":0},
                    "Config":{"Image":"nginx:1.27","Cmd":["nginx","-g","daemon off;"],
                              "Labels":{"com.example.role":"frontend"}}}"#,
            )],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    assert!(
        connection
            .capabilities()
            .contains(Operation::InspectContainer)
    );
    let detail = connection
        .inspect(
            context(owner(1)),
            &ResourceRef::container("web").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail.id, "0123456789abcdef0123456789abcdef");
    assert_eq!(detail.name, "web");
    assert_eq!(detail.image, "nginx:1.27");
    assert_eq!(detail.state, ContainerState::Running);
    assert_eq!(detail.restart_count, 2);
    assert_eq!(detail.exit_code, Some(0));
    assert_eq!(detail.created_at, 1_704_164_645);
    assert_eq!(detail.started_at, Some(1_704_164_646));
    assert_eq!(detail.finished_at, None);
    assert_eq!(detail.command.len(), 3);
    assert_eq!(detail.labels.get("com.example.role").unwrap(), "frontend");
    assert_eq!(
        connection
            .inspect(
                context(owner(1)),
                &ResourceRef::pod("default", "web").unwrap()
            )
            .await
            .err(),
        Some(Error::Unsupported)
    );
}

#[test]
fn docker_since_is_sent_as_rfc3339() {
    assert_eq!(since_parameter(1_704_164_645), "2024-01-02T03:04:05Z");
    let options = LogOptions::new().with_since(1_704_164_645);
    let path = log_path("web", &options);
    assert!(path.contains("since=2024-01-02T03:04:05Z"), "{path}");
}

#[tokio::test]
async fn a_stale_plan_is_refused_after_the_object_changes() {
    let running = json_response(r#"{"Name":"/web","State":{"Status":"running"}}"#);
    let exited = json_response(r#"{"Name":"/web","State":{"Status":"exited"}}"#);
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        ("/v1.41/containers/web/json", vec![running, exited]),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let stale = connection
        .plan(
            context(owner(1)),
            &Action::restart_container("web", 5).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        connection
            .apply(context(owner(1)), &stale, Consent::approve(&stale))
            .await
            .err(),
        Some(Error::SourceChanged)
    );
    let audit = connection.audit().entries();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].code, "source_changed");
}

#[tokio::test]
async fn destructive_actions_are_marked_and_recorded() {
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/json",
            vec![json_response(
                r#"{"Name":"/web","State":{"Status":"exited"}}"#,
            )],
        ),
        (
            "/v1.41/containers/web?force",
            vec![empty_response("204 No Content")],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let action = Action::remove_container("web", true).unwrap();
    let plan = connection.plan(context(owner(1)), &action).await.unwrap();
    assert!(plan.destructive());
    connection
        .apply(context(owner(1)), &plan, Consent::approve(&plan))
        .await
        .unwrap();
    let audit = connection.audit().entries();
    assert_eq!(audit[0].operation, Operation::RemoveContainer);
    assert_eq!(audit[0].target, "container web");
}

#[tokio::test]
async fn container_statistics_become_one_bounded_sample() {
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/stats",
            vec![json_response(
                r#"{"cpu_stats":{"cpu_usage":{"total_usage":2000000000},"system_cpu_usage":4000000000,"online_cpus":2},
                    "precpu_stats":{"cpu_usage":{"total_usage":1000000000},"system_cpu_usage":2000000000},
                    "memory_stats":{"usage":104857600},"pids_stats":{"current":12},
                    "networks":{"eth0":{"rx_bytes":10,"tx_bytes":20},"eth1":{"rx_bytes":5,"tx_bytes":6}}}"#,
            )],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let metrics = connection
        .metrics(context(owner(1)), &ResourceRef::container("web").unwrap())
        .await
        .unwrap();
    assert_eq!(metrics.cpu_millicores, Some(1000));
    assert_eq!(metrics.memory_bytes, Some(104_857_600));
    assert_eq!(metrics.network_rx_bytes, Some(15));
    assert_eq!(metrics.network_tx_bytes, Some(26));
    assert_eq!(metrics.pids, Some(12));
    assert_eq!(
        connection
            .metrics(
                context(owner(1)),
                &ResourceRef::pod("default", "web").unwrap()
            )
            .await
            .err(),
        Some(Error::Unsupported)
    );
}

#[tokio::test]
async fn log_lines_are_delivered_in_bounded_batches() {
    let mut body = Vec::new();
    for index in 0..300 {
        body.extend_from_slice(&framed(1, format!("line {index}\n").as_bytes()));
    }
    body.extend_from_slice(&framed(2, b"warning\n"));
    let response = chunked(&body, "application/vnd.docker.multiplexed-stream");
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        ("/v1.41/containers/web/logs", vec![response]),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let control = StreamControl::new();
    let mut stream = connection
        .logs(
            context(owner(1)),
            &ResourceRef::container("web").unwrap(),
            LogOptions::new().with_tail(300).unwrap(),
            &control,
        )
        .await
        .unwrap();
    let mut lines = Vec::new();
    while let Some(batch) = stream.next().await.unwrap() {
        assert!(batch.lines.len() <= MAX_LOG_BATCH_LINES);
        lines.extend(batch.lines);
        if batch.done {
            break;
        }
    }
    assert_eq!(lines.len(), 301);
    assert_eq!(lines[0].text, "line 0");
    assert_eq!(lines[300].text, "warning");
    assert_eq!(lines[300].stream, crate::logs::LogStreamKind::Stderr);
    let paths = fixture.paths();
    assert!(paths[1].contains("timestamps=1"));
    assert!(paths[1].contains("follow=0"));
}

#[tokio::test]
async fn cancelling_or_dropping_a_log_stream_releases_the_transport() {
    let mut body = Vec::new();
    for index in 0..10 {
        body.extend_from_slice(&framed(1, format!("line {index}\n").as_bytes()));
    }
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/logs",
            vec![chunked(&body, "application/vnd.docker.multiplexed-stream")],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let control = StreamControl::new();
    let stream = connection
        .logs(
            context(owner(1)),
            &ResourceRef::container("web").unwrap(),
            LogOptions::new(),
            &control,
        )
        .await
        .unwrap();
    drop(stream);
    assert!(!control.is_cancelled());
    // A cancelled follow stream stops at the next poll.
    let control = StreamControl::new();
    let mut stream = connection
        .logs(
            context(owner(1)),
            &ResourceRef::container("web").unwrap(),
            LogOptions::new(),
            &control,
        )
        .await
        .unwrap();
    control.cancel();
    assert_eq!(stream.next().await.err(), Some(Error::Cancelled));
}

#[tokio::test]
async fn exec_streams_frames_and_reports_the_exit_code() {
    let mut hijack =
        b"HTTP/1.1 101 UPGRADED\r\nUpgrade: tcp\r\nConnection: Upgrade\r\n\r\n".to_vec();
    hijack.extend_from_slice(&framed(1, b"uid=0\n"));
    hijack.extend_from_slice(&framed(2, b"denied\n"));
    let fixture = Fixture::start(vec![
        ("/version", vec![json_response(VERSION)]),
        (
            "/v1.41/containers/web/exec",
            vec![json_response(r#"{"Id":"exec0001"}"#)],
        ),
        ("/v1.41/exec/exec0001/start", vec![hijack]),
        (
            "/v1.41/exec/exec0001/json",
            vec![json_response(r#"{"Running":false,"ExitCode":3}"#)],
        ),
    ])
    .await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    let control = StreamControl::new();
    let request = ExecRequest::new(vec!["id".into()]).unwrap();
    let mut session = connection
        .exec(
            context(owner(1)),
            &ResourceRef::container("web").unwrap(),
            request,
            &control,
        )
        .await
        .unwrap();
    let mut output = Vec::new();
    while let Some(chunk) = session.next().await.unwrap() {
        output.push((chunk.stream, chunk.text().unwrap().to_owned()));
    }
    assert_eq!(
        output,
        vec![
            (ExecStreamKind::Stdout, "uid=0\n".to_owned()),
            (ExecStreamKind::Stderr, "denied\n".to_owned()),
        ]
    );
    session.close_stdin();
    assert_eq!(session.wait().await.unwrap(), 3);
}

#[tokio::test]
async fn unsupported_operations_and_bad_targets_are_refused() {
    let fixture = Fixture::start(vec![("/version", vec![json_response(VERSION)])]).await;
    let connection = connect(&fixture, AccessPolicy::ReadWrite).await;
    assert_eq!(
        connection.namespaces(context(owner(1))).await.err(),
        Some(Error::Unsupported)
    );
    assert_eq!(
        connection.pods(context(owner(1)), "default").await.err(),
        Some(Error::Unsupported)
    );
    assert_eq!(
        connection
            .logs(
                context(owner(1)),
                &ResourceRef::pod("default", "web").unwrap(),
                LogOptions::new(),
                &StreamControl::new(),
            )
            .await
            .err(),
        Some(Error::Unsupported)
    );
    assert_eq!(
        connection
            .plan(
                context(owner(1)),
                &Action::delete_namespace("staging").unwrap()
            )
            .await
            .err(),
        Some(Error::Unsupported)
    );
    assert!(!connection.capabilities().contains(Operation::ListPods));
    assert!(
        connection
            .capabilities()
            .contains(Operation::RemoveContainer)
    );
}

#[test]
fn api_versions_are_negotiated_within_the_supported_window() {
    assert_eq!(negotiate("1.43").unwrap(), "/v1.41");
    assert_eq!(negotiate("1.41").unwrap(), "/v1.41");
    assert_eq!(negotiate("1.24").unwrap(), "/v1.24");
    assert_eq!(negotiate("1.19"), Err(Error::Unsupported));
    assert_eq!(negotiate("2.0"), Err(Error::Unsupported));
    assert_eq!(negotiate("garbage"), Err(Error::Unsupported));
}

#[test]
fn listing_parsers_enforce_their_bounds_and_grammar() {
    let value: Value = serde_json::from_str(&container_list()).unwrap();
    let containers = parse_containers(&value).unwrap();
    assert_eq!(containers.len(), 2);
    assert_eq!(containers[1].image, "nginx:1.27");
    assert_eq!(containers[0].status, "Exited (0) 1 minute ago");

    let bad = serde_json::json!([{"Id": "../escape"}]);
    assert_eq!(parse_containers(&bad), Err(Error::Unavailable));

    let images = serde_json::json!([
        {"Id":"sha256:abc","RepoTags":["nginx:1.27"],"Size":123,"Created":1700000000}
    ]);
    let images = parse_images(&images).unwrap();
    assert_eq!(images[0].references, vec!["nginx:1.27".to_owned()]);
    assert_eq!(images[0].size_bytes, 123);

    let networks = serde_json::json!([
        {"Id":"net1","Name":"bridge","Driver":"bridge","Scope":"local"}
    ]);
    let networks = parse_networks(&networks).unwrap();
    assert_eq!(networks[0].driver, "bridge");

    assert_eq!(
        parse_containers(&serde_json::json!({})),
        Err(Error::Unavailable)
    );
    assert_eq!(
        parse_images(&serde_json::json!({})),
        Err(Error::Unavailable)
    );
}

#[test]
fn metrics_without_a_cpu_baseline_are_not_approximated() {
    let value = serde_json::json!({
        "cpu_stats": {"cpu_usage": {"total_usage": 10}},
        "precpu_stats": {"cpu_usage": {"total_usage": 10}},
    });
    let metrics = parse_metrics(&value);
    assert_eq!(metrics.cpu_millicores, None);
    assert_eq!(metrics.memory_bytes, None);
    assert_eq!(metrics.network_rx_bytes, None);
}
