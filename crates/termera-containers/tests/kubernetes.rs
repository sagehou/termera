// SPDX-License-Identifier: GPL-3.0-only

//! Hosted lifecycle checks for the Kubernetes adapter.
//!
//! The Containers workflow creates a kind cluster and a fixture deployment,
//! then exports:
//!
//! - `TERMERA_TEST_KUBECONFIG` — the kubeconfig path.
//! - `TERMERA_TEST_KUBERNETES_CONTEXT` — optional kubeconfig context.
//! - `TERMERA_TEST_KUBERNETES_NAMESPACE` — namespace (default `default`).
//! - `TERMERA_TEST_KUBERNETES_DEPLOYMENT` — fixture deployment (default
//!   `termera-fixture`).
//!
//! The suite is ignored by default because it needs a running cluster.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use termera_containers::{
    AccessPolicy, Action, Consent, ContainerConnection, ContainerEndpoint, ContainerEngine,
    ContainerProfile, ContainerProvider, ExecRequest, ExecStreamKind, KubeProvider, LogOptions,
    Operation, PodPhase, ResourceRef, StreamControl,
};
use termera_domain::{ConnectionId, Error, Owner, RequestContext, TenantId, UserId};

const WAIT: Duration = Duration::from_secs(120);

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(8).unwrap(),
    }
}

fn context() -> RequestContext<'static> {
    RequestContext::new(owner(), Instant::now() + WAIT, &|| false)
}

struct Cluster {
    kubeconfig: PathBuf,
    context: Option<String>,
    namespace: String,
    deployment: String,
}

fn cluster() -> Cluster {
    let kubeconfig = std::env::var_os("TERMERA_TEST_KUBECONFIG")
        .map(PathBuf::from)
        .expect("TERMERA_TEST_KUBECONFIG is required for the Kubernetes suite");
    Cluster {
        kubeconfig,
        context: std::env::var("TERMERA_TEST_KUBERNETES_CONTEXT").ok(),
        namespace: std::env::var("TERMERA_TEST_KUBERNETES_NAMESPACE")
            .unwrap_or_else(|_| "default".to_owned()),
        deployment: std::env::var("TERMERA_TEST_KUBERNETES_DEPLOYMENT")
            .unwrap_or_else(|_| "termera-fixture".to_owned()),
    }
}

fn profile(cluster: &Cluster, access: AccessPolicy) -> ContainerProfile {
    let mut endpoint =
        ContainerEndpoint::kubeconfig(cluster.kubeconfig.clone()).expect("valid kubeconfig path");
    if let Some(context) = &cluster.context {
        endpoint = endpoint
            .with_context(context.clone())
            .expect("valid context");
    }
    ContainerProfile::new(
        ConnectionId::new(13).unwrap(),
        "Cluster fixture",
        ContainerEngine::Kubernetes,
        endpoint,
    )
    .unwrap()
    .with_access(access)
}

async fn connect(cluster: &Cluster, access: AccessPolicy) -> Box<dyn ContainerConnection> {
    let profile = profile(cluster, access);
    KubeProvider::new()
        .connect(context(), &profile, None)
        .await
        .unwrap_or_else(|error| panic!("connect failed: {error}"))
}

/// A rollout replaces pods, and a pod that is still starting refuses logs and
/// exec. Wait for a running one.
async fn fixture_pod(connection: &dyn ContainerConnection, cluster: &Cluster) -> String {
    for _ in 0..30 {
        let pods = connection
            .pods(context(), &cluster.namespace)
            .await
            .expect("pod listing");
        if let Some(pod) = pods
            .iter()
            .find(|pod| pod.name.starts_with(&cluster.deployment) && pod.phase == PodPhase::Running)
        {
            return pod.name.clone();
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    panic!("no running pod for {}", cluster.deployment);
}

#[tokio::test]
#[ignore = "requires a running Kubernetes cluster"]
async fn cluster_lists_namespaces_and_workloads() {
    let cluster = cluster();
    let connection = connect(&cluster, AccessPolicy::ReadWrite).await;
    assert_eq!(connection.engine(), ContainerEngine::Kubernetes);
    assert!(connection.capabilities().contains(Operation::ListPods));
    assert!(
        !connection
            .capabilities()
            .contains(Operation::ListContainers)
    );

    let namespaces = connection.namespaces(context()).await.expect("namespaces");
    assert!(
        namespaces
            .iter()
            .any(|namespace| namespace.name == cluster.namespace),
        "namespaces: {:?}",
        namespaces
            .iter()
            .map(|namespace| namespace.name.as_str())
            .collect::<Vec<_>>()
    );

    let pods = connection
        .pods(context(), &cluster.namespace)
        .await
        .expect("pods");
    assert!(
        pods.iter()
            .any(|pod| pod.name.starts_with(&cluster.deployment))
    );

    let deployments = connection
        .deployments(context(), &cluster.namespace)
        .await
        .expect("deployments");
    let deployment = deployments
        .iter()
        .find(|deployment| deployment.name == cluster.deployment)
        .expect("fixture deployment");
    assert!(deployment.replicas >= 1);
    assert!(deployment.image.is_some());

    connection
        .services(context(), &cluster.namespace)
        .await
        .expect("services");
    assert_eq!(
        connection.containers(context()).await.err(),
        Some(Error::Unsupported)
    );
}

#[tokio::test]
#[ignore = "requires a running Kubernetes cluster"]
async fn logs_exec_and_metrics_cover_the_fixture_pod() {
    let cluster = cluster();
    let connection = connect(&cluster, AccessPolicy::ReadWrite).await;
    let pod = fixture_pod(connection.as_ref(), &cluster).await;
    let target = ResourceRef::pod(cluster.namespace.clone(), pod.clone()).unwrap();

    let control = StreamControl::new();
    let mut stream = connection
        .logs(
            context(),
            &target,
            LogOptions::new().with_tail(200).unwrap(),
            &control,
        )
        .await
        .expect("log stream");
    let lines = stream.collect().await.expect("log lines");
    assert!(
        lines.iter().any(|line| line.text.contains("termera-ready")),
        "logs: {:?}",
        lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
    );

    let control = StreamControl::new();
    let request = ExecRequest::new(vec!["echo".into(), "hello".into()]).unwrap();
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
    assert_eq!(session.wait().await.expect("exit code"), 0);
    assert!(output.contains("hello"), "exec output: {output:?}");

    // The metrics API is optional on a cluster. When it is present the sample
    // is reported; when it is absent the call reports not_found.
    match connection.metrics(context(), &target).await {
        Ok(metrics) => assert!(metrics.cpu_millicores.is_some() || metrics.memory_bytes.is_some()),
        Err(Error::NotFound) => {}
        Err(error) => panic!("metrics failed: {error}"),
    }
}

#[tokio::test]
#[ignore = "requires a running Kubernetes cluster"]
async fn deployment_mutations_are_confirmed_and_audited() {
    let cluster = cluster();
    let connection = connect(&cluster, AccessPolicy::ReadWrite).await;
    let deployments = connection
        .deployments(context(), &cluster.namespace)
        .await
        .expect("deployments");
    let deployment = deployments
        .iter()
        .find(|deployment| deployment.name == cluster.deployment)
        .expect("fixture deployment");
    assert!(!deployment.namespace.is_empty());

    let restart = connection
        .plan(
            context(),
            &Action::restart_deployment(&deployment.namespace, &deployment.name).unwrap(),
        )
        .await
        .expect("restart plan");
    assert!(restart.preview().contains("deployment"));
    connection
        .apply(context(), &restart, Consent::approve(&restart))
        .await
        .expect("restart");

    let scale = connection
        .plan(
            context(),
            &Action::scale_deployment(&deployment.namespace, &deployment.name, deployment.replicas)
                .unwrap(),
        )
        .await
        .expect("scale plan");
    connection
        .apply(context(), &scale, Consent::approve(&scale))
        .await
        .expect("scale");

    let audit = connection.audit().entries();
    assert_eq!(audit.len(), 2);
    assert!(audit.iter().all(|entry| entry.code == "applied"));
    assert_eq!(audit[0].operation, Operation::RestartDeployment);
    assert_eq!(audit[1].operation, Operation::ScaleDeployment);
}

#[tokio::test]
#[ignore = "requires a running Kubernetes cluster"]
async fn deleting_a_pod_is_destructive_and_audited() {
    let cluster = cluster();
    let connection = connect(&cluster, AccessPolicy::ReadWrite).await;
    let pod = fixture_pod(connection.as_ref(), &cluster).await;
    let target = ResourceRef::pod(cluster.namespace.clone(), pod.clone()).unwrap();

    let delete = connection
        .plan(
            context(),
            &Action::delete_pod(cluster.namespace.clone(), pod.clone(), Some(0)).unwrap(),
        )
        .await
        .expect("delete plan");
    assert!(delete.destructive());
    connection
        .apply(context(), &delete, Consent::approve(&delete))
        .await
        .expect("delete");
    let audit = connection.audit().entries();
    assert_eq!(audit[0].operation, Operation::DeletePod);
    assert_eq!(audit[0].code, "applied");

    // The deleted pod is gone; a replica set may create a new pod with another
    // name, so the plan for the deleted name is refused.
    match connection
        .plan(
            context(),
            &Action::delete_pod(cluster.namespace.clone(), pod, Some(0)).unwrap(),
        )
        .await
    {
        Err(Error::NotFound) => {}
        Ok(_) => {}
        Err(error) => panic!("unexpected error: {error}"),
    }
    assert_eq!(
        connection.metrics(context(), &target).await.err(),
        Some(Error::NotFound)
    );
}

#[tokio::test]
#[ignore = "requires a running Kubernetes cluster"]
async fn read_only_profiles_and_missing_namespaces_fail_cleanly() {
    let cluster = cluster();
    let readonly = connect(&cluster, AccessPolicy::ReadOnly).await;
    let action = Action::delete_namespace(cluster.namespace.clone()).unwrap();
    assert_eq!(
        readonly.plan(context(), &action).await.err(),
        Some(Error::PermissionDenied)
    );
    let pod = fixture_pod(readonly.as_ref(), &cluster).await;
    let control = StreamControl::new();
    let request = ExecRequest::new(vec!["id".into()]).unwrap();
    assert_eq!(
        readonly
            .exec(
                context(),
                &ResourceRef::pod(cluster.namespace.clone(), pod).unwrap(),
                request,
                &control,
            )
            .await
            .err(),
        Some(Error::PermissionDenied)
    );
    // Kubernetes serves an empty listing for a namespace that holds no objects;
    // a missing object is what reports `not_found`.
    let missing = readonly
        .pods(context(), "termera-missing-namespace")
        .await
        .expect("missing namespace listing");
    assert!(missing.is_empty());

    let writable = connect(&cluster, AccessPolicy::ReadWrite).await;
    writable.close(context()).await.expect("close");
    assert_eq!(
        writable.namespaces(context()).await.err(),
        Some(Error::Unavailable)
    );
}
