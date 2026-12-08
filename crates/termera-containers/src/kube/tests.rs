// SPDX-License-Identifier: GPL-3.0-only

//! Adapter tests over a scripted Kubernetes API fixture.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::Engine;
use sha1::{Digest, Sha1};
use termera_domain::{ConnectionId, Error, Owner, RequestContext, TenantId, UserId};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::*;
use crate::{
    action::{Action, Consent},
    exec::ExecRequest,
    logs::LogOptions,
    profile::{AccessPolicy, ContainerProfile, KubeconfigPolicy},
    stream::StreamControl,
};

static NEVER: fn() -> bool = || false;

const VERSION: &str = r#"{"major":"1","minor":"30","gitVersion":"v1.30.2"}"#;

type Route = (&'static str, Vec<Vec<u8>>);
type RouteTable = Arc<Vec<(String, Mutex<VecDeque<Vec<u8>>>)>>;

fn json(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn kube_error(code: u16, reason: &str) -> Vec<u8> {
    let body = format!(
        r#"{{"kind":"Status","status":"Failure","message":"{reason}","reason":"{reason}","code":{code}}}"#
    );
    format!(
        "HTTP/1.1 {code} Failure\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn chunked_text(body: &str) -> Vec<u8> {
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_vec();
    for part in body.as_bytes().chunks(32) {
        response.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        response.extend_from_slice(part);
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"0\r\n\r\n");
    response
}

fn ws_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x82];
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

struct Fixture {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start(routes: Vec<Route>, websocket: Option<Route>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes: RouteTable = Arc::new(
            routes
                .into_iter()
                .map(|(path, responses)| (path.to_owned(), Mutex::new(responses.into())))
                .collect(),
        );
        let websocket: Option<Arc<(String, Vec<Vec<u8>>)>> =
            websocket.map(|(path, messages)| Arc::new((path.to_owned(), messages)));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                let websocket = websocket.clone();
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buffer = [0_u8; 2048];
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
                    let text = String::from_utf8_lossy(&head).into_owned();
                    let path = text
                        .lines()
                        .next()
                        .and_then(|line| line.split(' ').nth(1))
                        .unwrap_or_default()
                        .to_owned();
                    recorded.lock().unwrap().push(path.clone());
                    let websocket = websocket
                        .as_ref()
                        .filter(|websocket| path.starts_with(websocket.0.as_str()));
                    if let Some(websocket) = websocket {
                        let key = text
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("sec-websocket-key")
                                    .then(|| value.trim().to_owned())
                            })
                            .unwrap_or_default();
                        let accept =
                            base64::engine::general_purpose::STANDARD.encode(Sha1::digest(
                                format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
                            ));
                        let response = format!(
                            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: v5.channel.k8s.io\r\n\r\n"
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        for message in &websocket.1 {
                            let _ = stream.write_all(&ws_frame(message)).await;
                        }
                        let _ = stream.write_all(&[0x88, 0x00]).await;
                        let _ = stream.flush().await;
                        return;
                    }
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
                                    .unwrap_or_else(|| kube_error(404, "NotFound"))
                            }
                        })
                        .unwrap_or_else(|| kube_error(404, "NotFound"));
                    let _ = stream.write_all(&response).await;
                    let _ = stream.flush().await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { port, seen, task }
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

fn context(owner: Owner) -> RequestContext<'static> {
    RequestContext::new(owner, Instant::now() + Duration::from_secs(30), &NEVER)
}

fn write_kubeconfig(directory: &Path, port: u16) -> PathBuf {
    let text = format!(
        r#"apiVersion: v1
kind: Config
current-context: fixture
clusters:
- cluster:
    server: http://127.0.0.1:{port}
  name: fixture
contexts:
- context:
    cluster: fixture
    namespace: default
    user: fixture-user
  name: fixture
users:
- name: fixture-user
  user:
    token: fixture-token
"#
    );
    let path = directory.join("config");
    std::fs::write(&path, text).unwrap();
    path
}

fn profile_with(path: PathBuf, access: AccessPolicy, id: u128) -> ContainerProfile {
    ContainerProfile::new(
        ConnectionId::new(id).unwrap(),
        "Cluster",
        ContainerEngine::Kubernetes,
        crate::profile::ContainerEndpoint::kubeconfig(path).unwrap(),
    )
    .unwrap()
    .with_kubeconfig_policy(KubeconfigPolicy::permissive())
    .unwrap()
    .with_access(access)
}

fn profile(path: PathBuf, access: AccessPolicy) -> ContainerProfile {
    profile_with(path, access, 5)
}

async fn connect(
    fixture: &Fixture,
    directory: &Path,
    access: AccessPolicy,
) -> Box<dyn ContainerConnection> {
    connect_with(fixture, directory, access, 5).await
}

async fn connect_with(
    fixture: &Fixture,
    directory: &Path,
    access: AccessPolicy,
    id: u128,
) -> Box<dyn ContainerConnection> {
    let path = write_kubeconfig(directory, fixture.port);
    let profile = profile_with(path, access, id);
    KubeProvider::new()
        .connect(context(owner(1)), &profile, None)
        .await
        .unwrap()
}

const PODS: &str = r#"{"items":[
  {"metadata":{"name":"web-1","namespace":"default","creationTimestamp":"2024-01-02T03:04:05Z"},
   "spec":{"nodeName":"node-1"},
   "status":{"phase":"Running","containerStatuses":[{"name":"app","restartCount":2}]}},
  {"metadata":{"name":"batch-0","namespace":"default"},
   "spec":{},
   "status":{"phase":"Pending","containerStatuses":[]}}
]}"#;

const DEPLOYMENT: &str = r#"{"metadata":{"name":"web","namespace":"default","uid":"uid-1","generation":4,"creationTimestamp":"2024-01-02T03:04:05Z"},
 "spec":{"replicas":2,"template":{"spec":{"containers":[{"name":"app","image":"nginx:1.27"}]}}},
 "status":{"readyReplicas":1,"availableReplicas":1}}"#;

const DEPLOYMENTS: &str = r#"{"items":[{"metadata":{"name":"web","namespace":"default","uid":"uid-1","generation":4,"creationTimestamp":"2024-01-02T03:04:05Z"},
 "spec":{"replicas":2,"template":{"spec":{"containers":[{"name":"app","image":"nginx:1.27"}]}}},
 "status":{"readyReplicas":1,"availableReplicas":1}}]}"#;

const SERVICES: &str = r#"{"items":[
  {"metadata":{"name":"web","namespace":"default"},
   "spec":{"type":"ClusterIP","clusterIP":"10.0.0.5","ports":[{"port":80}]}},
  {"metadata":{"name":"headless","namespace":"default"},
   "spec":{"type":"ClusterIP","clusterIP":"None","ports":[{"port":5432}]}}
]}"#;

const NAMESPACES: &str = r#"{"items":[
  {"metadata":{"name":"default"},"status":{"phase":"Active"}},
  {"metadata":{"name":"kube-system"},"status":{"phase":"Active"}}
]}"#;

#[tokio::test]
async fn cluster_resources_are_listed_in_a_stable_order() {
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            ("/api/v1/namespaces/default/pods", vec![json(PODS)]),
            ("/api/v1/namespaces/default/services", vec![json(SERVICES)]),
            (
                "/apis/apps/v1/namespaces/default/deployments",
                vec![json(DEPLOYMENTS)],
            ),
            ("/api/v1/namespaces", vec![json(NAMESPACES)]),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;

    let namespaces = connection.namespaces(context(owner(1))).await.unwrap();
    assert_eq!(namespaces.len(), 2);
    assert_eq!(namespaces[0].name, "default");
    assert_eq!(namespaces[0].status, "Active");

    let pods = connection.pods(context(owner(1)), "default").await.unwrap();
    assert_eq!(pods.len(), 2);
    assert_eq!(pods[0].name, "batch-0");
    assert_eq!(pods[0].phase, PodPhase::Pending);
    assert_eq!(pods[1].name, "web-1");
    assert_eq!(pods[1].phase, PodPhase::Running);
    assert_eq!(pods[1].node.as_deref(), Some("node-1"));
    assert_eq!(pods[1].restarts, 2);
    assert_eq!(pods[1].containers, vec!["app".to_owned()]);

    let deployments = connection
        .deployments(context(owner(1)), "default")
        .await
        .unwrap();
    assert_eq!(deployments[0].replicas, 2);
    assert_eq!(deployments[0].ready, 1);
    assert_eq!(deployments[0].image.as_deref(), Some("nginx:1.27"));

    let services = connection.services(context(owner(1)), "").await.unwrap();
    assert_eq!(services.len(), 2);
    assert_eq!(services[0].name, "headless");
    assert_eq!(services[0].cluster_ip, None);
    assert_eq!(services[1].cluster_ip.as_deref(), Some("10.0.0.5"));
    assert_eq!(services[1].ports, vec!["80".to_owned()]);
    assert!(fixture.paths()[2].starts_with("/api/v1/namespaces/default/pods"));
}

#[tokio::test]
async fn pod_metrics_use_the_metrics_api_and_are_not_approximated() {
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/apis/metrics.k8s.io/v1beta1/namespaces/default/pods/web-1",
                vec![json(
                    r#"{"metadata":{"name":"web-1"},"containers":[{"name":"app","usage":{"cpu":"150m","memory":"64Mi"}}]}"#,
                )],
            ),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;
    let metrics = connection
        .metrics(
            context(owner(1)),
            &ResourceRef::pod("default", "web-1").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(metrics.cpu_millicores, Some(150));
    assert_eq!(metrics.memory_bytes, Some(64 * 1024 * 1024));
    assert_eq!(
        connection
            .metrics(context(owner(1)), &ResourceRef::container("web").unwrap())
            .await
            .err(),
        Some(Error::Unsupported)
    );
}

#[tokio::test]
async fn log_lines_are_timestamped_and_cancellable() {
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/api/v1/namespaces/default/pods/web-1/log",
                vec![chunked_text(
                    "2024-01-02T03:04:05Z first\n2024-01-02T03:04:06Z second\n",
                )],
            ),
            (
                "/api/v1/namespaces/default/pods/web-1",
                vec![json(
                    r#"{"metadata":{"name":"web-1","namespace":"default"},"spec":{"containers":[{"name":"app"}]}}"#,
                )],
            ),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;
    let control = StreamControl::new();
    let mut stream = connection
        .logs(
            context(owner(1)),
            &ResourceRef::pod("default", "web-1").unwrap(),
            LogOptions::new().with_tail(10).unwrap(),
            &control,
        )
        .await
        .unwrap();
    let lines = stream.collect().await.unwrap();
    assert_eq!(
        lines
            .iter()
            .map(|line| (line.stream, line.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (crate::logs::LogStreamKind::Stdout, "first"),
            (crate::logs::LogStreamKind::Stdout, "second"),
        ]
    );
    assert_eq!(lines[0].timestamp, Some(1704164645));
    let paths = fixture.paths();
    assert!(paths[2].contains("container=app"));
    assert!(paths[2].contains("timestamps=1"));

    let control = StreamControl::new();
    let mut stream = connection
        .logs(
            context(owner(1)),
            &ResourceRef::pod("default", "web-1").unwrap(),
            LogOptions::new(),
            &control,
        )
        .await
        .unwrap();
    control.cancel();
    assert_eq!(stream.next().await.err(), Some(Error::Cancelled));
}

#[tokio::test]
async fn restarts_scale_and_deletes_require_a_matching_consent() {
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/apis/apps/v1/namespaces/default/deployments/web",
                vec![json(DEPLOYMENT)],
            ),
            (
                "/api/v1/namespaces/default/pods/web-1",
                vec![json(
                    r#"{"metadata":{"name":"web-1","namespace":"default","uid":"uid-2"},"status":{"phase":"Running"}}"#,
                )],
            ),
            (
                "/api/v1/namespaces/default/services/web",
                vec![json(
                    r#"{"metadata":{"name":"web","namespace":"default","uid":"uid-3"},"spec":{"type":"ClusterIP"}}"#,
                )],
            ),
            ("/api/v1/namespaces/staging", vec![json(
                r#"{"metadata":{"name":"staging","uid":"uid-4"},"status":{"phase":"Active"}}"#,
            )]),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;

    let restart = connection
        .plan(
            context(owner(1)),
            &Action::restart_deployment("default", "web").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        restart.preview(),
        "deployment default/web uid uid-1 generation 4 replicas 2"
    );
    assert!(!restart.destructive());
    let forged = Consent::forged(restart.token().wrapping_add(1));
    assert_eq!(
        connection
            .apply(context(owner(1)), &restart, forged)
            .await
            .err(),
        Some(Error::InvalidInput)
    );
    // The deployment route answers the PATCH with the same object.
    let outcome = connection
        .apply(context(owner(1)), &restart, Consent::approve(&restart))
        .await
        .unwrap();
    assert_eq!(outcome.operation, Operation::RestartDeployment);
    assert!(
        fixture
            .paths()
            .contains(&"/apis/apps/v1/namespaces/default/deployments/web".to_owned())
    );

    let scale = connection
        .plan(
            context(owner(1)),
            &Action::scale_deployment("default", "web", 5).unwrap(),
        )
        .await
        .unwrap();
    connection
        .apply(context(owner(1)), &scale, Consent::approve(&scale))
        .await
        .unwrap();
    let audit = connection.audit().entries();
    assert_eq!(audit.len(), 3);
    assert_eq!(audit[0].code, "invalid_input");
    assert_eq!(audit[2].operation, Operation::ScaleDeployment);
    assert_eq!(audit[2].code, "applied");

    let delete_pod = connection
        .plan(
            context(owner(1)),
            &Action::delete_pod("default", "web-1", Some(5)).unwrap(),
        )
        .await
        .unwrap();
    assert!(delete_pod.destructive());
    connection
        .apply(
            context(owner(1)),
            &delete_pod,
            Consent::approve(&delete_pod),
        )
        .await
        .unwrap();

    let delete_service = connection
        .plan(
            context(owner(1)),
            &Action::delete_service("default", "web").unwrap(),
        )
        .await
        .unwrap();
    connection
        .apply(
            context(owner(1)),
            &delete_service,
            Consent::approve(&delete_service),
        )
        .await
        .unwrap();

    let delete_namespace = connection
        .plan(
            context(owner(1)),
            &Action::delete_namespace("staging").unwrap(),
        )
        .await
        .unwrap();
    connection
        .apply(
            context(owner(1)),
            &delete_namespace,
            Consent::approve(&delete_namespace),
        )
        .await
        .unwrap();
    assert_eq!(connection.audit().entries().len(), 6);
}

#[tokio::test]
async fn a_changed_object_makes_the_plan_stale() {
    let changed = r#"{"metadata":{"name":"web","namespace":"default","uid":"uid-1","generation":5},"spec":{"replicas":3}}"#;
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/apis/apps/v1/namespaces/default/deployments/web",
                vec![json(DEPLOYMENT), json(changed)],
            ),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;
    let plan = connection
        .plan(
            context(owner(1)),
            &Action::restart_deployment("default", "web").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        connection
            .apply(context(owner(1)), &plan, Consent::approve(&plan))
            .await
            .err(),
        Some(Error::SourceChanged)
    );
    let audit = connection.audit().entries();
    assert_eq!(audit[0].code, "source_changed");
}

#[tokio::test]
async fn read_only_profiles_and_foreign_owners_are_refused() {
    let fixture = Fixture::start(vec![("/version", vec![json(VERSION)])], None).await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadOnly).await;
    let action = Action::delete_namespace("staging").unwrap();
    assert_eq!(
        connection.plan(context(owner(1)), &action).await.err(),
        Some(Error::PermissionDenied)
    );
    assert_eq!(fixture.paths(), vec!["/version".to_owned()]);
    assert_eq!(
        connection.pods(context(owner(2)), "default").await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        connection.containers(context(owner(1))).await.err(),
        Some(Error::Unsupported)
    );
    connection.close(context(owner(1))).await.unwrap();
    assert_eq!(
        connection.namespaces(context(owner(1))).await.err(),
        Some(Error::Unavailable)
    );
}

#[tokio::test]
async fn api_errors_map_to_the_stable_taxonomy() {
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/api/v1/namespaces/forbidden/",
                vec![kube_error(403, "Forbidden")],
            ),
            (
                "/api/v1/namespaces/missing/",
                vec![kube_error(404, "NotFound")],
            ),
            (
                "/apis/apps/v1/namespaces/conflict/",
                vec![kube_error(409, "Conflict")],
            ),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;
    assert_eq!(
        connection.pods(context(owner(1)), "forbidden").await.err(),
        Some(Error::PermissionDenied)
    );
    assert_eq!(
        connection.pods(context(owner(1)), "missing").await.err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        connection
            .deployments(context(owner(1)), "conflict")
            .await
            .err(),
        Some(Error::Conflict)
    );
    assert_eq!(
        connection.pods(context(owner(1)), "Not Valid").await.err(),
        Some(Error::InvalidInput)
    );
}

#[tokio::test]
async fn exec_runs_over_the_websocket_channel_protocol() {
    let mut stdout = vec![1_u8];
    stdout.extend_from_slice(b"uid=0\n");
    let mut failure = vec![3_u8];
    failure.extend_from_slice(
        br#"{"kind":"Status","status":"Failure","reason":"NonZeroExitCode","details":{"causes":[{"reason":"ExitCode","message":"7"}]}}"#,
    );
    let mut stderr = vec![2_u8];
    stderr.extend_from_slice(b"warning\n");
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/api/v1/namespaces/default/pods/web-1",
                vec![json(
                    r#"{"metadata":{"name":"web-1","namespace":"default"},"spec":{"containers":[{"name":"app"}]}}"#,
                )],
            ),
        ],
        Some((
            "/api/v1/namespaces/default/pods/web-1/exec",
            vec![stdout, stderr, failure],
        )),
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadWrite).await;
    let control = StreamControl::new();
    let request = ExecRequest::new(vec!["id".into()]).unwrap();
    let mut session = connection
        .exec(
            context(owner(1)),
            &ResourceRef::pod("default", "web-1").unwrap(),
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
            (ExecStreamKind::Stderr, "warning\n".to_owned()),
        ]
    );
    assert_eq!(session.wait().await.unwrap(), 7);
}

#[tokio::test]
async fn a_plan_is_bound_to_its_connection() {
    let fixture = Fixture::start(
        vec![
            ("/version", vec![json(VERSION)]),
            (
                "/apis/apps/v1/namespaces/default/deployments/web",
                vec![json(DEPLOYMENT)],
            ),
        ],
        None,
    )
    .await;
    let directory = tempfile::tempdir().unwrap();
    let first = connect_with(&fixture, directory.path(), AccessPolicy::ReadWrite, 5).await;
    let second = connect_with(&fixture, directory.path(), AccessPolicy::ReadWrite, 6).await;
    assert_eq!(first.connection(), ConnectionId::new(5).unwrap());
    assert_ne!(first.connection(), second.connection());

    let plan = first
        .plan(
            context(owner(1)),
            &Action::restart_deployment("default", "web").unwrap(),
        )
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

    // The deployment route also answers the PATCH.
    first
        .apply(context(owner(1)), &plan, Consent::approve(&plan))
        .await
        .unwrap();
    assert_eq!(first.audit().entries()[0].code, "applied");
}

#[tokio::test]
async fn a_read_only_profile_refuses_exec_and_inspection() {
    let fixture = Fixture::start(vec![("/version", vec![json(VERSION)])], None).await;
    let directory = tempfile::tempdir().unwrap();
    let connection = connect(&fixture, directory.path(), AccessPolicy::ReadOnly).await;
    assert!(!connection.capabilities().contains(Operation::Exec));
    assert!(!connection.capabilities().contains(Operation::DeletePod));
    assert_eq!(
        connection
            .inspect(
                context(owner(1)),
                &ResourceRef::pod("default", "web-1").unwrap()
            )
            .await
            .err(),
        Some(Error::Unsupported)
    );
    let control = StreamControl::new();
    let request = ExecRequest::new(vec!["id".into()]).unwrap();
    assert_eq!(
        connection
            .exec(
                context(owner(1)),
                &ResourceRef::pod("default", "web-1").unwrap(),
                request,
                &control,
            )
            .await
            .err(),
        Some(Error::PermissionDenied)
    );
    assert_eq!(fixture.paths(), vec!["/version".to_owned()]);
}

#[test]
fn kubernetes_since_is_relative_seconds() {
    assert_eq!(since_seconds(1_000, 1_060), 60);
    assert_eq!(since_seconds(2_000, 1_000), 1);
    assert_eq!(since_seconds(0, 1_000), 1_000);
    let options = LogOptions::new().with_since(1_000).with_tail(10).unwrap();
    let path = pod_log_path("default", "web-1", "app", &options);
    assert!(path.contains("sinceSeconds="), "{path}");
    assert!(!path.contains("sinceSeconds=1000"), "{path}");
    assert!(path.contains("tailLines=10"), "{path}");
}

#[test]
fn quantities_use_their_declared_units() {
    assert_eq!(parse_millicores("100m"), Some(100));
    assert_eq!(parse_millicores("1"), Some(1000));
    assert_eq!(parse_millicores("1500000n"), Some(2));
    assert_eq!(parse_millicores("500u"), Some(1));
    assert_eq!(parse_millicores("bogus"), None);
    assert_eq!(parse_bytes("64Mi"), Some(64 * 1024 * 1024));
    assert_eq!(parse_bytes("1Gi"), Some(1024 * 1024 * 1024));
    assert_eq!(parse_bytes("2K"), Some(2000));
    assert_eq!(parse_bytes("512"), Some(512));
    assert_eq!(parse_bytes("bogus"), None);
    assert_eq!(parse_exit_status(b"{}"), None);
}
