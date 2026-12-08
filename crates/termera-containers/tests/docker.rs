// SPDX-License-Identifier: GPL-3.0-only

//! Hosted lifecycle checks for the Docker and Podman Engine API adapters.
//!
//! The Containers workflow starts a real daemon and a fixture container, then
//! exports:
//!
//! - `TERMERA_TEST_DOCKER_{ENDPOINT,ENGINE,CONTAINER}`
//! - `TERMERA_TEST_PODMAN_{ENDPOINT,ENGINE,CONTAINER}`
//!
//! `ENDPOINT` is `unix:///path/to.sock` or `tcp://host:port`. The suite is
//! ignored by default because it needs a running runtime.

use std::{
    num::NonZeroU16,
    time::{Duration, Instant},
};

use termera_containers::{
    AccessPolicy, Action, Consent, ContainerConnection, ContainerEndpoint, ContainerEngine,
    ContainerProfile, ContainerProvider, ContainerTls, DockerProvider, ExecRequest, ExecStreamKind,
    LogOptions, Operation, PodmanProvider, ResourceRef, StreamControl,
};
use termera_domain::{ConnectionId, Error, Owner, RequestContext, TenantId, UserId};

const WAIT: Duration = Duration::from_secs(60);

struct Runtime {
    engine: ContainerEngine,
    endpoint: ContainerEndpoint,
    container: String,
}

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(7).unwrap(),
    }
}

fn context() -> RequestContext<'static> {
    RequestContext::new(owner(), Instant::now() + WAIT, &|| false)
}

fn endpoint(prefix: &str) -> Option<ContainerEndpoint> {
    let value = std::env::var(format!("{prefix}_ENDPOINT")).ok()?;
    if let Some(path) = value.strip_prefix("unix://") {
        return Some(ContainerEndpoint::unix(path).expect("valid socket path"));
    }
    let authority = value
        .strip_prefix("tcp://")
        .expect("unix:// or tcp:// endpoint");
    let (host, port) = authority.rsplit_once(':').expect("host:port");
    let port: NonZeroU16 = port.parse().expect("valid port");
    Some(ContainerEndpoint::tcp(host, port, ContainerTls::Disabled).expect("valid host"))
}

fn runtimes() -> Vec<Runtime> {
    let mut runtimes = Vec::new();
    for (prefix, engine) in [
        ("TERMERA_TEST_DOCKER", ContainerEngine::Docker),
        ("TERMERA_TEST_PODMAN", ContainerEngine::Podman),
    ] {
        if let Some(endpoint) = endpoint(prefix) {
            let container = std::env::var(format!("{prefix}_CONTAINER"))
                .unwrap_or_else(|_| "termera-fixture".to_owned());
            runtimes.push(Runtime {
                engine,
                endpoint,
                container,
            });
        }
    }
    assert!(
        !runtimes.is_empty(),
        "TERMERA_TEST_DOCKER_ENDPOINT or TERMERA_TEST_PODMAN_ENDPOINT is required"
    );
    runtimes
}

fn profile(runtime: &Runtime, access: AccessPolicy) -> ContainerProfile {
    ContainerProfile::new(
        ConnectionId::new(11).unwrap(),
        format!("{} fixture", runtime.engine),
        runtime.engine,
        runtime.endpoint.clone(),
    )
    .unwrap()
    .with_access(access)
}

async fn connect(runtime: &Runtime, access: AccessPolicy) -> Box<dyn ContainerConnection> {
    let profile = profile(runtime, access);
    let provider: std::sync::Arc<dyn ContainerProvider> = match runtime.engine {
        ContainerEngine::Docker => std::sync::Arc::new(DockerProvider::new()),
        _ => std::sync::Arc::new(PodmanProvider::new()),
    };
    provider
        .connect(context(), &profile, None)
        .await
        .unwrap_or_else(|error| panic!("connect {} failed: {error}", runtime.engine))
}

async fn fixture_id(connection: &dyn ContainerConnection, runtime: &Runtime) -> String {
    let containers = connection
        .containers(context())
        .await
        .expect("container listing");
    containers
        .iter()
        .find(|container| container.name == runtime.container)
        .unwrap_or_else(|| {
            panic!(
                "fixture container {} is not running; listing: {:?}",
                runtime.container,
                containers
                    .iter()
                    .map(|container| container.name.as_str())
                    .collect::<Vec<_>>()
            )
        })
        .id
        .clone()
}

#[tokio::test]
#[ignore = "requires a running Docker or Podman daemon"]
async fn engines_list_containers_images_and_networks() {
    for runtime in runtimes() {
        let connection = connect(&runtime, AccessPolicy::ReadWrite).await;
        assert_eq!(connection.engine(), runtime.engine);
        assert!(
            connection
                .capabilities()
                .contains(Operation::ListContainers)
        );
        assert!(!connection.capabilities().contains(Operation::ListPods));

        let id = fixture_id(connection.as_ref(), &runtime).await;
        assert!(!id.is_empty());
        let images = connection.images(context()).await.expect("image listing");
        assert!(
            !images.is_empty(),
            "the runtime has at least the fixture image"
        );
        let networks = connection
            .networks(context())
            .await
            .expect("network listing");
        assert!(!networks.is_empty());

        assert_eq!(
            connection.pods(context(), "default").await.err(),
            Some(Error::Unsupported)
        );
    }
}

#[tokio::test]
#[ignore = "requires a running Docker or Podman daemon"]
async fn logs_exec_and_metrics_cover_the_fixture_container() {
    for runtime in runtimes() {
        let connection = connect(&runtime, AccessPolicy::ReadWrite).await;
        let id = fixture_id(connection.as_ref(), &runtime).await;
        let target = ResourceRef::container(id.clone()).unwrap();

        let control = StreamControl::new();
        let mut stream = connection
            .logs(
                context(),
                &target,
                LogOptions::new().with_tail(100).unwrap(),
                &control,
            )
            .await
            .expect("log stream");
        let lines = stream.collect().await.expect("log lines");
        assert!(
            lines.iter().any(|line| line.text.contains("termera-ready")),
            "fixture logs: {:?}",
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
        );

        let control = StreamControl::new();
        let request = ExecRequest::new(vec!["echo".into(), "hello".into()])
            .unwrap()
            .with_stdin(false);
        let mut session = connection
            .exec(context(), &target, request, &control)
            .await
            .expect("exec session");
        let mut output = String::new();
        while let Some(chunk) = session.next().await.expect("exec output") {
            if chunk.stream == ExecStreamKind::Stdout {
                output.push_str(chunk.text().unwrap());
            }
        }
        session.close_stdin();
        let code = session.wait().await.expect("exit code");
        assert_eq!(code, 0);
        assert!(output.contains("hello"), "exec output: {output:?}");

        let metrics = connection.metrics(context(), &target).await.expect("stats");
        assert!(metrics.memory_bytes.is_some() || metrics.cpu_millicores.is_some());
    }
}

#[tokio::test]
#[ignore = "requires a running Docker or Podman daemon"]
async fn lifecycle_actions_are_confirmed_and_audited() {
    for runtime in runtimes() {
        let connection = connect(&runtime, AccessPolicy::ReadWrite).await;
        let id = fixture_id(connection.as_ref(), &runtime).await;

        let stop = connection
            .plan(context(), &Action::stop_container(id.clone(), 10).unwrap())
            .await
            .expect("stop plan");
        assert!(
            stop.preview().contains("running"),
            "preview: {}",
            stop.preview()
        );
        connection
            .apply(context(), &stop, Consent::approve(&stop))
            .await
            .expect("stop");

        let start = connection
            .plan(context(), &Action::start_container(id.clone()).unwrap())
            .await
            .expect("start plan");
        assert!(
            start.preview().contains("exited"),
            "preview: {}",
            start.preview()
        );
        connection
            .apply(context(), &start, Consent::approve(&start))
            .await
            .expect("start");

        let restart = connection
            .plan(context(), &Action::restart_container(id, 10).unwrap())
            .await
            .expect("restart plan");
        connection
            .apply(context(), &restart, Consent::approve(&restart))
            .await
            .expect("restart");

        let audit = connection.audit().entries();
        assert_eq!(audit.len(), 3);
        assert!(audit.iter().all(|entry| entry.code == "applied"));
        assert_eq!(audit[0].operation, Operation::StopContainer);
        assert_eq!(audit[2].operation, Operation::RestartContainer);
    }
}

#[tokio::test]
#[ignore = "requires a running Docker or Podman daemon"]
async fn read_only_profiles_and_missing_targets_fail_cleanly() {
    for runtime in runtimes() {
        let readonly = connect(&runtime, AccessPolicy::ReadOnly).await;
        let stop =
            Action::stop_container(fixture_id(readonly.as_ref(), &runtime).await, 10).unwrap();
        assert_eq!(
            readonly.plan(context(), &stop).await.err(),
            Some(Error::PermissionDenied)
        );
        let id = fixture_id(readonly.as_ref(), &runtime).await;
        let control = StreamControl::new();
        let request = ExecRequest::new(vec!["id".into()]).unwrap();
        assert_eq!(
            readonly
                .exec(
                    context(),
                    &ResourceRef::container(id).unwrap(),
                    request,
                    &control
                )
                .await
                .err(),
            Some(Error::PermissionDenied)
        );
        let missing = ResourceRef::container("termera-missing-container").unwrap();
        assert!(matches!(
            readonly
                .logs(
                    context(),
                    &missing,
                    LogOptions::new(),
                    &StreamControl::new()
                )
                .await
                .err(),
            Some(Error::NotFound)
        ));

        let writable = connect(&runtime, AccessPolicy::ReadWrite).await;
        assert_eq!(
            writable.metrics(context(), &missing).await.err(),
            Some(Error::NotFound)
        );
        writable.close(context()).await.expect("close");
        assert_eq!(
            writable.containers(context()).await.err(),
            Some(Error::Unavailable)
        );
    }
}
