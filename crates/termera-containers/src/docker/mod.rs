// SPDX-License-Identifier: GPL-3.0-only

//! The Docker-compatible Engine API adapter shared by the Docker and Podman
//! providers.
//!
//! The adapter speaks the documented HTTP API over a Unix socket or TCP. It
//! negotiates the API version from `GET /version`, never follows redirects, and
//! keeps every response bounded. Reads and mutations are separate code paths:
//! a mutation can only run through a plan the operator confirmed.

mod frames;

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::Value;
use termera_domain::{CapabilityFuture, ConnectionId, Error, Owner, RequestContext};
use termera_security::SecretBytes;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot},
};

use crate::{
    action::{Action, ActionOutcome, ActionPlan, AuditLog, Consent, now},
    exec::{
        EXEC_INPUT_QUEUE, EXEC_OUTPUT_QUEUE, ExecChunk, ExecRequest, ExecSession, ExecStreamKind,
    },
    http::{self, Client, MAX_BODY_BYTES, Request, Watch, status_error},
    logs::{LOG_QUEUE_DEPTH, LogBatch, LogBatcher, LogOptions, LogStream, send_batch},
    operation::{Operation, OperationSet},
    profile::{ContainerEndpoint, ContainerEngine, ContainerProfile, ContainerTls},
    provider::{ContainerConnection, ContainerProvider, check_operation},
    resource::{
        ContainerDetail, ContainerState, ContainerSummary, ImageSummary, MAX_COMMAND_ARGS,
        MAX_LABELS, MAX_PORTS, NetworkSummary, PortMapping, ResourceMetrics, ResourceRef, bounded,
        check_list_len,
    },
    stream::{CANCEL_POLL_INTERVAL, StreamActivity, StreamControl},
    validate::{encode_segment, valid_image_reference, valid_runtime_object},
};

use frames::{FrameDecoder, FrameStream};

/// The Engine API version this adapter requests. Docker and Podman share this
/// window because both answer the documented Engine API; a newer daemon is
/// addressed through the highest supported version and an older one must
/// advertise at least [`MINIMUM_API`].
const SUPPORTED_API: u32 = 41;
const MINIMUM_API: u32 = 24;
/// Tags listed for one image.
const MAX_IMAGE_TAGS: usize = 16;

/// The operations a runtime Engine API connection implements.
fn runtime_capabilities() -> OperationSet {
    OperationSet::EMPTY
        .insert(Operation::ListContainers)
        .insert(Operation::InspectContainer)
        .insert(Operation::Logs)
        .insert(Operation::Exec)
        .insert(Operation::Metrics)
        .insert(Operation::ListImages)
        .insert(Operation::ListNetworks)
        .insert(Operation::StartContainer)
        .insert(Operation::StopContainer)
        .insert(Operation::RestartContainer)
        .insert(Operation::RemoveContainer)
        .insert(Operation::RemoveImage)
}

/// The Docker Engine provider.
pub struct DockerProvider {
    engine: ContainerEngine,
}

impl DockerProvider {
    pub fn new() -> Self {
        Self {
            engine: ContainerEngine::Docker,
        }
    }

    /// Report the Podman engine. The request protocol is the same documented
    /// API; the engine, its capability set, and its supported versions are not.
    pub fn podman() -> Self {
        Self {
            engine: ContainerEngine::Podman,
        }
    }

    /// Refuse an engine that does not speak the Engine API.
    pub fn for_engine(engine: ContainerEngine) -> Result<Self, Error> {
        match engine {
            ContainerEngine::Docker | ContainerEngine::Podman => Ok(Self { engine }),
            _ => Err(Error::Unsupported),
        }
    }
}

impl Default for DockerProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainerProvider for DockerProvider {
    fn engine(&self) -> ContainerEngine {
        self.engine
    }

    fn capabilities(&self) -> OperationSet {
        runtime_capabilities()
    }

    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a ContainerProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn ContainerConnection>> {
        Box::pin(async move {
            request.check()?;
            if profile.engine() != self.engine {
                return Err(Error::InvalidInput);
            }
            let client = engine_client(profile, credential)?;
            let api = DockerApi::open(client, Watch::Request(request)).await?;
            Ok(Box::new(EngineConnection::new(
                self.engine,
                api,
                profile.id(),
                request.owner(),
                profile.read_only(),
            )) as Box<dyn ContainerConnection>)
        })
    }
}

/// Build the transport for a runtime profile.
fn engine_client(
    profile: &ContainerProfile,
    credential: Option<&SecretBytes>,
) -> Result<Client, Error> {
    match profile.endpoint() {
        ContainerEndpoint::UnixSocket { path } => Ok(Client::unix(path)),
        ContainerEndpoint::Tcp { host, port, tls } => match tls {
            ContainerTls::Disabled => {
                if profile.tls_root().is_some()
                    || profile.client_certificate().is_some()
                    || credential.is_some()
                {
                    return Err(Error::InvalidInput);
                }
                Ok(Client::plain_tcp(host.clone(), port.get()))
            }
            ContainerTls::Required => {
                let roots = match profile.tls_root() {
                    Some(path) => crate::tls::roots(Some(&read_file(path)?))?,
                    None => crate::tls::roots(None)?,
                };
                let identity = match (profile.client_certificate(), credential) {
                    (None, None) => None,
                    (Some(certificate), Some(key)) => Some((
                        crate::tls::read_certificates(certificate)?,
                        crate::tls::private_key(key.as_bytes())?,
                    )),
                    _ => return Err(Error::InvalidInput),
                };
                let config = crate::tls::client_config(roots, identity)?;
                Ok(Client::tls_tcp(
                    host.clone(),
                    port.get(),
                    config,
                    host.clone(),
                ))
            }
        },
        ContainerEndpoint::Kubeconfig { .. } => Err(Error::InvalidInput),
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(crate::tls::file_error)
}

/// A versioned Engine API client.
#[derive(Clone)]
pub(crate) struct DockerApi {
    client: Client,
    prefix: String,
    version: String,
}

impl DockerApi {
    pub(crate) async fn open(client: Client, watch: Watch<'_>) -> Result<Self, Error> {
        let mut response = client.send(Request::get("/version"), watch).await?;
        if response.status() != 200 {
            return Err(status_error(response.status()));
        }
        let body = response.read_body(MAX_BODY_BYTES, watch).await?;
        let value: Value = serde_json::from_slice(&body).map_err(|_| Error::Unavailable)?;
        let api = value
            .get("ApiVersion")
            .and_then(Value::as_str)
            .ok_or(Error::Unsupported)?;
        let version = value
            .get("Version")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        Ok(Self {
            client,
            prefix: negotiate(api)?,
            version: bounded(version),
        })
    }

    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    fn path(&self, path: &str) -> String {
        format!("{}{}", self.prefix, path)
    }

    async fn get_json(&self, path: &str, watch: Watch<'_>) -> Result<Value, Error> {
        let target = self.path(path);
        let mut response = self.client.send(Request::get(&target), watch).await?;
        let status = response.status();
        if status != 200 {
            return Err(status_error(status));
        }
        let body = response.read_body(MAX_BODY_BYTES, watch).await?;
        serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
    }

    async fn post_json(&self, path: &str, body: &[u8], watch: Watch<'_>) -> Result<Value, Error> {
        let target = self.path(path);
        let headers = [("Content-Type", "application/json")];
        let request = Request {
            method: "POST",
            path: &target,
            headers: &headers,
            body: Some(body),
        };
        let mut response = self.client.send(request, watch).await?;
        let status = response.status();
        if !(200..=299).contains(&status) {
            return Err(if status == 304 {
                Error::Conflict
            } else {
                status_error(status)
            });
        }
        let body = response.read_body(MAX_BODY_BYTES, watch).await?;
        if body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
    }

    async fn send_empty(&self, method: &str, path: &str, watch: Watch<'_>) -> Result<(), Error> {
        let target = self.path(path);
        let request = Request {
            method,
            path: &target,
            headers: &[],
            body: None,
        };
        let response = self.client.send(request, watch).await?;
        match response.status() {
            200..=204 => Ok(()),
            304 => Err(Error::Conflict),
            status => Err(status_error(status)),
        }
    }

    async fn stream(&self, path: &str, watch: Watch<'_>) -> Result<http::Response, Error> {
        let target = self.path(path);
        let response = self.client.send(Request::get(&target), watch).await?;
        let status = response.status();
        if status != 200 {
            return Err(status_error(status));
        }
        Ok(response)
    }
}

/// Negotiate the request prefix from the daemon's advertised API version. The
/// Docker and Podman providers share this window; only the reported engine
/// identity differs.
fn negotiate(api: &str) -> Result<String, Error> {
    let (major, minor) = api.split_once('.').ok_or(Error::Unsupported)?;
    let (major, minor): (u32, u32) = (
        major.parse().map_err(|_| Error::Unsupported)?,
        minor.parse().map_err(|_| Error::Unsupported)?,
    );
    if major != 1 || minor < MINIMUM_API {
        return Err(Error::Unsupported);
    }
    Ok(format!("/v1.{}", minor.min(SUPPORTED_API)))
}

/// A live Engine API connection.
pub(crate) struct EngineConnection {
    engine: ContainerEngine,
    api: DockerApi,
    connection: ConnectionId,
    owner: Owner,
    read_only: bool,
    capabilities: OperationSet,
    audit: AuditLog,
    closed: AtomicBool,
}

impl EngineConnection {
    pub(crate) fn new(
        engine: ContainerEngine,
        api: DockerApi,
        connection: ConnectionId,
        owner: Owner,
        read_only: bool,
    ) -> Self {
        let capabilities = runtime_capabilities();
        let capabilities = if read_only {
            capabilities.intersection(OperationSet::READ_ONLY)
        } else {
            capabilities
        };
        Self {
            engine,
            api,
            connection,
            owner,
            read_only,
            capabilities,
            audit: AuditLog::default(),
            closed: AtomicBool::new(false),
        }
    }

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

    async fn list_containers(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<ContainerSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListContainers)?;
        let value = self
            .api
            .get_json("/containers/json?all=1", Watch::Request(request))
            .await?;
        parse_containers(&value)
    }

    async fn inspect_container(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
    ) -> Result<ContainerDetail, Error> {
        self.ensure(request)?;
        self.require(Operation::InspectContainer)?;
        let ResourceRef::Container { id } = target else {
            return Err(Error::Unsupported);
        };
        let path = format!("/containers/{}/json", encode_segment(id));
        let value = self.api.get_json(&path, Watch::Request(request)).await?;
        parse_detail(&value)
    }

    async fn list_images(&self, request: RequestContext<'_>) -> Result<Vec<ImageSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListImages)?;
        let value = self
            .api
            .get_json("/images/json?all=0", Watch::Request(request))
            .await?;
        parse_images(&value)
    }

    async fn list_networks(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<NetworkSummary>, Error> {
        self.ensure(request)?;
        self.require(Operation::ListNetworks)?;
        let value = self
            .api
            .get_json("/networks", Watch::Request(request))
            .await?;
        parse_networks(&value)
    }

    async fn container_metrics(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
    ) -> Result<ResourceMetrics, Error> {
        self.ensure(request)?;
        self.require(Operation::Metrics)?;
        let ResourceRef::Container { id } = target else {
            return Err(Error::Unsupported);
        };
        let path = format!("/containers/{}/stats?stream=0", encode_segment(id));
        let value = self.api.get_json(&path, Watch::Request(request)).await?;
        Ok(parse_metrics(&value))
    }

    async fn container_logs(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
        options: LogOptions,
        control: &StreamControl,
    ) -> Result<LogStream, Error> {
        self.ensure(request)?;
        self.require(Operation::Logs)?;
        if options.container.is_some() {
            return Err(Error::InvalidInput);
        }
        let ResourceRef::Container { id } = target else {
            return Err(Error::Unsupported);
        };
        let activity = StreamActivity::new(control.clone(), request.deadline(), Arc::new(|| {}));
        let path = log_path(id, &options);
        let mut response = self.api.stream(&path, Watch::Stream(&activity)).await?;
        let framed = response
            .header("content-type")
            .map(|value| !value.contains("raw-stream"))
            .unwrap_or(true);
        let (sender, receiver) = mpsc::channel(LOG_QUEUE_DEPTH);
        let worker = activity.clone();
        tokio::spawn(async move {
            let result = pump_logs(&mut response, framed, &sender, &worker).await;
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

    async fn container_exec(
        &self,
        request: RequestContext<'_>,
        target: &ResourceRef,
        spec: ExecRequest,
        control: &StreamControl,
    ) -> Result<ExecSession, Error> {
        self.ensure(request)?;
        self.require(Operation::Exec)?;
        if spec.container().is_some() {
            return Err(Error::InvalidInput);
        }
        let ResourceRef::Container { id } = target else {
            return Err(Error::Unsupported);
        };
        let activity = StreamActivity::new(control.clone(), request.deadline(), Arc::new(|| {}));
        let body = serde_json::json!({
            "AttachStdin": spec.stdin(),
            "AttachStdout": true,
            "AttachStderr": true,
            "Tty": spec.tty(),
            "Cmd": spec.command(),
        });
        let body = serde_json::to_vec(&body).map_err(|_| Error::Internal)?;
        let path = format!("/containers/{}/exec", encode_segment(id));
        let created = self
            .api
            .post_json(&path, &body, Watch::Stream(&activity))
            .await?;
        let exec_id = created
            .get("Id")
            .and_then(Value::as_str)
            .ok_or(Error::Unavailable)?
            .to_owned();
        if !valid_runtime_object(&exec_id) {
            return Err(Error::Unavailable);
        }
        let start = format!("/exec/{}/start", encode_segment(&exec_id));
        let target_path = self.api.path(&start);
        let headers = [
            ("Content-Type", "application/json"),
            ("Upgrade", "tcp"),
            ("Connection", "Upgrade"),
        ];
        let request_head = Request {
            method: "POST",
            path: &target_path,
            headers: &headers,
            body: Some(b"{}"),
        };
        let response = self
            .api
            .client
            .send(request_head, Watch::Stream(&activity))
            .await?;
        if response.status() != 101 {
            return Err(status_error(response.status()));
        }
        let (stream, buffered) = response.into_parts();
        let (reader, writer) = tokio::io::split(stream);
        let (input_sender, input) = mpsc::channel(EXEC_INPUT_QUEUE);
        let (output, output_receiver) = mpsc::channel(EXEC_OUTPUT_QUEUE);
        let (exit, exit_receiver) = oneshot::channel();
        let worker = ExecWorker {
            reader,
            writer,
            buffered,
            framed: !spec.tty(),
            activity: activity.clone(),
            input,
            output,
            exit,
            api: self.api.clone(),
            exec_id,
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

    /// Describe the current state a mutation would change, without changing it.
    async fn preview_action(&self, action: &Action, watch: Watch<'_>) -> Result<String, Error> {
        match action {
            Action::StartContainer { id }
            | Action::StopContainer { id, .. }
            | Action::RestartContainer { id, .. }
            | Action::RemoveContainer { id, .. } => {
                let path = format!("/containers/{}/json", encode_segment(id));
                let value = self.api.get_json(&path, watch).await?;
                let name = value
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .trim_start_matches('/')
                    .to_owned();
                let status = value
                    .get("State")
                    .and_then(|state| state.get("Status"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                Ok(bounded(&format!(
                    "container {name} is {}",
                    ContainerState::parse(status)
                )))
            }
            Action::RemoveImage { reference, .. } => {
                let path = format!("/images/{}/json", encode_segment(reference));
                let value = self.api.get_json(&path, watch).await?;
                let id = value
                    .get("Id")
                    .and_then(Value::as_str)
                    .ok_or(Error::Unavailable)?;
                Ok(bounded(&format!("image {reference} id {id}")))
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
            self.engine,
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
        if plan.engine() != self.engine || plan.connection() != self.connection {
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
            Action::StartContainer { id } => {
                let path = format!("/containers/{}/start", encode_segment(id));
                self.api.send_empty("POST", &path, watch).await
            }
            Action::StopContainer { id, timeout_secs } => {
                let path = format!("/containers/{}/stop?t={timeout_secs}", encode_segment(id));
                self.api.send_empty("POST", &path, watch).await
            }
            Action::RestartContainer { id, timeout_secs } => {
                let path = format!(
                    "/containers/{}/restart?t={timeout_secs}",
                    encode_segment(id)
                );
                self.api.send_empty("POST", &path, watch).await
            }
            Action::RemoveContainer { id, force } => {
                let path = format!(
                    "/containers/{}?force={}&v=0",
                    encode_segment(id),
                    u8::from(*force)
                );
                self.api.send_empty("DELETE", &path, watch).await
            }
            Action::RemoveImage { reference, force } => {
                if !valid_image_reference(reference) {
                    return Err(Error::InvalidInput);
                }
                let path = format!(
                    "/images/{}?force={}&noprune=0",
                    encode_segment(reference),
                    u8::from(*force)
                );
                self.api.send_empty("DELETE", &path, watch).await
            }
            _ => Err(Error::Unsupported),
        }
    }
}

impl ContainerConnection for EngineConnection {
    fn engine(&self) -> ContainerEngine {
        self.engine
    }

    fn connection(&self) -> ConnectionId {
        self.connection
    }

    fn capabilities(&self) -> OperationSet {
        self.capabilities
    }

    fn version(&self) -> Option<&str> {
        Some(self.api.version())
    }

    fn audit(&self) -> &AuditLog {
        &self.audit
    }

    fn containers<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ContainerSummary>> {
        Box::pin(async move { self.list_containers(request).await })
    }

    fn inspect<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
    ) -> CapabilityFuture<'a, ContainerDetail> {
        Box::pin(async move { self.inspect_container(request, target).await })
    }

    fn images<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<ImageSummary>> {
        Box::pin(async move { self.list_images(request).await })
    }

    fn networks<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<NetworkSummary>> {
        Box::pin(async move { self.list_networks(request).await })
    }

    fn namespaces<'a>(
        &'a self,
        request: RequestContext<'a>,
    ) -> CapabilityFuture<'a, Vec<crate::resource::NamespaceSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn pods<'a>(
        &'a self,
        request: RequestContext<'a>,
        _namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<crate::resource::PodSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn deployments<'a>(
        &'a self,
        request: RequestContext<'a>,
        _namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<crate::resource::DeploymentSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn services<'a>(
        &'a self,
        request: RequestContext<'a>,
        _namespace: &'a str,
    ) -> CapabilityFuture<'a, Vec<crate::resource::ServiceSummary>> {
        Box::pin(async move {
            self.ensure(request)?;
            Err(Error::Unsupported)
        })
    }

    fn metrics<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
    ) -> CapabilityFuture<'a, ResourceMetrics> {
        Box::pin(async move { self.container_metrics(request, target).await })
    }

    fn logs<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
        options: LogOptions,
        control: &'a StreamControl,
    ) -> CapabilityFuture<'a, LogStream> {
        Box::pin(async move { self.container_logs(request, target, options, control).await })
    }

    fn exec<'a>(
        &'a self,
        request: RequestContext<'a>,
        target: &'a ResourceRef,
        exec: ExecRequest,
        control: &'a StreamControl,
    ) -> CapabilityFuture<'a, ExecSession> {
        Box::pin(async move { self.container_exec(request, target, exec, control).await })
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

fn log_path(id: &str, options: &LogOptions) -> String {
    let mut path = format!(
        "/containers/{}/logs?stdout=1&stderr={}&timestamps=1&follow={}",
        encode_segment(id),
        u8::from(options.stderr),
        u8::from(options.follow)
    );
    if let Some(tail) = options.tail {
        path.push_str(&format!("&tail={tail}"));
    }
    if let Some(since) = options.since {
        path.push_str(&format!("&since={}", since_parameter(since)));
    }
    path
}

/// Docker accepts an RFC 3339 timestamp or a relative duration. The option is an
/// absolute Unix timestamp, so it is sent as RFC 3339.
fn since_parameter(since: i64) -> String {
    chrono::DateTime::from_timestamp(since, 0)
        .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

/// Parse an RFC 3339 timestamp, treating Docker's zero time as absent.
fn timestamp_value(text: &str) -> Option<i64> {
    if text.starts_with("0001-01-01") {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|value| value.timestamp())
}

async fn pump_logs(
    response: &mut http::Response,
    framed: bool,
    sender: &mpsc::Sender<Result<LogBatch, Error>>,
    activity: &StreamActivity,
) -> Result<(), Error> {
    let mut batcher = LogBatcher::new(true);
    let mut decoder = FrameDecoder::new();
    loop {
        let Some(chunk) = response
            .read_up_to(16 * 1024, Watch::Stream(activity))
            .await?
        else {
            break;
        };
        if framed {
            for (stream, payload) in decoder.push(&chunk)? {
                let Some(kind) = stream.log_kind() else {
                    continue;
                };
                for batch in batcher.push(kind, &payload)? {
                    send_batch(sender, batch, activity).await?;
                }
            }
        } else {
            for batch in batcher.push(crate::logs::LogStreamKind::Stdout, &chunk)? {
                send_batch(sender, batch, activity).await?;
            }
        }
    }
    if framed {
        decoder.finish()?;
    }
    for batch in batcher.finish()? {
        send_batch(sender, batch, activity).await?;
    }
    Ok(())
}

/// The worker that owns one hijacked exec transport.
struct ExecWorker<R, W> {
    reader: R,
    writer: W,
    buffered: Vec<u8>,
    framed: bool,
    activity: StreamActivity,
    input: mpsc::Receiver<Vec<u8>>,
    output: mpsc::Sender<Result<ExecChunk, Error>>,
    exit: oneshot::Sender<Result<i32, Error>>,
    api: DockerApi,
    exec_id: String,
}

impl<R, W> ExecWorker<R, W>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    async fn run(self) {
        let Self {
            mut reader,
            mut writer,
            buffered,
            framed,
            activity,
            mut input,
            output,
            exit,
            api,
            exec_id,
        } = self;
        let mut decoder = FrameDecoder::new();
        if !buffered.is_empty()
            && emit_exec(&output, &mut decoder, &activity, framed, &buffered)
                .await
                .is_err()
        {
            return;
        }
        let mut chunk = [0_u8; 16 * 1024];
        let mut input_open = true;
        let mut failure: Option<Error> = None;
        let mut tick = tokio::time::interval(CANCEL_POLL_INTERVAL);
        loop {
            tokio::select! {
                item = input.recv(), if input_open => {
                    match item {
                        Some(bytes) => {
                            if write_bytes(&mut writer, &bytes, &activity).await.is_err() {
                                break;
                            }
                        }
                        None => {
                            input_open = false;
                            let _ = writer.shutdown().await;
                        }
                    }
                }
                result = reader.read(&mut chunk) => {
                    match result {
                        Ok(0) => break,
                        Ok(read) => {
                            if let Err(error) =
                                emit_exec(&output, &mut decoder, &activity, framed, &chunk[..read]).await
                            {
                                failure = Some(error);
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                _ = tick.tick() => {
                    if activity.check().is_err() {
                        break;
                    }
                }
            }
        }
        let finished = if framed { decoder.finish() } else { Ok(()) };
        if let Err(error) = finished {
            failure.get_or_insert(error);
        }
        let code = exec_exit(&api, &exec_id, &activity).await;
        let result = match (failure, code) {
            (Some(error), _) => Err(error),
            (None, Ok(code)) => Ok(code),
            (None, Err(error)) => Err(error),
        };
        let _ = exit.send(result);
        activity.complete();
    }
}

async fn emit_exec(
    output: &mpsc::Sender<Result<ExecChunk, Error>>,
    decoder: &mut FrameDecoder,
    activity: &StreamActivity,
    framed: bool,
    bytes: &[u8],
) -> Result<(), Error> {
    if !framed {
        return crate::exec::send_chunk(output, ExecStreamKind::Stdout, bytes.to_vec(), activity)
            .await;
    }
    for (stream, payload) in decoder.push(bytes)? {
        let stream = match stream {
            FrameStream::Stdin => continue,
            FrameStream::Stdout => ExecStreamKind::Stdout,
            FrameStream::Stderr => ExecStreamKind::Stderr,
        };
        if payload.is_empty() {
            continue;
        }
        crate::exec::send_chunk(output, stream, payload, activity).await?;
    }
    Ok(())
}

async fn write_bytes<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    activity: &StreamActivity,
) -> Result<(), Error> {
    let mut written = 0_usize;
    while written < bytes.len() {
        activity.check()?;
        match tokio::time::timeout(CANCEL_POLL_INTERVAL, writer.write(&bytes[written..])).await {
            Ok(Ok(0)) => return Err(Error::Unavailable),
            Ok(Ok(count)) => written += count,
            Ok(Err(_)) => return Err(Error::Unavailable),
            Err(_) => {}
        }
    }
    Ok(())
}

async fn exec_exit(
    api: &DockerApi,
    exec_id: &str,
    activity: &StreamActivity,
) -> Result<i32, Error> {
    let path = format!("/exec/{}/json", encode_segment(exec_id));
    for _ in 0..50 {
        let value = api.get_json(&path, Watch::Stream(activity)).await?;
        if value.get("Running").and_then(Value::as_bool) != Some(true) {
            let code = value.get("ExitCode").and_then(Value::as_i64).unwrap_or(0);
            return Ok(i32::try_from(code).unwrap_or(0));
        }
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
    }
    Err(Error::Unavailable)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn parse_detail(value: &Value) -> Result<ContainerDetail, Error> {
    let id = text(value, "Id").unwrap_or_default();
    if !valid_runtime_object(id) {
        return Err(Error::Unavailable);
    }
    let state = value.get("State");
    let config = value.get("Config");
    let status = state
        .and_then(|state| state.get("Status"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let command = config
        .and_then(|config| config.get("Cmd"))
        .and_then(Value::as_array)
        .map(|arguments| {
            arguments
                .iter()
                .filter_map(Value::as_str)
                .take(MAX_COMMAND_ARGS)
                .map(bounded)
                .collect()
        })
        .unwrap_or_default();
    Ok(ContainerDetail {
        id: id.to_owned(),
        name: bounded(text(value, "Name").unwrap_or(id).trim_start_matches('/')),
        image: bounded(
            config
                .and_then(|config| config.get("Image"))
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
        state: ContainerState::parse(status),
        status: bounded(status),
        created_at: value
            .get("Created")
            .and_then(Value::as_str)
            .and_then(timestamp_value)
            .unwrap_or(0),
        started_at: state
            .and_then(|state| state.get("StartedAt"))
            .and_then(Value::as_str)
            .and_then(timestamp_value),
        finished_at: state
            .and_then(|state| state.get("FinishedAt"))
            .and_then(Value::as_str)
            .and_then(timestamp_value),
        exit_code: state
            .and_then(|state| state.get("ExitCode"))
            .and_then(Value::as_i64),
        restart_count: value
            .get("RestartCount")
            .and_then(Value::as_u64)
            .map(|count| count.min(u64::from(u32::MAX)) as u32)
            .unwrap_or(0),
        command,
        labels: config
            .and_then(|config| config.get("Labels"))
            .map(parse_labels)
            .unwrap_or_default(),
    })
}

fn parse_containers(value: &Value) -> Result<Vec<ContainerSummary>, Error> {
    let items = value.as_array().ok_or(Error::Unavailable)?;
    check_list_len(items.len())?;
    let mut summaries = Vec::with_capacity(items.len());
    for item in items {
        let id = text(item, "Id").unwrap_or_default();
        if !valid_runtime_object(id) {
            return Err(Error::Unavailable);
        }
        let name = item
            .get("Names")
            .and_then(Value::as_array)
            .and_then(|names| names.iter().find_map(Value::as_str))
            .map(|name| bounded(name.trim_start_matches('/')))
            .unwrap_or_default();
        let image = bounded(text(item, "Image").unwrap_or_default());
        let state = ContainerState::parse(text(item, "State").unwrap_or_default());
        let status = bounded(text(item, "Status").unwrap_or_default());
        let created_at = item.get("Created").and_then(Value::as_i64).unwrap_or(0);
        let labels = item.get("Labels").map(parse_labels).unwrap_or_default();
        let ports = item.get("Ports").map(parse_ports).unwrap_or_default();
        summaries.push(ContainerSummary {
            id: id.to_owned(),
            name,
            image,
            state,
            status,
            created_at,
            labels,
            ports,
        });
    }
    summaries.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(summaries)
}

fn parse_labels(value: &Value) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            if labels.len() >= MAX_LABELS {
                break;
            }
            if let Some(value) = value.as_str() {
                labels.insert(bounded(key), bounded(value));
            }
        }
    }
    labels
}

fn parse_ports(value: &Value) -> Vec<PortMapping> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .take(MAX_PORTS)
        .filter_map(|item| {
            let private_port = u16::try_from(item.get("PrivatePort")?.as_u64()?).ok()?;
            let public_port = item
                .get("PublicPort")
                .and_then(Value::as_u64)
                .and_then(|port| u16::try_from(port).ok());
            let protocol = text(item, "Type").unwrap_or("tcp").to_owned();
            Some(PortMapping {
                private_port,
                public_port,
                protocol: bounded(&protocol),
            })
        })
        .collect()
}

fn parse_images(value: &Value) -> Result<Vec<ImageSummary>, Error> {
    let items = value.as_array().ok_or(Error::Unavailable)?;
    check_list_len(items.len())?;
    let mut images = Vec::with_capacity(items.len());
    for item in items {
        let id = text(item, "Id").unwrap_or_default();
        if !valid_image_reference(id) {
            return Err(Error::Unavailable);
        }
        let references = item
            .get("RepoTags")
            .and_then(Value::as_array)
            .map(|tags| {
                tags.iter()
                    .filter_map(Value::as_str)
                    .take(MAX_IMAGE_TAGS)
                    .map(bounded)
                    .collect()
            })
            .unwrap_or_default();
        images.push(ImageSummary {
            id: id.to_owned(),
            references,
            size_bytes: item.get("Size").and_then(Value::as_u64).unwrap_or(0),
            created_at: item.get("Created").and_then(Value::as_i64).unwrap_or(0),
        });
    }
    images.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(images)
}

fn parse_networks(value: &Value) -> Result<Vec<NetworkSummary>, Error> {
    let items = value.as_array().ok_or(Error::Unavailable)?;
    check_list_len(items.len())?;
    let mut networks = Vec::with_capacity(items.len());
    for item in items {
        let id = text(item, "Id").unwrap_or_default();
        if !valid_runtime_object(id) {
            return Err(Error::Unavailable);
        }
        networks.push(NetworkSummary {
            id: id.to_owned(),
            name: bounded(text(item, "Name").unwrap_or_default()),
            driver: bounded(text(item, "Driver").unwrap_or_default()),
            scope: bounded(text(item, "Scope").unwrap_or_default()),
        });
    }
    networks.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(networks)
}

fn parse_metrics(value: &Value) -> ResourceMetrics {
    ResourceMetrics {
        cpu_millicores: cpu_millicores(value),
        memory_bytes: value
            .get("memory_stats")
            .and_then(|stats| stats.get("usage"))
            .and_then(Value::as_u64),
        network_rx_bytes: network_total(value, "rx_bytes"),
        network_tx_bytes: network_total(value, "tx_bytes"),
        pids: value
            .get("pids_stats")
            .and_then(|stats| stats.get("current"))
            .and_then(Value::as_u64),
    }
}

fn cpu_millicores(value: &Value) -> Option<u64> {
    let cpu = value.get("cpu_stats")?;
    let pre = value.get("precpu_stats")?;
    let usage = cpu.get("cpu_usage")?.get("total_usage")?.as_u64()?;
    let previous = pre.get("cpu_usage")?.get("total_usage")?.as_u64()?;
    let system = cpu
        .get("system_cpu_usage")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let system_previous = pre
        .get("system_cpu_usage")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cpus = cpu
        .get("online_cpus")
        .and_then(Value::as_u64)
        .filter(|cpus| *cpus > 0)
        .or_else(|| {
            cpu.get("cpu_usage")
                .and_then(|usage| usage.get("percpu_usage"))
                .and_then(Value::as_array)
                .map(|entries| entries.len() as u64)
        })
        .unwrap_or(1);
    let Some(usage_delta) = usage.checked_sub(previous) else {
        return Some(0);
    };
    let Some(system_delta) = system.checked_sub(system_previous) else {
        return Some(0);
    };
    if system_delta == 0 {
        return None;
    }
    let millicores = (usage_delta as f64 / system_delta as f64) * cpus as f64 * 1000.0;
    if millicores.is_finite() {
        Some(millicores.round().max(0.0) as u64)
    } else {
        None
    }
}

fn network_total(value: &Value, field: &str) -> Option<u64> {
    let networks = value.get("networks")?.as_object()?;
    if networks.is_empty() {
        return None;
    }
    let mut total = 0_u64;
    for interface in networks.values() {
        total = total.saturating_add(interface.get(field).and_then(Value::as_u64).unwrap_or(0));
    }
    Some(total)
}

#[cfg(test)]
mod tests;
