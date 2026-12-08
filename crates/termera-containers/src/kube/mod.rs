// SPDX-License-Identifier: GPL-3.0-only

//! The Kubernetes adapter.
//!
//! It speaks the Kubernetes HTTP API with the credentials and trust material of
//! one resolved kubeconfig context. Reads are bounded listings, log streams are
//! bounded and cancellable, exec uses the `v5.channel.k8s.io` WebSocket
//! subprotocol, and every mutation goes through an operator-confirmed plan.

mod kubeconfig;
mod ws;
mod yaml;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::Value;
use termera_domain::{CapabilityFuture, ConnectionId, Error, Owner, RequestContext};
use tokio::sync::{mpsc, oneshot};

use crate::{
    action::{Action, ActionOutcome, ActionPlan, AuditLog, Consent, now},
    exec::{
        EXEC_INPUT_QUEUE, EXEC_OUTPUT_QUEUE, ExecChunk, ExecRequest, ExecSession, ExecStreamKind,
    },
    http::{self, Client, MAX_BODY_BYTES, Request, Watch, status_error},
    logs::{LOG_QUEUE_DEPTH, LogBatch, LogBatcher, LogOptions, LogStream, send_batch},
    operation::{Operation, OperationSet},
    profile::{ContainerEndpoint, ContainerEngine, ContainerProfile},
    provider::{ContainerConnection, ContainerProvider, check_operation},
    resource::{
        ContainerDetail, DeploymentSummary, MAX_POD_CONTAINERS, NamespaceSummary, PodPhase,
        PodSummary, ResourceMetrics, ResourceRef, ServiceSummary, bounded, check_list_len,
    },
    stream::{CANCEL_POLL_INTERVAL, StreamActivity, StreamControl},
    validate::{encode_segment, valid_dns_label},
};

use crate::profile::KubeconfigPolicy;
use kubeconfig::{ResolvedKube, ServerUrl};

/// The operations a cluster connection implements.
fn cluster_capabilities() -> OperationSet {
    OperationSet::EMPTY
        .insert(Operation::ListNamespaces)
        .insert(Operation::ListPods)
        .insert(Operation::ListDeployments)
        .insert(Operation::ListServices)
        .insert(Operation::Logs)
        .insert(Operation::Exec)
        .insert(Operation::Metrics)
        .insert(Operation::DeletePod)
        .insert(Operation::RestartDeployment)
        .insert(Operation::ScaleDeployment)
        .insert(Operation::DeleteDeployment)
        .insert(Operation::DeleteService)
        .insert(Operation::DeleteNamespace)
}

/// The Kubernetes provider. It resolves one kubeconfig context per connection.
pub struct KubeProvider;

impl KubeProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for KubeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainerProvider for KubeProvider {
    fn engine(&self) -> ContainerEngine {
        ContainerEngine::Kubernetes
    }

    fn capabilities(&self) -> OperationSet {
        cluster_capabilities()
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a ContainerProfile,
        _credential: Option<&termera_security::SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn ContainerConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != ContainerEngine::Kubernetes {
                return Err(Error::InvalidInput);
            }
            let ContainerEndpoint::Kubeconfig {
                path,
                context,
                namespace,
            } = profile.endpoint()
            else {
                return Err(Error::InvalidInput);
            };
            let policy: KubeconfigPolicy = profile.kubeconfig_policy();
            let resolved =
                kubeconfig::load(path, policy, context.as_deref(), namespace.as_deref())?;
            let client = cluster_client(&resolved)?;
            let mut api = KubeApi {
                client,
                base_path: resolved.server.base_path.clone(),
                token: resolved.token,
                version: String::new(),
            };
            let watch = Watch::Request(request);
            api.version = api.fetch_version(watch).await?;
            let default_namespace = resolved
                .namespace
                .clone()
                .unwrap_or_else(|| "default".to_owned());
            let capabilities = cluster_capabilities();
            let capabilities = if profile.read_only() {
                capabilities.intersection(OperationSet::READ_ONLY)
            } else {
                capabilities
            };
            Ok(Box::new(KubeConnection {
                api,
                connection: profile.id(),
                owner: request.owner(),
                read_only: profile.read_only(),
                capabilities,
                audit: AuditLog::default(),
                default_namespace,
                closed: AtomicBool::new(false),
            }) as Box<dyn ContainerConnection>)
        })
    }
}

fn cluster_client(resolved: &ResolvedKube) -> Result<Client, Error> {
    let server: &ServerUrl = &resolved.server;
    if !server.is_https() {
        if resolved.certificate.is_some() || resolved.insecure {
            return Err(Error::InvalidInput);
        }
        return Ok(Client::plain_tcp(server.host.clone(), server.port));
    }
    let identity = match (&resolved.certificate, &resolved.key) {
        (Some(certificate), Some(key)) => Some((
            crate::tls::certificates(certificate)?,
            crate::tls::private_key(key.as_bytes())?,
        )),
        (None, None) => None,
        _ => return Err(Error::InvalidInput),
    };
    let config = if resolved.insecure {
        crate::tls::insecure_client_config(identity)?
    } else {
        crate::tls::client_config(crate::tls::roots(resolved.ca.as_deref())?, identity)?
    };
    let server_name = resolved
        .tls_server_name
        .clone()
        .unwrap_or_else(|| server.host.clone());
    Ok(Client::tls_tcp(
        server.host.clone(),
        server.port,
        config,
        server_name,
    ))
}

struct KubeApi {
    client: Client,
    base_path: String,
    token: Option<termera_security::SecretBytes>,
    /// The cluster's advertised version, retained for diagnostics.
    version: String,
}

impl KubeApi {
    async fn fetch_version(&self, watch: Watch<'_>) -> Result<String, Error> {
        let value = self.get_json("/version", watch).await?;
        Ok(bounded(
            value
                .get("gitVersion")
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
        ))
    }

    async fn get_json(&self, path: &str, watch: Watch<'_>) -> Result<Value, Error> {
        let mut response = self.send("GET", path, None, None, watch).await?;
        let status = response.status();
        if !(200..=299).contains(&status) {
            return Err(response_error(status, &mut response, watch).await);
        }
        let body = response.read_body(MAX_BODY_BYTES, watch).await?;
        serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        watch: Watch<'_>,
    ) -> Result<http::Response, Error> {
        let target = format!("{}{}", self.base_path, path);
        let authorization = match &self.token {
            Some(token) => {
                let text =
                    std::str::from_utf8(token.as_bytes()).map_err(|_| Error::InvalidInput)?;
                Some(format!("Bearer {text}"))
            }
            None => None,
        };
        let mut headers: Vec<(&str, &str)> = vec![("Accept", "application/json")];
        if let Some(content_type) = content_type {
            headers.push(("Content-Type", content_type));
        }
        if let Some(value) = &authorization {
            headers.push(("Authorization", value.as_str()));
        }
        let request = Request {
            method,
            path: &target,
            headers: &headers,
            body,
        };
        self.client.send(request, watch).await
    }

    async fn mutate(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        watch: Watch<'_>,
    ) -> Result<(), Error> {
        let mut response = self.send(method, path, content_type, body, watch).await?;
        let status = response.status();
        if (200..=299).contains(&status) {
            return Ok(());
        }
        Err(response_error(status, &mut response, watch).await)
    }
}

async fn response_error(status: u16, response: &mut http::Response, watch: Watch<'_>) -> Error {
    let body = response
        .read_body(64 * 1024, watch)
        .await
        .unwrap_or_default();
    status_body_error(status, &body)
}

fn status_body_error(status: u16, body: &[u8]) -> Error {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if let Some(reason) = value.get("reason").and_then(Value::as_str) {
        match reason {
            "NotFound" => return Error::NotFound,
            "Forbidden" => return Error::PermissionDenied,
            "Unauthorized" => return Error::AuthenticationFailed,
            "Conflict" | "AlreadyExists" => return Error::Conflict,
            "Invalid" | "BadRequest" => return Error::InvalidInput,
            "Timeout" | "ServerTimeout" => return Error::DeadlineExceeded,
            "TooManyRequests" => return Error::ResourceExhausted,
            "ServiceUnavailable" | "InternalError" => return Error::Unavailable,
            _ => {}
        }
    }
    status_error(status)
}

/// A live cluster connection.
pub(crate) struct KubeConnection {
    api: KubeApi,
    connection: ConnectionId,
    owner: Owner,
    read_only: bool,
    capabilities: OperationSet,
    audit: AuditLog,
    default_namespace: String,
    closed: AtomicBool,
}

impl KubeConnection {
    fn ensure(&self, request: RequestContext<'_>) -> Result<(), Error> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        request.check()?;
        if request.owner() != self.owner {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    fn require(&self, operation: Operation) -> Result<(), Error> {
        check_operation(self.capabilities, self.read_only, operation)
    }

    /// An empty request selects the profile's default namespace.
    fn namespace<'a>(&'a self, requested: &'a str) -> Result<&'a str, Error> {
        if requested.is_empty() {
            return Ok(self.default_namespace.as_str());
        }
        if !valid_dns_label(requested) {
            return Err(Error::InvalidInput);
        }
        Ok(requested)
    }

    async fn list_namespaces(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<NamespaceSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListNamespaces)?;
        let value = self
            .api
            .get_json("/api/v1/namespaces", Watch::Request(request))
            .await?;
        parse_namespaces(&value)
    }

    async fn list_pods(
        &self,
        request: RequestContext<'_>,
        namespace: &str,
    ) -> Result<Vec<PodSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListPods)?;
        let namespace = self.namespace(namespace)?;
        let path = format!("/api/v1/namespaces/{}/pods", encode_segment(namespace));
        let value = self.api.get_json(&path, Watch::Request(request)).await?;
        parse_pods(&value)
    }

    async fn list_deployments(
        &self,
        request: RequestContext<'_>,
        namespace: &str,
    ) -> Result<Vec<DeploymentSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListDeployments)?;
        let namespace = self.namespace(namespace)?;
        let path = format!(
            "/apis/apps/v1/namespaces/{}/deployments",
            encode_segment(namespace)
        );
        let value = self.api.get_json(&path, Watch::Request(request)).await?;
        parse_deployments(&value)
    }

    async fn list_services(
        &self,
        request: RequestContext<'_>,
        namespace: &str,
    ) -> Result<Vec<ServiceSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListServices)?;
        let namespace = self.namespace(namespace)?;
        let path = format!("/api/v1/namespaces/{}/services", encode_segment(namespace));
        let value = self.api.get_json(&path, Watch::Request(request)).await?;
        parse_services(&value)
    }

    async fn pod_metrics(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
    ) -> Result<ResourceMetrics, Error> {
        self.ensure(request)?;
        self.require(Operation::Metrics)?;
        let ResourceRef::Pod { namespace, name } = target else {
            return Err(Error::Unsupported);
        };
        let namespace = self.namespace(namespace)?;
        let path = format!(
            "/apis/metrics.k8s.io/v1beta1/namespaces/{}/pods/{}",
            encode_segment(namespace),
            encode_segment(name)
        );
        let value = self.api.get_json(&path, Watch::Request(request)).await?;
        Ok(parse_pod_metrics(&value))
    }

    async fn pod_logs(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
        options: LogOptions,
        control: &StreamControl,
    ) -> Result<LogStream, Error> {
        self.ensure(request)?;
        self.require(Operation::Logs)?;
        let ResourceRef::Pod { namespace, name } = target else {
            return Err(Error::Unsupported);
        };
        let namespace = self.namespace(namespace)?.to_owned();
        let activity = StreamActivity::new(control.clone(), request.deadline(), Arc::new(|| {}));
        let container = self
            .container(
                Watch::Stream(&activity),
                namespace.as_str(),
                name,
                options.container.as_deref(),
            )
            .await?;
        let path = pod_log_path(&namespace, name, &container, &options);
        let mut response = self
            .api
            .send("GET", &path, None, None, Watch::Stream(&activity))
            .await?;
        let status = response.status();
        if status != 200 {
            return Err(response_error(status, &mut response, Watch::Stream(&activity)).await);
        }
        let (sender, receiver) = mpsc::channel(LOG_QUEUE_DEPTH);
        let worker = activity.clone();
        tokio::spawn(async move {
            let result = pump_logs(&mut response, &sender, &worker).await;
            match result {
                Ok(()) => worker.complete(),
                Err(error) => {
                    let _ = sender.send(Err(error)).await;
                    worker.complete();
                }
            }
        });
        Ok(LogStream::new(receiver, activity))
    }

    /// Resolve the container of a pod. A single-container pod needs no explicit
    /// selection; anything else must name the container.
    async fn container(
        &self,
        watch: Watch<'_>,
        namespace: &str,
        pod: &str,
        requested: Option<&str>,
    ) -> Result<String, Error> {
        if let Some(container) = requested {
            if !valid_dns_label(container) {
                return Err(Error::InvalidInput);
            }
            return Ok(container.to_owned());
        }
        let path = format!(
            "/api/v1/namespaces/{}/pods/{}",
            encode_segment(namespace),
            encode_segment(pod)
        );
        let value = self.api.get_json(&path, watch).await?;
        let containers = value
            .get("spec")
            .and_then(|spec| spec.get("containers"))
            .and_then(Value::as_array)
            .ok_or(Error::Unavailable)?;
        match containers.as_slice() {
            [container] => container
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(Error::Unavailable),
            _ => Err(Error::InvalidInput),
        }
    }

    async fn pod_exec(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
        spec: ExecRequest,
        control: &StreamControl,
    ) -> Result<ExecSession, Error> {
        self.ensure(request)?;
        self.require(Operation::Exec)?;
        let ResourceRef::Pod { namespace, name } = target else {
            return Err(Error::Unsupported);
        };
        let namespace = self.namespace(namespace)?.to_owned();
        let activity = StreamActivity::new(control.clone(), request.deadline(), Arc::new(|| {}));
        let container = self
            .container(
                Watch::Stream(&activity),
                namespace.as_str(),
                name,
                spec.container(),
            )
            .await?;
        let mut path = format!(
            "/api/v1/namespaces/{}/pods/{}/exec?container={}&stdout=1&stderr=1&stdin={}&tty={}",
            encode_segment(&namespace),
            encode_segment(name),
            encode_segment(&container),
            u8::from(spec.stdin()),
            u8::from(spec.tty())
        );
        for argument in spec.command() {
            path.push_str("&command=");
            path.push_str(&encode_segment(argument));
        }
        let authorization = match &self.api.token {
            Some(token) => {
                let text =
                    std::str::from_utf8(token.as_bytes()).map_err(|_| Error::InvalidInput)?;
                Some(format!("Bearer {text}"))
            }
            None => None,
        };
        let (writer, reader) = ws::open(
            &self.api.client,
            &format!("{}{}", self.api.base_path, path),
            authorization.as_deref(),
            Watch::Stream(&activity),
        )
        .await?;
        let (input_sender, input) = mpsc::channel(EXEC_INPUT_QUEUE);
        let (output, output_receiver) = mpsc::channel(EXEC_OUTPUT_QUEUE);
        let (exit, exit_receiver) = oneshot::channel();
        let worker = KubeExecWorker {
            reader,
            writer,
            activity: activity.clone(),
            input,
            output,
            exit,
        };
        let task = tokio::spawn(worker.run());
        Ok(ExecSession::new(
            activity,
            input_sender,
            output_receiver,
            exit_receiver,
            task,
        ))
    }

    /// Describe the current state a workload mutation would change.
    async fn preview_action(&self, action: &Action, watch: Watch<'_>) -> Result<String, Error> {
        match action {
            Action::DeletePod {
                namespace, name, ..
            } => {
                let path = format!(
                    "/api/v1/namespaces/{}/pods/{}",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                let value = self.api.get_json(&path, watch).await?;
                let uid = metadata_text(&value, "uid")?;
                let phase = value
                    .get("status")
                    .and_then(|status| status.get("phase"))
                    .and_then(Value::as_str)
                    .unwrap_or("Unknown");
                Ok(bounded(&format!(
                    "pod {namespace}/{name} uid {uid} phase {phase}"
                )))
            }
            Action::RestartDeployment { namespace, name }
            | Action::ScaleDeployment {
                namespace, name, ..
            }
            | Action::DeleteDeployment { namespace, name } => {
                let path = format!(
                    "/apis/apps/v1/namespaces/{}/deployments/{}",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                let value = self.api.get_json(&path, watch).await?;
                let uid = metadata_text(&value, "uid")?;
                let generation = value
                    .get("metadata")
                    .and_then(|metadata| metadata.get("generation"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let replicas = count(value.get("spec").and_then(|spec| spec.get("replicas")));
                Ok(bounded(&format!(
                    "deployment {namespace}/{name} uid {uid} generation {generation} replicas {replicas}"
                )))
            }
            Action::DeleteService { namespace, name } => {
                let path = format!(
                    "/api/v1/namespaces/{}/services/{}",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                let value = self.api.get_json(&path, watch).await?;
                let uid = metadata_text(&value, "uid")?;
                let kind = value
                    .get("spec")
                    .and_then(|spec| spec.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("ClusterIP");
                Ok(bounded(&format!(
                    "service {namespace}/{name} uid {uid} type {kind}"
                )))
            }
            Action::DeleteNamespace { name } => {
                let path = format!("/api/v1/namespaces/{}", encode_segment(name));
                let value = self.api.get_json(&path, watch).await?;
                let uid = metadata_text(&value, "uid")?;
                let phase = value
                    .get("status")
                    .and_then(|status| status.get("phase"))
                    .and_then(Value::as_str)
                    .unwrap_or("Unknown");
                Ok(bounded(&format!(
                    "namespace {name} uid {uid} phase {phase}"
                )))
            }
            _ => Err(Error::Unsupported),
        }
    }

    async fn plan_action(
        &self,
        request: RequestContext<'_>,
        action: &Action,
    ) -> Result<ActionPlan, Error> {
        self.ensure(request)?;
        self.require(action.operation())?;
        let preview = self.preview_action(action, Watch::Request(request)).await?;
        Ok(ActionPlan::new(
            ContainerEngine::Kubernetes,
            self.connection,
            action.clone(),
            preview,
        ))
    }

    async fn apply_action(
        &self,
        request: RequestContext<'_>,
        plan: &ActionPlan,
        consent: Consent,
    ) -> Result<ActionOutcome, Error> {
        let started = now();
        let result = self.checked_apply(request, plan, consent).await;
        self.audit.record_outcome(plan, started, result);
        result?;
        Ok(ActionOutcome::applied(plan))
    }

    /// Refuse a foreign plan or a mismatched consent, then run the plan. The
    /// caller records the outcome, so a refused attempt is audited too.
    async fn checked_apply(
        &self,
        request: RequestContext<'_>,
        plan: &ActionPlan,
        consent: Consent,
    ) -> Result<(), Error> {
        self.ensure(request)?;
        if plan.engine() != ContainerEngine::Kubernetes || plan.connection() != self.connection {
            return Err(Error::InvalidInput);
        }
        self.require(plan.operation())?;
        if !consent.authorizes(plan) {
            return Err(Error::InvalidInput);
        }
        self.execute_action(plan, Watch::Request(request)).await
    }

    /// Re-read the object, refuse a stale plan, and dispatch the mutation.
    async fn execute_action(&self, plan: &ActionPlan, watch: Watch<'_>) -> Result<(), Error> {
        let current = self.preview_action(plan.action(), watch).await?;
        if current != plan.preview() {
            return Err(Error::SourceChanged);
        }
        self.dispatch(plan.action(), watch).await
    }

    async fn dispatch(&self, action: &Action, watch: Watch<'_>) -> Result<(), Error> {
        match action {
            Action::DeletePod {
                namespace,
                name,
                grace_secs,
            } => {
                let path = format!(
                    "/api/v1/namespaces/{}/pods/{}",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                match grace_secs {
                    Some(grace) => {
                        let body = format!("{{\"gracePeriodSeconds\":{grace}}}");
                        self.api
                            .mutate(
                                "DELETE",
                                &path,
                                Some("application/json"),
                                Some(body.as_bytes()),
                                watch,
                            )
                            .await
                    }
                    None => self.api.mutate("DELETE", &path, None, None, watch).await,
                }
            }
            Action::RestartDeployment { namespace, name } => {
                let path = format!(
                    "/apis/apps/v1/namespaces/{}/deployments/{}",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                let body = format!(
                    "{{\"spec\":{{\"template\":{{\"metadata\":{{\"annotations\":{{\"kubectl.kubernetes.io/restartedAt\":\"{}\"}}}}}}}}}}",
                    rfc3339_now()
                );
                self.api
                    .mutate(
                        "PATCH",
                        &path,
                        Some("application/strategic-merge-patch+json"),
                        Some(body.as_bytes()),
                        watch,
                    )
                    .await
            }
            Action::ScaleDeployment {
                namespace,
                name,
                replicas,
            } => {
                let path = format!(
                    "/apis/apps/v1/namespaces/{}/deployments/{}/scale",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                let body = format!("{{\"spec\":{{\"replicas\":{replicas}}}}}");
                self.api
                    .mutate(
                        "PATCH",
                        &path,
                        Some("application/merge-patch+json"),
                        Some(body.as_bytes()),
                        watch,
                    )
                    .await
            }
            Action::DeleteDeployment { namespace, name } => {
                let path = format!(
                    "/apis/apps/v1/namespaces/{}/deployments/{}?propagationPolicy=Background",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                self.api.mutate("DELETE", &path, None, None, watch).await
            }
            Action::DeleteService { namespace, name } => {
                let path = format!(
                    "/api/v1/namespaces/{}/services/{}?propagationPolicy=Background",
                    encode_segment(namespace),
                    encode_segment(name)
                );
                self.api.mutate("DELETE", &path, None, None, watch).await
            }
            Action::DeleteNamespace { name } => {
                let path = format!("/api/v1/namespaces/{}", encode_segment(name));
                self.api.mutate("DELETE", &path, None, None, watch).await
            }
            _ => Err(Error::Unsupported),
        }
    }
}

impl ContainerConnection for KubeConnection {
    fn engine(&self) -> ContainerEngine {
        ContainerEngine::Kubernetes
    }

    fn connection(&self) -> ConnectionId {
        self.connection
    }

    fn capabilities(&self) -> OperationSet {
        self.capabilities
    }

    fn version(&self) -> Option<&str> {
        Some(&self.api.version)
    }

    fn audit(&self) -> &AuditLog {
        &self.audit
    }

    fn containers<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<crate::resource::ContainerSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn inspect<'a>(
        &'a self,
        request: RequestContext<'a>,
        _target: &'a ResourceRef,
    ) -> CapabilityFuture<'a, ContainerDetail> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn images<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<crate::resource::ImageSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn networks<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<crate::resource::NetworkSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn namespaces<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<NamespaceSummary>> {
        Box::pin(async move { self.list_namespaces(request).await })
    }

    fn pods<'a>(
        &'a self,
        request: RequestContext<'a>,
        namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<PodSummary>> {
        Box::pin(async move { self.list_pods(request, namespace).await })
    }

    fn deployments<'a>(
        &'a self,
        request: RequestContext<'a>,
        namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<DeploymentSummary>> {
        Box::pin(async move { self.list_deployments(request, namespace).await })
    }

    fn services<'a>(
        &'a self,
        request: RequestContext<'a>,
        namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<ServiceSummary>> {
        Box::pin(async move { self.list_services(request, namespace).await })
    }

    fn metrics<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
    ) -> CapabilityFuture<'a, ResourceMetrics> {
        Box::pin(async move { self.pod_metrics(request, target).await })
    }

    fn logs<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
        options: LogOptions,
        control: &'a StreamControl,
    ) -> CapabilityFuture<'a, LogStream> {
        Box::pin(async move { self.pod_logs(request, target, options, control).await })
    }

    fn exec<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
        exec: ExecRequest,
        control: &'a StreamControl,
    ) -> CapabilityFuture<'a, ExecSession> {
        Box::pin(async move { self.pod_exec(request, target, exec, control).await })
    }

    fn plan<'a>(
        &'a self,
        request: RequestContext<'a>,
        action: &'a Action,
    ) -> CapabilityFuture<'a, ActionPlan> {
        Box::pin(async move { self.plan_action(request, action).await })
    }

    fn apply<'a>(
        &'a self,
        request: RequestContext<'a>,
        plan: &'a ActionPlan,
        consent: Consent,
    ) -> CapabilityFuture<'a, ActionOutcome> {
        Box::pin(async move { self.apply_action(request, plan, consent).await })
    }

    fn close<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()> {
        Box::pin(async move {
            self.ensure(request)?;
            self.closed.store(true, Ordering::Release);
            Ok(())
        })
    }
}

/// The worker that owns one Kubernetes exec WebSocket.
struct KubeExecWorker {
    reader: ws::WsReadHalf,
    writer: ws::WsWriteHalf,
    activity: StreamActivity,
    input: mpsc::Receiver<Vec<u8>>,
    output: mpsc::Sender<Result<ExecChunk, Error>>,
    exit: oneshot::Sender<Result<i32, Error>>,
}

impl KubeExecWorker {
    async fn run(self) {
        let Self {
            mut reader,
            mut writer,
            activity,
            mut input,
            output,
            exit,
        } = self;
        let mut input_open = true;
        let mut failure: Option<Error> = None;
        let mut exit_code: Option<i32> = None;
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        loop {
            tokio::select! {
                item = input.recv(), if input_open => {
                    match item {
                        Some(bytes) => {
                            let mut frame = Vec::with_capacity(bytes.len() + 1);
                            frame.push(ws::ExecChannel::Stdin.code());
                            frame.extend_from_slice(&bytes);
                            if writer.write_binary(&frame).await.is_err() {
                                break;
                            }
                        }
                        None => {
                            input_open = false;
                            let _ = writer.write_close().await;
                        }
                    }
                }
                event = reader.next_event() => {
                    match event {
                        Ok(ws::WsEvent::Message(frame)) => {
                            if let Err(error) =
                                handle_exec_frame(&output, &activity, &frame, &mut exit_code).await
                            {
                                failure = Some(error);
                                break;
                            }
                        }
                        Ok(ws::WsEvent::Ping(payload)) => {
                            if writer.write_pong(&payload).await.is_err() {
                                break;
                            }
                        }
                        Ok(ws::WsEvent::Closed) => break,
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                }
                _ = tick.tick() => {
                    if activity.check().is_err() {
                        break;
                    }
                }
            }
        }
        let _ = writer.write_close().await;
        let result = match failure {
            Some(error) => Err(error),
            None => Ok(exit_code.unwrap_or(0)),
        };
        let _ = exit.send(result);
        activity.complete();
    }
}

async fn handle_exec_frame(
    output: &mpsc::Sender<Result<ExecChunk, Error>>,
    activity: &StreamActivity,
    frame: &[u8],
    exit_code: &mut Option<i32>,
) -> Result<(), Error> {
    let Some((channel, payload)) = frame.split_first() else {
        return Ok(());
    };
    match ws::ExecChannel::parse(*channel)? {
        ws::ExecChannel::Stdout => {
            crate::exec::send_chunk(output, ExecStreamKind::Stdout, payload.to_vec(), activity)
                .await
        }
        ws::ExecChannel::Stderr => {
            crate::exec::send_chunk(output, ExecStreamKind::Stderr, payload.to_vec(), activity)
                .await
        }
        ws::ExecChannel::Error => {
            *exit_code = parse_exit_status(payload).or(*exit_code);
            Ok(())
        }
        ws::ExecChannel::Stdin | ws::ExecChannel::Resize => Ok(()),
    }
}

/// The exit status is delivered as a Kubernetes `Status` object.
fn parse_exit_status(payload: &[u8]) -> Option<i32> {
    let value: Value = serde_json::from_slice(payload).ok()?;
    if let Some(causes) = value
        .get("details")
        .and_then(|details| details.get("causes"))
        .and_then(Value::as_array)
    {
        for cause in causes {
            if cause.get("reason").and_then(Value::as_str) == Some("ExitCode") {
                return cause
                    .get("message")
                    .and_then(Value::as_str)
                    .and_then(|code| code.parse().ok());
            }
        }
    }
    match value.get("reason").and_then(Value::as_str) {
        Some("NonZeroExitCode") => Some(1),
        _ => None,
    }
}

fn rfc3339_now() -> String {
    chrono::DateTime::from_timestamp(now(), 0)
        .map(|value| value.to_rfc3339())
        .unwrap_or_else(|| now().to_string())
}

/// Build the log request of one pod. `sinceSeconds` is relative to the request,
/// so the option's absolute Unix timestamp is converted at this boundary.
fn pod_log_path(namespace: &str, pod: &str, container: &str, options: &LogOptions) -> String {
    let mut path = format!(
        "/api/v1/namespaces/{}/pods/{}/log?container={}&timestamps=1&follow={}",
        encode_segment(namespace),
        encode_segment(pod),
        encode_segment(container),
        u8::from(options.follow)
    );
    if let Some(tail) = options.tail {
        path.push_str(&format!("&tailLines={tail}"));
    }
    if let Some(since) = options.since {
        path.push_str(&format!("&sinceSeconds={}", since_seconds(since, now())));
    }
    path
}

/// Convert an absolute Unix timestamp into the relative seconds the Kubernetes
/// log API expects. A future timestamp becomes the smallest positive window.
fn since_seconds(since: i64, now: i64) -> u32 {
    let elapsed = now.saturating_sub(since).max(1);
    u32::try_from(elapsed).unwrap_or(u32::MAX)
}

async fn pump_logs(
    response: &mut http::Response,
    sender: &mpsc::Sender<Result<LogBatch, Error>>,
    activity: &StreamActivity,
) -> Result<(), Error> {
    let mut batcher = LogBatcher::new(true);
    loop {
        let Some(chunk) = response
            .read_up_to(16 * 1024, Watch::Stream(activity))
            .await?
        else {
            break;
        };
        for batch in batcher.push(crate::logs::LogStreamKind::Stdout, &chunk)? {
            send_batch(sender, batch, activity).await?;
        }
    }
    for batch in batcher.finish()? {
        send_batch(sender, batch, activity).await?;
    }
    Ok(())
}

fn parse_namespaces(value: &Value) -> Result<Vec<NamespaceSummary>, Error> {
    let items = items(value)?;
    let mut namespaces = Vec::with_capacity(items.len());
    for item in items {
        let name = metadata_text(item, "name")?;
        if !valid_dns_label(name) {
            return Err(Error::Unavailable);
        }
        namespaces.push(NamespaceSummary {
            name: name.to_owned(),
            status: bounded(
                item.get("status")
                    .and_then(|status| status.get("phase"))
                    .and_then(Value::as_str)
                    .unwrap_or("Active"),
            ),
            created_at: timestamp(item),
        });
    }
    namespaces.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(namespaces)
}

fn parse_pods(value: &Value) -> Result<Vec<PodSummary>, Error> {
    let items = items(value)?;
    let mut pods = Vec::with_capacity(items.len());
    for item in items {
        let name = metadata_text(item, "name")?;
        let namespace = metadata_text(item, "namespace")?;
        if !valid_dns_label(namespace) || name.is_empty() {
            return Err(Error::Unavailable);
        }
        let containers = item
            .get("status")
            .and_then(|status| status.get("containerStatuses"))
            .and_then(Value::as_array)
            .map(|statuses| {
                statuses
                    .iter()
                    .take(MAX_POD_CONTAINERS)
                    .filter_map(|status| status.get("name").and_then(Value::as_str))
                    .map(bounded)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let restarts = item
            .get("status")
            .and_then(|status| status.get("containerStatuses"))
            .and_then(Value::as_array)
            .map(|statuses| {
                statuses
                    .iter()
                    .filter_map(|status| status.get("restartCount").and_then(Value::as_u64))
                    .sum::<u64>()
                    .min(u64::from(u32::MAX)) as u32
            })
            .unwrap_or(0);
        pods.push(PodSummary {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            phase: PodPhase::parse(
                item.get("status")
                    .and_then(|status| status.get("phase"))
                    .and_then(Value::as_str)
                    .unwrap_or("Unknown"),
            ),
            node: item
                .get("spec")
                .and_then(|spec| spec.get("nodeName"))
                .and_then(Value::as_str)
                .map(bounded),
            containers,
            restarts,
            created_at: timestamp(item),
        });
    }
    pods.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(pods)
}

fn parse_deployments(value: &Value) -> Result<Vec<DeploymentSummary>, Error> {
    let items = items(value)?;
    let mut deployments = Vec::with_capacity(items.len());
    for item in items {
        let name = metadata_text(item, "name")?;
        let namespace = metadata_text(item, "namespace")?;
        if !valid_dns_label(namespace) || name.is_empty() {
            return Err(Error::Unavailable);
        }
        deployments.push(DeploymentSummary {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            replicas: count(item.get("spec").and_then(|spec| spec.get("replicas"))),
            ready: count(
                item.get("status")
                    .and_then(|status| status.get("readyReplicas")),
            ),
            available: count(
                item.get("status")
                    .and_then(|status| status.get("availableReplicas")),
            ),
            image: item
                .get("spec")
                .and_then(|spec| spec.get("template"))
                .and_then(|template| template.get("spec"))
                .and_then(|spec| spec.get("containers"))
                .and_then(Value::as_array)
                .and_then(|containers| containers.first())
                .and_then(|container| container.get("image"))
                .and_then(Value::as_str)
                .map(bounded),
            created_at: timestamp(item),
        });
    }
    deployments.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(deployments)
}

fn parse_services(value: &Value) -> Result<Vec<ServiceSummary>, Error> {
    let items = items(value)?;
    let mut services = Vec::with_capacity(items.len());
    for item in items {
        let name = metadata_text(item, "name")?;
        let namespace = metadata_text(item, "namespace")?;
        if !valid_dns_label(namespace) || name.is_empty() {
            return Err(Error::Unavailable);
        }
        let ports = item
            .get("spec")
            .and_then(|spec| spec.get("ports"))
            .and_then(Value::as_array)
            .map(|ports| {
                ports
                    .iter()
                    .take(crate::resource::MAX_PORTS)
                    .filter_map(|port| port.get("port").and_then(Value::as_u64))
                    .map(|port| format!("{port}"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        services.push(ServiceSummary {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            kind: bounded(
                item.get("spec")
                    .and_then(|spec| spec.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("ClusterIP"),
            ),
            cluster_ip: item
                .get("spec")
                .and_then(|spec| spec.get("clusterIP"))
                .and_then(Value::as_str)
                .filter(|ip| *ip != "None")
                .map(bounded),
            ports,
            created_at: timestamp(item),
        });
    }
    services.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(services)
}

fn parse_pod_metrics(value: &Value) -> ResourceMetrics {
    let mut cpu = 0_u64;
    let mut memory = 0_u64;
    let mut seen = false;
    if let Some(containers) = value.get("containers").and_then(Value::as_array) {
        for container in containers {
            let usage = container.get("usage");
            if let Some(value) = usage
                .and_then(|usage| usage.get("cpu"))
                .and_then(Value::as_str)
                .and_then(parse_millicores)
            {
                cpu = cpu.saturating_add(value);
                seen = true;
            }
            if let Some(value) = usage
                .and_then(|usage| usage.get("memory"))
                .and_then(Value::as_str)
                .and_then(parse_bytes)
            {
                memory = memory.saturating_add(value);
                seen = true;
            }
        }
    }
    if seen {
        ResourceMetrics {
            cpu_millicores: Some(cpu),
            memory_bytes: Some(memory),
            ..ResourceMetrics::default()
        }
    } else {
        ResourceMetrics::default()
    }
}

/// Parse a Kubernetes CPU quantity into millicores.
pub(crate) fn parse_millicores(text: &str) -> Option<u64> {
    let text = text.trim();
    let (number, multiplier) = if let Some(value) = text.strip_suffix('n') {
        (value, 1.0 / 1_000_000.0)
    } else if let Some(value) = text.strip_suffix('u') {
        (value, 1.0 / 1_000.0)
    } else if let Some(value) = text.strip_suffix('m') {
        (value, 1.0)
    } else {
        (text, 1_000.0)
    };
    let value: f64 = number.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some((value * multiplier).round() as u64)
}

/// Parse a Kubernetes memory quantity into bytes.
pub(crate) fn parse_bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let suffixes: [(&str, f64); 11] = [
        ("Ki", 1024.0),
        ("Mi", 1024.0 * 1024.0),
        ("Gi", 1024.0 * 1024.0 * 1024.0),
        ("Ti", 1024.0 * 1024.0 * 1024.0 * 1024.0),
        ("K", 1_000.0),
        ("M", 1_000_000.0),
        ("G", 1_000_000_000.0),
        ("T", 1_000_000_000_000.0),
        ("k", 1_000.0),
        ("m", 0.001),
        ("", 1.0),
    ];
    for (suffix, multiplier) in suffixes {
        if let Some(number) = text.strip_suffix(suffix) {
            if suffix.is_empty() && number.ends_with('i') {
                continue;
            }
            let value: f64 = number.parse().ok()?;
            if !value.is_finite() || value < 0.0 {
                return None;
            }
            return Some((value * multiplier).round() as u64);
        }
    }
    None
}

fn items(value: &Value) -> Result<&[Value], Error> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or(Error::Unavailable)?;
    check_list_len(items.len())?;
    Ok(items)
}

fn metadata_text<'a>(item: &'a Value, key: &str) -> Result<&'a str, Error> {
    item.get("metadata")
        .and_then(|metadata| metadata.get(key))
        .and_then(Value::as_str)
        .ok_or(Error::Unavailable)
}

fn timestamp(item: &Value) -> Option<i64> {
    let text = metadata_text(item, "creationTimestamp").ok()?;
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|value| value.timestamp())
}

fn count(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .map(|value| value.min(u64::from(u32::MAX)) as u32)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
