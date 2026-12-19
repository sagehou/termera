# AI, Skills and MCP

`termera-ai` is the UI-independent AI layer for P20 [#16](https://github.com/sagehou/termera/issues/16). It provides model providers, the tool policy and agent loop, Skills, the prompt library, and the Model Context Protocol client and server. Native Slint and Web views consume these services; no view owns a provider connection or an agent run.

The crate depends on `termera-domain` for `Owner`, identifiers and stable errors, and on Tokio, reqwest with rustls, `serde_json` and `webpki-roots`. It does not depend on Slint, Svelte, a terminal engine, or a database driver. Executors for terminal, database, file and host tools are supplied by the clients that own those capabilities.

## Desktop gateway

[Desktop chat](NATIVE_SHELL.md#desktop-ai-chat) uses the streaming provider below. The desktop adapter buffers a whole turn before displaying it. A failed, cancelled, incomplete or tool-bearing reply cannot enter history. It checks the active key in both directions as well as common sensitive patterns. This cannot detect every encoding or unrelated secret.

A user may explicitly save a single HTTPS configuration in Windows Credential Manager, macOS Keychain or Linux Secret Service. The adapter uses the separate com.sagehou.termera.ai service and one account per tenant and user. Each record binds the credential to the protocol, validated endpoint and complete model list. Only a fresh key can be applied with an edited destination. No fallback file is written when the service is unavailable. Access runs on a blocking worker with editing and sending disabled. The desktop chat has no tool executor or implicit terminal context. Web and Android do not consume desktop credentials.

An explicit terminal excerpt uses ContextItem::terminal_selection and the default credential-denying policy on a separate copy of the outgoing conversation. The active SSH session must match both at capture and at send. The stored chat excludes the attachment and a retry requires fresh selection. The provider can repeat content in its answer. [Review and limits](NATIVE_SHELL.md#desktop-ai-chat)

## Provider contract

| Item | Rule |
|---|---|
| Kinds | `OpenAiCompatible` (`/chat/completions`) and `AnthropicCompatible` (`/messages`). |
| Endpoint | HTTPS only. Plain HTTP is accepted only for `localhost`, `127.0.0.1` and `::1` so a local model server stays reachable. No user info, query, fragment or `..` path segment. |
| Base path | Defaults to `/v1`; the wire suffix is appended to the base path. |
| Credential | `SecretText`; OpenAI uses `Authorization: Bearer`, Anthropic uses `x-api-key` and `anthropic-version: 2023-06-01`. A credential is never rendered in `Debug`, an error, an audit entry or a model context. |
| Transport | `ModelTransport` sends one `ModelRequest` and returns a streaming `ModelResponse`. `HttpTransport` is the production adapter: no redirects, no proxy, no retries, content coding disabled, connect timeout 10 s, TLS roots from `webpki-roots`, and the ring provider installed once. |
| Streaming | Server-Sent Events parsed incrementally. Both wire formats become `ChatEvent::{Text, ToolCall, Usage, Finish}`. A missing stream end is reported, not guessed. |
| Errors | 401 `authentication_failed`, 403 `permission_denied`, 404 `not_found`, 400/422 `invalid_input`, 408/504 `deadline_exceeded`, 413/429 `resource_exhausted`, 5xx `unavailable`. Provider error bodies are never surfaced verbatim. |
| Cancellation | Every read polls the caller's `CallScope` cancellation flag and deadline; transport reads poll at 100 ms. |
| Retry | None. A caller decides whether to start a new turn. |

| Setting | Default | Allowed |
|---|---:|---|
| Output tokens | 4,096 | 1 through 131,072 |
| Response budget | 4 MiB | up to 16 MiB |
| Request start timeout | 120 s | up to 600 s |
| SSE event | 256 KiB | fixed |
| Tools per request | — | at most 64 |

## Context and attachments

A conversation is owner-scoped and bounded. Attached terminal, database, file and log content is framed as untrusted data with a notice; it is never presented as an instruction.

| Item | Limit |
|---|---:|
| System instruction | 8,192 characters |
| One message | 32,768 characters |
| Total conversation | 131,072 characters |
| Messages | 128 |
| Context items | 8 |
| One context item | 16,384 characters |
| Tool calls per assistant message | 16 |
| Tool arguments | 16,384 bytes |
| Recorded warnings | 32 |

`ContextPolicy` refuses any item that contains a credential (`api_key`, bearer token, private key, URL user info and the like). The check covers the label and the text, because both are written into the model context. An explicitly authorized policy may attach the item the user selected; tool output is always redacted regardless. `ContextWarning` records instruction-like text found in data, and the tool-result block names the risk so the model can discount it.

## Tool contract

A `ToolDefinition` carries a validated name (`[a-z0-9][a-z0-9_.-]*`, at most 64 bytes), a bounded description, a JSON Schema, a declared `RiskClass`, a `TargetKind` and an optional argument classifier. The standard catalog covers `terminal.read`, `terminal.send`, `ssh.exec`, `database.query`, `files.read`, `files.write`, `host.probe` and `containers.logs`; a client registers an executor for each definition it supports.

The schema subset is validated before registration and before execution: `type`, `properties`, `required`, `additionalProperties` (boolean), `items`, `enum`, `minimum`, `maximum`, `minLength`, `maxLength`, `minItems` and `maxItems`. Root schemas must be objects. Depth is limited to 16, properties and required entries to 64, enum values to 256 and a serialized schema to 16 KiB. Unknown keywords are ignored for validation but remain in the provider schema.

`ToolExecution` carries the call, the resolved target, the caller's scope and the grants. Every executor calls `execution.check()` before work and maps `termera_domain::Error` for failures.

### Risk classification

| Class | Meaning |
|---|---|
| `read_only` | No state change. |
| `mutating` | Writes state or sends input; confirmation depends on the mode. |
| `destructive` | Deletes data, changes service state, escalates privilege or runs arbitrary code; never auto-approved. |

`classify_command` tokenizes with quote handling, splits on shell operators, removes environment assignments, unwraps `env`, `nice`, `nohup`, `command`, `time`, `stdbuf`, `setsid`, `ionice`, `taskset`, `chrt`, `timeout`, `flock`, `watch` and `busybox`, and treats `sudo`/`doas`/`su` as destructive privilege escalation. `env -S`/`--split-string` is parsed, including GNU long-option abbreviations and `-u`/`-C` value clusters, and its command string is classified recursively instead of being skipped as an option value. `$(...)`, `<(...)` and backtick substitutions are extracted and classified recursively, and a substitution itself is at least a mutation. Read-only commands (`ls`, `cat`, `df`, `git status`, `kubectl get`, `systemctl status`, a plain `curl`) stay read-only; redirections, `find -delete/-exec`, `rm`, `dd`, `mkfs`, `shutdown`, `iptables`, `chmod`, `git clean`, `git reset --hard`, forced pushes, `bash -c`, `xargs` and an unknown program escalate. An unparsed substitution is destructive.

`classify_sql` classifies each statement. `DROP`/`TRUNCATE`/`GRANT`/`REVOKE` are destructive; writes are mutations and a CTE is a mutation until an adapter proves otherwise. `SELECT ... INTO` is a mutation for a target table, `OUTFILE`/`DUMPFILE` or a session variable; `SELECT` without `INTO` stays read-only. MySQL/MariaDB executable comments (`/*!50000 ... */`, `/*M!... */`) are extracted and classified instead of being discarded as comments. `EXPLAIN` without `ANALYZE` is a read-only plan even for a write statement; `EXPLAIN ANALYZE` executes the explained statement and keeps its risk. A `PRAGMA` is read-only only in the bare form for an allowlisted query, or with a parenthesized read argument for a query pragma; an `=` assignment and any value pragma such as `user_version(7)` or `journal_mode(DELETE)` are mutations. `database.query` declares read-only and takes its real risk from the statement, so a trusted profile cannot turn `INSERT` or `DROP` into an auto-approved call. `ssh.exec` is always destructive because the remote shell can execute arbitrary code, even when the submitted command looks read-only; trusted mode cannot exempt it. Classification informs policy; it never grants permission.

## Approval and scope

| Mode | Read-only | Mutating | Destructive |
|---|---|---|---|
| `read_only` | allow | deny `read_only_mode` | deny |
| `ask` | allow | consent | consent, if enabled |
| `trusted` | allow | consent, unless the tool was added with `with_trusted_tool` | consent, if enabled |

`allow_destructive` defaults to false, so a destructive call is denied until the profile enables confirmation. `max_risk` is an absolute ceiling. Trusted mode never blanket-allows mutations: only the tools the operator listed explicitly run without a prompt, and a destructive call is always confirmed. A confirmation is a `ToolPlan` with a bounded, redacted preview, a digest over the tool, target and canonical arguments, and a 300 s expiry (default; configured by `DispatchLimits`). `Approvals` stores at most 16 pending plans, issues a single-use `Consent`, rejects a replay, and drops expired plans. A consent is bound to the owner and plan digest.

Dispatch order is fixed:

1. Check the caller scope.
2. Resolve the definition and the tool grant.
3. Validate arguments against the schema.
4. Resolve the target (`session_id`, `connection_id`, `path` or host) and check the grant.
5. Classify the call and apply the policy to the tool name and the actual arguments.
6. When required, propose a plan, ask the `Approver`, approve and consume the consent.
7. Execute with the caller's deadline and a 100 ms cancellation poll.
8. Redact and bound the result, then record the audit entry.

`ScopeGrant` lists at most 64 sessions, 64 connections, 8 workspace roots and 64 tools. Paths are normalized lexically: both `/` and `\` are separators, `.` is removed, `..` may not move above the root, and a grant matches only the root or a path below it. Absolute paths and Windows drive prefixes are supported; relative paths, control characters, alternate-data-stream colons and paths above the root are refused. A target outside the grant is a `permission_denied` tool result and an audit entry, not an I/O attempt.

## Server entry

`termera-server::assistant::Assistant` is the formal server composition of this crate. `termera-server::v1::Service::with_assistant` maps it onto the API contract, and the Web service exposes `/api/v1/assistant/...` routes for a conversation, a run, run events, approval decisions, cancellation and Skills. The service is owner-scoped and bounded: at most 8 providers, 32 conversations, 8 runs, 4 MCP clients and 128 events per run and owner, with finished runs readable for 10 minutes.

A run starts with a registered provider and an installed Skill, appends the user message, spawns the bounded agent loop and reports text, approval requests, usage and the final answer through a per-run event sequence. An approval is answered with `Assistant::decide`; a cancellation with `Assistant::cancel_run`. `register_mcp` initializes a client, registers its namespaced tools with the owner's registry and keeps the client for revocation. `register_tool` is the executor boundary: the native or Web embedding supplies the terminal, database, file, container or host executor it owns.

The Web service reads `TERMERA_AI_PROVIDER` (`openai` or `anthropic`), `TERMERA_AI_ENDPOINT`, `TERMERA_AI_MODEL` and `TERMERA_AI_CREDENTIAL_FILE` at startup and registers the provider for every authenticated principal. For multiple models, replace TERMERA_AI_MODEL with TERMERA_AI_MODELS, a comma-separated list of 1–16 unique IDs in display order. All models share the same protocol, URL and operator-mounted credential file. Setting both variables fails startup. The first model is the default. Browsers receive model names only. Without a configured provider, opening a bound chat returns unsupported.

### Web SSH chat

The right-side AI workspace creates separate, temporary chats. Pick a live SSH session explicitly. The default selection follows the active terminal only when starting a new chat. Existing chats keep their own draft and history. Matching host names or connection profiles never retarget a chat. The browser does not persist chats, read terminal output, send input, render provider HTML or replay a failed turn. Only submit text appropriate for the configured provider. A stopped run may already have reached that provider.

Under `/api/v1/sessions/{instance-prefixed-id}/assistant`, all requests require the usual bearer authentication. POST `/conversations` returns the conversation ID, default model and ordered models array, or `unsupported` without a default provider. POST `/runs` accepts a conversation ID, text up to 8,192 characters and an optional model ID from the authenticated owner’s server list. The client cannot override the provider, URL or credentials. Partial event snapshots contain complete lines to avoid splitting credential checks across deltas. The final event carries the complete reply. A failed bound request leaves conversation history unchanged. GET `/runs/{run}?after={cursor}` and POST `/runs/{run}/cancel` use the existing run contract. These routes require the same owner, attached terminal lease and active session state sequence; the unbound routes cannot operate on a bound run. A fresh tool registry is empty even if other agents have executors. DELETE `/conversations/{id}` closes the chat and cancels its runs. Closing the SSH lease also reclaims its chats. The same per-owner run budget and 10-minute cache apply; a closed conversation's cached events are no longer accessible.

## Agent loop

`Agent::run` requires a `Conversation` and a `CallScope` for the same owner, a `Provider`, registered tools, an `ApprovalPolicy`, a `ScopeGrant`, `Approvals`, an `AuditLog`, limits and an optional Skill. A run streams one model turn, appends the assistant message, dispatches each tool call, appends bounded untrusted tool results, and repeats until the model answers or a budget is exhausted. Limits default to 8 model turns and 16 tool calls, with at most 4 calls per turn and 16,384 characters per tool result; the maxima are 32/128/16. Cancellation and the deadline abort the run; an exhausted budget returns `resource_exhausted` and records `agent.budget`.

`AgentEvent` reports start, text deltas, usage, proposed plans, tool start/finish and completion. Every tool result is framed as untrusted data. When a run ends, the conversation contains the assistant answer and every tool result, so a client can re-render it without replaying side effects.

## Skills and prompts

A `Skill` is an owner-scoped, versioned instruction set with an optional tool allowlist. Installing more than 32 skills per owner is refused. Every field (name, description and instructions) is checked for a credential when the skill is created, and the agent re-checks the name and instructions before adding them to the system message. A skill with an allowlist narrows the tools offered to the model and is intersected with the grant; a skill that names an unregistered or ungranted tool is rejected when the agent is constructed. Its instructions are added to the system message under a `Skill:` heading, bounded by the 8 KiB system limit.

`PromptTemplate` has a title, a body of at most 4 KiB and up to 16 `{variable}` placeholders. Rendering requires a value for each placeholder, refuses a credential in the body or in a value, and bounds the result. A library holds at most 64 prompts per owner.

## MCP

The client and server speak JSON-RPC 2.0 over newline-delimited frames. `PROTOCOL_VERSION` is `2025-06-18`; `2024-11-05` is also accepted from a server. A frame is limited to 1 MiB, blank lines are ignored, and a partial frame at end of stream is an error. `LineTransport` owns the reader, writer and partial-line buffer; `duplex_pair` provides an in-memory pair for tests and embedded peers. A stdio or authenticated HTTP transport implements `McpTransport` in the client that embeds it.

### Client

- `initialize` negotiates the version, records the server name, version and advertised capabilities, checks that the version is supported, and sends `notifications/initialized`. A server whose version is not supported is `unsupported`.
- `list_tools` follows at most 8 pages, accepts at most 64 tools by default (256 maximum), validates every name and schema, and skips an invalid tool instead of trusting it. `list_resources` and `list_prompts` are bounded likewise.
- `call_tool` requires the tool to be discovered, validates the arguments against the advertised schema, sends `tools/call`, accepts text content or structured content, bounds the result, redacts it and maps `isError`. A binary resource is `unsupported`.
- `McpPolicy` is disabled until the operator enables the server. It decides whether tools, resources and prompts are available, limits the tool count and result size, records the risk assigned to MCP tools (a mutation by default), and can allowlist tool names. A disabled server or a disallowed tool returns `permission_denied` without I/O.
- Every method checks that the call scope belongs to the client owner and refuses a foreign scope with `permission_denied` before sending a frame.
- A queued request waits for the stream lock, cancellation or deadline. Recheck scope and client state before assigning an ID. A queued interruption writes no request. During response reads, cancellation wakes the client and the deadline has its own timer. The client awaits a `notifications/cancelled` write for the active ID and returns the original interruption. Failed notification writes produce a payload-free audit event. Delivery remains best effort on a broken transport. Ignore replies for earlier IDs.
- `McpAuth` is the connection credential. `initialize` calls `McpTransport::authenticate` before the handshake, so an HTTP adapter sets its authorization header and a stdio adapter can validate a launch token. The token is never placed in a JSON-RPC frame.
- `definitions` namespaces each tool as `mcp__<server>__<tool>` (lowercase, at most 64 bytes) and `register_into` registers the definitions with one executor. The namespaced name must be granted before the agent can call it, and the call still goes through the shared dispatch path.

### Server

- `serve` verifies the credential presented at connection setup with a constant-time comparison. A missing or wrong token is `permission_denied` and records `mcp.auth`.
- `initialize` returns the version, capabilities and server identity. Other methods before it fail with `initialize is required first`.
- `tools/list` exposes only tools registered in the server registry and granted to the connection, at most 64.
- `tools/call` builds a tool call, dispatches it through the same schema, scope, policy, approval and audit path, and returns text content with `isError`. A policy denial is an error result; a cancelled or timed-out request is JSON-RPC `-32800`.
- Requests run concurrently, at most 8 at a time. Admission checks the limit, rejects a duplicate request id and inserts under one lock, so no request can bypass the bound. A `notifications/cancelled` frame sets the matching request's cancellation flag, and the dispatcher's 100 ms poll interrupts the executor. Exceeding the pending limit returns an internal error instead of blocking the reader.
- Interrupting an approval releases its pending plan. A dispatcher can drop a suspended executor before it polls the cancellation flag again. Executors must release owned resources on drop and avoid detached work that can outlive the call. A cancelled result does not guarantee rollback of effects already committed.
- Closing the connection marks the server closed and cancels every pending request; a request task checks the flag before dispatch and before sending, so work cannot continue or write to a closed transport after `serve` returns.

## Audit and redaction

The audit log keeps one ring of at most 256 entries per owner and at most 64 owners, so a busy owner cannot evict another owner's history. Entries carry a stable category (`provider`, `tool`, `approval`, `mcp`, `skill`, `context`), action, outcome and a 200-character detail. Prompt text, tool arguments, tool output and credentials are never recorded; details are redacted again before storage. `redact_text` removes private-key blocks, authorization headers, bearer tokens, URL credentials, sensitive assignments, common token prefixes and JWTs. `redact_json` applies the same rules recursively.

## Platform support and pending integration

[P24A](evidence/p24/README.md#p24a-cancellation-regression) covers the shared MCP cancellation failure. P24F owns client conversations, scoped session tools and approvals. Skills and MCP management views can follow. [P24 delivery order](EXECUTION_ORDER.md#p24-delivery-order)

The crate and the server entry are platform-neutral and are compiled and tested on Linux, Windows and macOS. Provider streaming over TLS, file paths, MCP frames, the server approval/Skills/MCP path and cross-owner isolation are covered by the hosted suite. The following remain later increments:

- Native and Web views for the AI conversation, approval dialog, Skills and MCP settings; the server routes exist but the Svelte views do not.
- Executors that connect the catalog definitions to the SSH/session, database, file, container and host adapters, and per-tenant executor policy for the Web client.
- Streaming tool arguments, resource subscriptions, sampling and server-initiated requests.
- Image attachments, a vector prompt index and multi-panel orchestration.
- An HTTP MCP transport (Streamable HTTP with SSE) and OAuth device flow.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

`.github/workflows/ai.yml` runs the AI suite on Linux, Windows and macOS and re-runs the dependency-boundary check. `.github/workflows/ci.yml` runs the workspace suite, including the `termera-server` assistant tests, and `.github/workflows/web-service.yml` builds the server with `web-proof` and `web-service`. Acceptance evidence is attached to the draft pull request for #16.

The [desktop draft action](NATIVE_SHELL.md#desktop-ai-chat) checks the selected conversation, assistant message and current live SSH session before staging a single-line suggestion. The editor can copy a draft explicitly. It has no terminal write capability or model context attachment.
