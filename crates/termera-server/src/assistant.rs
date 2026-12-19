// SPDX-License-Identifier: GPL-3.0-only

//! Owner-scoped AI assistant service exposed by the server entry points.
//!
//! The native and Web entries compose the same [`Assistant`]: providers are
//! registered server-side, conversations, Skills, prompts and runs are
//! owner-scoped, MCP clients are registered into the owner's tool registry, and
//! every run reports approval requests and results as a bounded event stream.
//! Tool executors and UI views remain explicit boundaries; an embedding
//! registers the executors it owns.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use termera_ai::{
    Agent, AgentEvent, AgentLimits, AgentServices, AgentSink, AuditCategory, AuditLog, CallScope,
    Cancellation, ContextItem, ContextPolicy, Conversation, ConversationId, DispatchLimits,
    PromptId, PromptLibrary, PromptTemplate, SecretText, Skill, SkillRegistry,
    mcp::McpClient,
    provider::{
        FinishReason, HttpTransport, ModelTransport, Provider, ProviderProfile, TokenUsage,
    },
    tools::{
        ApprovalDecision, ApprovalPolicy, ApprovalRequest, Approvals, Approver, ScopeGrant,
        ToolDefinition, ToolExecutor, ToolPlan, ToolRegistry, valid_tool_name,
    },
};
use termera_core::domain::{CapabilityFuture, Error, Owner, SessionId};

/// Most providers one owner may register.
pub const MAX_PROVIDERS_PER_OWNER: usize = 8;
/// Most conversations one owner may keep.
pub const MAX_CONVERSATIONS_PER_OWNER: usize = 32;
/// Most runs one owner may start before older finished runs expire.
pub const MAX_RUNS_PER_OWNER: usize = 8;
/// Most MCP clients one owner may register.
pub const MAX_MCP_PER_OWNER: usize = 4;
/// Most events retained for one run.
pub const MAX_EVENTS_PER_RUN: usize = 128;
/// How long a finished run remains readable.
pub const RUN_LIFETIME: Duration = Duration::from_secs(600);
/// Default run timeout.
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// Configuration of the assistant service.
pub struct AssistantConfig {
    /// Transport used by [`Assistant::register_provider`].
    pub transport: Option<Arc<dyn ModelTransport>>,
    /// Default approval policy for an owner that has not set one.
    pub policy: ApprovalPolicy,
    /// Default run budgets.
    pub limits: AgentLimits,
    /// Default tool dispatch budgets.
    pub dispatch: DispatchLimits,
    /// Default run timeout.
    pub timeout: Duration,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        Self {
            transport: None,
            policy: ApprovalPolicy::ask(),
            limits: AgentLimits::new(),
            dispatch: DispatchLimits::new(),
            timeout: DEFAULT_RUN_TIMEOUT,
        }
    }
}

struct ProviderEntry {
    // A selection may change the model ID, never the credential or URL.
    profiles: Vec<ProviderProfile>,
    credential: SecretText,
    transport: Arc<dyn ModelTransport>,
}

/// The user-visible state of one run.
#[derive(Clone, Debug)]
pub struct AssistantEvent {
    sequence: u64,
    kind: AssistantEventKind,
}

impl AssistantEvent {
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub const fn kind(&self) -> &AssistantEventKind {
        &self.kind
    }
}

/// One progress event of a run.
#[derive(Clone, Debug)]
pub enum AssistantEventKind {
    Text(String),
    ApprovalRequired(ToolPlan),
    Usage(TokenUsage),
    Completed(AssistantReply),
    Failed(&'static str),
}

/// The final answer of a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssistantReply {
    text: String,
    usage: TokenUsage,
    steps: u8,
    tool_calls: u16,
}

impl AssistantReply {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub const fn usage(&self) -> TokenUsage {
        self.usage
    }

    pub const fn steps(&self) -> u8 {
        self.steps
    }

    pub const fn tool_calls(&self) -> u16 {
        self.tool_calls
    }
}

/// A bounded snapshot of one run.
#[derive(Clone, Debug)]
pub struct RunSnapshot {
    events: Vec<AssistantEvent>,
    next_sequence: u64,
    finished: bool,
    cancelled: bool,
    truncated: bool,
}

impl RunSnapshot {
    pub fn events(&self) -> &[AssistantEvent] {
        &self.events
    }

    /// The `after` sequence to request next.
    pub const fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    pub const fn finished(&self) -> bool {
        self.finished
    }

    pub const fn cancelled(&self) -> bool {
        self.cancelled
    }

    pub const fn truncated(&self) -> bool {
        self.truncated
    }
}

/// One request to run the agent.
#[derive(Clone, Debug)]
pub struct RunRequest {
    pub conversation: ConversationId,
    pub provider: String,
    pub skill: Option<String>,
    pub text: String,
}

struct RunState {
    sequence: u64,
    events: VecDeque<AssistantEvent>,
    finished: bool,
    cancelled: bool,
    truncated: bool,
    finished_at: Option<Instant>,
    plan_ids: Vec<u64>,
    cancellation: Cancellation,
}

/// A terminal transport reconnect changes the state sequence. Old chats must
/// not be silently attached to the replacement generation of that terminal.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChatSession {
    pub(crate) id: SessionId,
    pub(crate) sequence: std::num::NonZeroU64,
}

struct StoredConversation {
    session: Option<ChatSession>,
    context: Conversation,
}

struct RunShared {
    session: Option<ChatSession>,
    conversation: ConversationId,
    state: Mutex<RunState>,
}

impl RunShared {
    fn new(session: Option<ChatSession>, conversation: ConversationId) -> Self {
        Self {
            session,
            conversation,
            state: Mutex::new(RunState {
                sequence: 0,
                events: VecDeque::new(),
                finished: false,
                cancelled: false,
                truncated: false,
                finished_at: None,
                plan_ids: Vec::new(),
                cancellation: Cancellation::new(),
            }),
        }
    }

    fn push(&self, kind: AssistantEventKind) {
        let mut state = lock(&self.state);
        state.sequence = state.sequence.saturating_add(1);
        if state.events.len() >= MAX_EVENTS_PER_RUN {
            state.events.pop_front();
            state.truncated = true;
        }
        let sequence = state.sequence;
        state.events.push_back(AssistantEvent { sequence, kind });
    }

    fn add_plan(&self, plan: u64) {
        lock(&self.state).plan_ids.push(plan);
    }

    fn cancel(&self) {
        let mut state = lock(&self.state);
        state.cancelled = true;
        state.cancellation.cancel();
    }

    fn finish(&self, cancelled: bool) {
        let mut state = lock(&self.state);
        state.finished = true;
        state.finished_at = Some(Instant::now());
        state.cancelled = state.cancelled || cancelled;
    }

    fn snapshot(&self, after: u64) -> RunSnapshot {
        let state = lock(&self.state);
        let events = state
            .events
            .iter()
            .filter(|event| event.sequence > after)
            .cloned()
            .collect();
        RunSnapshot {
            events,
            next_sequence: state.sequence,
            finished: state.finished,
            cancelled: state.cancelled,
            truncated: state.truncated,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        let state = lock(&self.state);
        state
            .finished_at
            .is_some_and(|finished| now.duration_since(finished) >= RUN_LIFETIME)
    }

    fn plan_ids(&self) -> Vec<u64> {
        lock(&self.state).plan_ids.clone()
    }
}

type RunMap = BTreeMap<(Owner, u64), Arc<RunShared>>;
type PendingApprovals = BTreeMap<(Owner, u64), tokio::sync::oneshot::Sender<ApprovalDecision>>;

/// The owner-scoped assistant service.
pub struct Assistant {
    transport: Option<Arc<dyn ModelTransport>>,
    policy: ApprovalPolicy,
    limits: AgentLimits,
    dispatch: DispatchLimits,
    timeout: Duration,
    audit: Arc<AuditLog>,
    approvals: Arc<Approvals>,
    providers: Mutex<BTreeMap<(Owner, String), ProviderEntry>>,
    conversations: Arc<Mutex<BTreeMap<(Owner, ConversationId), StoredConversation>>>,
    active: Arc<Mutex<BTreeMap<(Owner, ConversationId), u64>>>,
    runs: Arc<Mutex<RunMap>>,
    pending: Arc<Mutex<PendingApprovals>>,
    next_run: AtomicU64,
    skills: SkillRegistry,
    prompts: PromptLibrary,
    policies: Mutex<BTreeMap<Owner, ApprovalPolicy>>,
    grants: Mutex<BTreeMap<Owner, ScopeGrant>>,
    tools: Mutex<BTreeMap<Owner, Arc<ToolRegistry>>>,
    mcp: Mutex<BTreeMap<(Owner, String), Arc<McpClient>>>,
}

impl Assistant {
    pub fn new(config: AssistantConfig) -> Self {
        Self {
            transport: config.transport,
            policy: config.policy,
            limits: config.limits,
            dispatch: config.dispatch,
            timeout: config.timeout,
            audit: Arc::new(AuditLog::new()),
            approvals: Arc::new(Approvals::new()),
            providers: Mutex::new(BTreeMap::new()),
            conversations: Arc::new(Mutex::new(BTreeMap::new())),
            active: Arc::new(Mutex::new(BTreeMap::new())),
            runs: Arc::new(Mutex::new(BTreeMap::new())),
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            next_run: AtomicU64::new(0),
            skills: SkillRegistry::new(),
            prompts: PromptLibrary::new(),
            policies: Mutex::new(BTreeMap::new()),
            grants: Mutex::new(BTreeMap::new()),
            tools: Mutex::new(BTreeMap::new()),
            mcp: Mutex::new(BTreeMap::new()),
        }
    }

    /// Build the service with the production HTTPS transport.
    pub fn production() -> Result<Self, Error> {
        let transport: Arc<dyn ModelTransport> = Arc::new(HttpTransport::new()?);
        Ok(Self::new(AssistantConfig {
            transport: Some(transport),
            ..AssistantConfig::default()
        }))
    }

    pub fn audit(&self) -> Arc<AuditLog> {
        self.audit.clone()
    }

    /// Register a provider with the configured transport.
    pub fn register_provider(
        &self,
        owner: Owner,
        alias: &str,
        profile: ProviderProfile,
        credential: SecretText,
    ) -> Result<(), Error> {
        let transport = self.transport.clone().ok_or(Error::Unsupported)?;
        self.register_provider_with(owner, alias, profile, credential, transport)
    }

    /// Register a provider with an explicit transport.
    pub fn register_provider_with(
        &self,
        owner: Owner,
        alias: &str,
        profile: ProviderProfile,
        credential: SecretText,
        transport: Arc<dyn ModelTransport>,
    ) -> Result<(), Error> {
        self.register_models(owner, alias, vec![profile], credential, transport)
    }

    pub(crate) fn register_models(
        &self,
        owner: Owner,
        alias: &str,
        profiles: Vec<ProviderProfile>,
        credential: SecretText,
        transport: Arc<dyn ModelTransport>,
    ) -> Result<(), Error> {
        if !valid_tool_name(alias) || !(1..=16).contains(&profiles.len()) {
            return Err(Error::InvalidInput);
        }
        let base = &profiles[0];
        if profiles.iter().enumerate().any(|(index, profile)| {
            profile.kind() != base.kind()
                || profile.request_url() != base.request_url()
                || profiles[..index]
                    .iter()
                    .any(|other| other.model() == profile.model())
        }) {
            return Err(Error::InvalidInput);
        }
        let mut providers = lock(&self.providers);
        let count = providers.keys().filter(|(key, _)| *key == owner).count();
        if !providers.contains_key(&(owner, alias.to_owned())) && count >= MAX_PROVIDERS_PER_OWNER {
            return Err(Error::ResourceExhausted);
        }
        let _ = providers.insert(
            (owner, alias.to_owned()),
            ProviderEntry {
                profiles,
                credential,
                transport,
            },
        );
        drop(providers);
        self.audit.record(
            owner,
            AuditCategory::Provider,
            "assistant.provider",
            "registered",
            Some(alias),
        );
        Ok(())
    }

    pub fn remove_provider(&self, owner: Owner, alias: &str) -> Result<(), Error> {
        lock(&self.providers)
            .remove(&(owner, alias.to_owned()))
            .map(|_| ())
            .ok_or(Error::NotFound)
    }

    /// Create an empty conversation for the owner.
    pub fn create_conversation(&self, owner: Owner) -> Result<ConversationId, Error> {
        self.new_chat(owner, None)
    }

    #[cfg(any(feature = "web-service", feature = "web-proof"))]
    pub(crate) fn open_chat(
        &self,
        owner: Owner,
        session: ChatSession,
    ) -> Result<(ConversationId, Vec<String>), Error> {
        let providers = lock(&self.providers);
        let provider = providers
            .get(&(owner, "default".to_owned()))
            .ok_or(Error::Unsupported)?;
        let id = self.new_chat(owner, Some(session))?;
        Ok((
            id,
            provider
                .profiles
                .iter()
                .map(|p| p.model().to_owned())
                .collect(),
        ))
    }

    // Remove the bound context before cancelling. A finishing task only writes
    // back if its slot still exists. Never reclaim the same owner's other chats.
    #[cfg(any(feature = "web-service", feature = "web-proof"))]
    pub(crate) fn close_chat(
        &self,
        owner: Owner,
        session: SessionId,
        chat: Option<ConversationId>,
    ) -> Result<(), Error> {
        let mut conversations = lock(&self.conversations);
        let before = conversations.len();
        conversations.retain(|(o, id), entry| {
            !(*o == owner
                && entry.session.is_some_and(|bound| bound.id == session)
                && chat.is_none_or(|c| c == *id))
        });
        if chat.is_some() && before == conversations.len() {
            return Err(Error::NotFound);
        }
        for ((o, _), run) in lock(&self.runs).iter() {
            if *o == owner
                && run.session.is_some_and(|bound| bound.id == session)
                && chat.is_none_or(|c| c == run.conversation)
            {
                run.cancel();
            }
        }
        Ok(())
    }

    fn new_chat(
        &self,
        owner: Owner,
        session: Option<ChatSession>,
    ) -> Result<ConversationId, Error> {
        let conversation = Conversation::new(owner);
        let id = conversation.id();
        let mut conversations = lock(&self.conversations);
        let count = conversations
            .keys()
            .filter(|(key, _)| *key == owner)
            .count();
        if count >= MAX_CONVERSATIONS_PER_OWNER {
            return Err(Error::ResourceExhausted);
        }
        let _ = conversations.insert(
            (owner, id),
            StoredConversation {
                session,
                context: conversation,
            },
        );
        drop(conversations);
        self.audit.record(
            owner,
            AuditCategory::Context,
            "assistant.conversation",
            "created",
            None,
        );
        Ok(id)
    }

    pub fn conversation(&self, owner: Owner, id: ConversationId) -> Result<Conversation, Error> {
        lock(&self.conversations)
            .get(&(owner, id))
            .map(|entry| entry.context.clone())
            .ok_or(Error::NotFound)
    }

    pub fn set_system(&self, owner: Owner, id: ConversationId, text: &str) -> Result<(), Error> {
        lock(&self.conversations)
            .get_mut(&(owner, id))
            .ok_or(Error::NotFound)?
            .context
            .set_system(text)
    }

    pub fn attach(
        &self,
        owner: Owner,
        id: ConversationId,
        item: ContextItem,
        policy: ContextPolicy,
    ) -> Result<(), Error> {
        lock(&self.conversations)
            .get_mut(&(owner, id))
            .ok_or(Error::NotFound)?
            .context
            .attach(item, policy)
            .map(|_| ())
    }

    pub fn set_policy(&self, owner: Owner, policy: ApprovalPolicy) {
        let _ = lock(&self.policies).insert(owner, policy);
    }

    pub fn set_grants(&self, owner: Owner, grants: ScopeGrant) -> Result<(), Error> {
        if grants.owner() != owner {
            return Err(Error::PermissionDenied);
        }
        let _ = lock(&self.grants).insert(owner, grants);
        Ok(())
    }

    /// Register one tool executor for the owner.
    pub fn register_tool(
        &self,
        owner: Owner,
        definition: ToolDefinition,
        executor: Arc<dyn ToolExecutor>,
    ) -> Result<(), Error> {
        let name = definition.name().to_owned();
        self.registry(owner).register(definition, executor)?;
        self.audit.record(
            owner,
            AuditCategory::Tool,
            "assistant.tool",
            "registered",
            Some(&name),
        );
        Ok(())
    }

    pub fn tools(&self, owner: Owner) -> Vec<ToolDefinition> {
        self.registry(owner).definitions()
    }

    /// Register an initialized MCP client and its tools for the owner.
    pub async fn register_mcp(
        self: &Arc<Self>,
        owner: Owner,
        alias: &str,
        client: Arc<McpClient>,
        scope: &CallScope,
    ) -> Result<usize, Error> {
        if scope.owner() != owner || client.owner() != owner {
            return Err(Error::PermissionDenied);
        }
        if !valid_tool_name(alias) {
            return Err(Error::InvalidInput);
        }
        if lock(&self.mcp).contains_key(&(owner, alias.to_owned())) {
            return Err(Error::Conflict);
        }
        let count = lock(&self.mcp)
            .keys()
            .filter(|(key, _)| *key == owner)
            .count();
        if count >= MAX_MCP_PER_OWNER {
            return Err(Error::ResourceExhausted);
        }
        let _ = client.initialize(scope).await?;
        let _ = client.list_tools(scope).await?;
        let registered = client.register_into(&self.registry(owner))?;
        let mut mcp = lock(&self.mcp);
        if mcp.contains_key(&(owner, alias.to_owned()))
            || mcp.keys().filter(|(key, _)| *key == owner).count() >= MAX_MCP_PER_OWNER
        {
            return Err(Error::ResourceExhausted);
        }
        let _ = mcp.insert((owner, alias.to_owned()), client);
        self.audit.record(
            owner,
            AuditCategory::Mcp,
            "assistant.mcp",
            "registered",
            Some(alias),
        );
        Ok(registered)
    }

    pub fn disable_mcp(&self, owner: Owner, alias: &str) -> Result<(), Error> {
        let client = lock(&self.mcp)
            .remove(&(owner, alias.to_owned()))
            .ok_or(Error::NotFound)?;
        client.disable();
        self.audit.record(
            owner,
            AuditCategory::Mcp,
            "assistant.mcp",
            "disabled",
            Some(alias),
        );
        Ok(())
    }

    pub fn install_skill(&self, owner: Owner, skill: Skill) -> Result<(), Error> {
        let id = skill.id().as_str().to_owned();
        self.skills.install(owner, skill)?;
        self.audit.record(
            owner,
            AuditCategory::Skill,
            "assistant.skill",
            "installed",
            Some(&id),
        );
        Ok(())
    }

    pub fn skills(&self, owner: Owner) -> Vec<Skill> {
        self.skills.list(owner)
    }

    pub fn install_prompt(&self, owner: Owner, prompt: PromptTemplate) -> Result<(), Error> {
        let id = prompt.id().as_str().to_owned();
        self.prompts.install(owner, prompt)?;
        self.audit.record(
            owner,
            AuditCategory::Skill,
            "assistant.prompt",
            "installed",
            Some(&id),
        );
        Ok(())
    }

    pub fn prompts(&self, owner: Owner) -> Vec<PromptTemplate> {
        self.prompts.list(owner)
    }

    pub fn prompt(&self, owner: Owner, id: &str) -> Result<PromptTemplate, Error> {
        let id = PromptId::new(id)?;
        self.prompts.get(owner, &id).ok_or(Error::NotFound)
    }

    /// Start one bounded agent run and return its identifier.
    pub fn start_run(&self, owner: Owner, request: RunRequest) -> Result<u64, Error> {
        self.start_scoped_run(owner, request, None, None)
    }

    pub(crate) fn start_scoped_run(
        &self,
        owner: Owner,
        request: RunRequest,
        session: Option<ChatSession>,
        model: Option<&str>,
    ) -> Result<u64, Error> {
        if model.is_some() && session.is_none() {
            return Err(Error::InvalidInput);
        }
        if session.is_some() && (request.provider != "default" || request.skill.is_some()) {
            return Err(Error::InvalidInput);
        }
        self.prune_runs(owner);
        let grants = lock(&self.grants)
            .get(&owner)
            .cloned()
            .unwrap_or_else(|| ScopeGrant::new(owner));
        if grants.owner() != owner {
            return Err(Error::PermissionDenied);
        }
        let policy = lock(&self.policies)
            .get(&owner)
            .cloned()
            .unwrap_or_else(|| self.policy.clone());
        let (profile, credential, transport) = {
            let providers = lock(&self.providers);
            let entry = providers
                .get(&(owner, request.provider.clone()))
                .ok_or(Error::NotFound)?;
            let selected = match model {
                Some(id) => entry
                    .profiles
                    .iter()
                    .find(|p| p.model() == id)
                    .ok_or(Error::InvalidInput)?,
                None => &entry.profiles[0],
            };
            if session.is_some()
                && (request.text.trim().is_empty()
                    || request.text.chars().count() > 8192
                    || termera_ai::contains_secret(&request.text)
                    || request.text.contains(entry.credential.expose()))
            {
                return Err(Error::InvalidInput);
            }
            (
                selected.clone(),
                SecretText::new(entry.credential.expose())?,
                entry.transport.clone(),
            )
        };
        let skill = match request.skill.as_deref() {
            Some(id) => Some(self.skills.find(owner, id).ok_or(Error::NotFound)?),
            None => None,
        };
        if lock(&self.runs)
            .keys()
            .filter(|(key, _)| *key == owner)
            .count()
            >= MAX_RUNS_PER_OWNER
        {
            return Err(Error::ResourceExhausted);
        }
        let run_id = self
            .next_run
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        // Bound chat is advice only. Do not inherit registered executors or
        // consent from an unbound agent, even if an embedding adds them.
        let tool_registry = if session.is_some() {
            Arc::new(ToolRegistry::new())
        } else {
            self.registry(owner)
        };
        let guard_key = SecretText::new(credential.expose())?;
        let agent = Agent::new(
            owner,
            Provider::new(profile, credential, transport),
            AgentServices {
                tools: tool_registry,
                policy,
                grants,
                approvals: self.approvals.clone(),
                audit: self.audit.clone(),
                limits: if session.is_some() {
                    self.limits.with_max_steps(1)?
                } else {
                    self.limits
                },
                dispatch: self.dispatch,
                skill,
            },
        )?;
        let shared = Arc::new(RunShared::new(session, request.conversation));
        let conversation = {
            let mut conversations = lock(&self.conversations);
            let conversation = conversations
                .get_mut(&(owner, request.conversation))
                .filter(|entry| entry.session == session)
                .ok_or(Error::NotFound)?;
            let mut active = lock(&self.active);
            if active.contains_key(&(owner, request.conversation)) {
                return Err(Error::Conflict);
            }
            let mut runs = lock(&self.runs);
            if runs.keys().filter(|(key, _)| *key == owner).count() >= MAX_RUNS_PER_OWNER {
                return Err(Error::ResourceExhausted);
            }
            let mut turn = conversation.context.clone();
            turn.push_user(&request.text)?;
            let _ = active.insert((owner, request.conversation), run_id);
            let _ = runs.insert((owner, run_id), shared.clone());
            turn
        };
        self.audit.record(
            owner,
            AuditCategory::Provider,
            "assistant.run",
            "started",
            Some(&format!("{} {run_id}", request.provider)),
        );
        let conversations = self.conversations.clone();
        let active = self.active.clone();
        let pending = self.pending.clone();
        let audit = self.audit.clone();
        let timeout = self.timeout;
        let conversation_id = request.conversation;
        let scope = CallScope::new(
            owner,
            Instant::now() + timeout,
            lock(&shared.state).cancellation.clone(),
        );
        tokio::spawn(async move {
            let mut sink = AssistantSink {
                run: shared.clone(),
                tool_calls: 0,
                guard_key,
                line: String::new(),
                blocked: false,
            };
            let approver = ChannelApprover {
                owner,
                run: shared.clone(),
                pending: pending.clone(),
            };
            let mut conversation = conversation;
            let result = agent
                .run(&mut conversation, &scope, &approver, &mut sink)
                .await
                .and_then(|run| {
                    scope.check()?;
                    if sink.blocked
                        || run.text().contains(sink.guard_key.expose())
                        || (session.is_some()
                            && (run.finish() != FinishReason::Stop
                                || run.tool_calls() != 0
                                || termera_ai::contains_secret(run.text())))
                    {
                        return Err(Error::Unavailable);
                    }
                    Ok(run)
                });
            // Failed or stopped bound turns must not silently become part of a retry.
            if !sink.blocked
                && !sink.line.contains(sink.guard_key.expose())
                && (session.is_none() || (result.is_ok() && !scope.cancellation().is_cancelled()))
                && let Ok(mut stored) = conversations.lock()
                && let Some(slot) = stored.get_mut(&(owner, conversation_id))
            {
                slot.context = conversation;
            }
            if let Ok(mut active) = active.lock() {
                active.remove(&(owner, conversation_id));
            }
            for plan in shared.plan_ids() {
                if let Ok(mut pending) = pending.lock() {
                    pending.remove(&(owner, plan));
                }
            }
            let cancelled = scope.cancellation().is_cancelled();
            match result {
                Ok(run) => {
                    let reply = AssistantReply {
                        text: run.text().to_owned(),
                        usage: run.usage(),
                        steps: run.steps(),
                        tool_calls: sink.tool_calls,
                    };
                    shared.push(AssistantEventKind::Completed(reply));
                    audit.record(
                        owner,
                        AuditCategory::Provider,
                        "assistant.run",
                        "completed",
                        None,
                    );
                }
                Err(error) => {
                    shared.push(AssistantEventKind::Failed(error.code()));
                    audit.record(
                        owner,
                        AuditCategory::Provider,
                        "assistant.run",
                        if error == Error::Cancelled {
                            "cancelled"
                        } else {
                            "failed"
                        },
                        Some(error.code()),
                    );
                }
            }
            shared.finish(cancelled);
        });
        Ok(run_id)
    }

    /// Read the events of a run after a sequence number.
    pub fn events(&self, owner: Owner, run: u64, after: u64) -> Result<RunSnapshot, Error> {
        self.scoped_events(owner, run, after, None)
    }

    fn scoped_run(
        &self,
        owner: Owner,
        run: u64,
        session: Option<ChatSession>,
    ) -> Result<Arc<RunShared>, Error> {
        let shared = lock(&self.runs)
            .get(&(owner, run))
            .filter(|entry| entry.session == session)
            .cloned()
            .ok_or(Error::NotFound)?;
        // The bounded run cache can outlive a chat. Its events must not.
        if session.is_some()
            && !lock(&self.conversations).contains_key(&(owner, shared.conversation))
        {
            return Err(Error::NotFound);
        }
        Ok(shared)
    }

    pub(crate) fn scoped_events(
        &self,
        owner: Owner,
        run: u64,
        after: u64,
        session: Option<ChatSession>,
    ) -> Result<RunSnapshot, Error> {
        self.prune_runs(owner);
        let shared = self.scoped_run(owner, run, session)?;
        Ok(shared.snapshot(after))
    }

    /// Answer one pending approval request.
    pub fn decide(&self, owner: Owner, plan: u64, decision: ApprovalDecision) -> Result<(), Error> {
        let sender = lock(&self.pending)
            .remove(&(owner, plan))
            .ok_or(Error::NotFound)?;
        self.audit.record(
            owner,
            AuditCategory::Approval,
            "assistant.decision",
            if decision.is_approved() {
                "approved"
            } else {
                "denied"
            },
            Some(&plan.to_string()),
        );
        sender.send(decision).map_err(|_| Error::NotFound)
    }

    /// Cancel one run and release any pending approval.
    pub fn cancel_run(&self, owner: Owner, run: u64) -> Result<(), Error> {
        self.cancel_scoped_run(owner, run, None)
    }

    pub(crate) fn cancel_scoped_run(
        &self,
        owner: Owner,
        run: u64,
        session: Option<ChatSession>,
    ) -> Result<(), Error> {
        let shared = self.scoped_run(owner, run, session)?;
        shared.cancel();
        for plan in shared.plan_ids() {
            let _ = lock(&self.pending).remove(&(owner, plan));
        }
        self.audit.record(
            owner,
            AuditCategory::Provider,
            "assistant.run",
            "cancel_requested",
            Some(&run.to_string()),
        );
        Ok(())
    }

    fn registry(&self, owner: Owner) -> Arc<ToolRegistry> {
        let mut tools = lock(&self.tools);
        tools
            .entry(owner)
            .or_insert_with(|| Arc::new(ToolRegistry::new()))
            .clone()
    }

    fn prune_runs(&self, owner: Owner) {
        let now = Instant::now();
        let mut runs = lock(&self.runs);
        self.cleanup_finished(&mut runs, owner, now);
    }

    fn cleanup_finished(&self, runs: &mut RunMap, owner: Owner, now: Instant) {
        let mut expired = Vec::new();
        for (key, run) in runs.iter() {
            if key.0 == owner && run.expired(now) {
                expired.push(key.1);
            }
        }
        for run in expired {
            let _ = runs.remove(&(owner, run));
        }
    }
}

struct AssistantSink {
    run: Arc<RunShared>,
    tool_calls: u16,
    guard_key: SecretText,
    line: String,
    blocked: bool,
}

impl AssistantSink {
    // A credential cannot contain a newline. Hold incomplete lines so that a
    // fragmented credential never reaches an event snapshot in pieces.
    fn text(&mut self, delta: &str) {
        if self.blocked {
            return;
        }
        for part in delta.split_inclusive('\n') {
            self.line.push_str(part);
            if part.ends_with('\n') {
                if self.line.contains(self.guard_key.expose())
                    || (self.run.session.is_some() && termera_ai::contains_secret(&self.line))
                {
                    self.blocked = true;
                    self.run.cancel();
                    return;
                }
                self.run
                    .push(AssistantEventKind::Text(std::mem::take(&mut self.line)));
            }
        }
    }
}

impl AgentSink for AssistantSink {
    fn event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TextDelta(text) => self.text(text),
            AgentEvent::Usage(usage) => self.run.push(AssistantEventKind::Usage(*usage)),
            AgentEvent::ToolFinished(_) => {
                self.tool_calls = self.tool_calls.saturating_add(1);
            }
            _ => {}
        }
    }
}

#[test]
fn fragmented_provider_credentials_never_enter_the_event_queue() {
    let run = Arc::new(RunShared::new(None, ConversationId::new(1).unwrap()));
    let mut sink = AssistantSink {
        run: run.clone(),
        guard_key: SecretText::new("fixture-key").unwrap(),
        tool_calls: 0,
        blocked: false,
        line: String::new(),
    };
    sink.text("first\nfixt");
    assert_eq!(run.snapshot(0).events().len(), 1);
    sink.text("ure-key\nmore\n");
    assert!(sink.blocked);
    let events = run.snapshot(0);
    assert_eq!(events.events().len(), 1);
    assert!(
        matches!(events.events()[0].kind(), AssistantEventKind::Text(text) if text == "first\n")
    );
}

struct ChannelApprover {
    owner: Owner,
    run: Arc<RunShared>,
    pending: Arc<Mutex<PendingApprovals>>,
}

impl Approver for ChannelApprover {
    fn decide<'a>(
        &'a self,
        request: &'a ApprovalRequest,
    ) -> CapabilityFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            let plan = request.plan().clone();
            let id = plan.id();
            self.run.add_plan(id);
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let _ = lock(&self.pending).insert((self.owner, id), sender);
            self.run.push(AssistantEventKind::ApprovalRequired(plan));
            receiver.await.map_err(|_| Error::Cancelled)
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}
