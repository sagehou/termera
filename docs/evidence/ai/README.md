# AI integration evidence

P20 [#16](https://github.com/sagehou/termera/issues/16) is delivered by the UI-independent `termera-ai` crate. This directory records the checks that accept the increment.

## What the suite covers

| Area | Evidence |
|---|---|
| OpenAI-compatible provider | Request body, headers and base URL; streamed text, tool calls and usage; `[DONE]` handling; status mapping. |
| Anthropic-compatible provider | `/messages` request with a merged system prompt and tool-result blocks; message, content-block and usage events. |
| Streaming boundaries | Incremental SSE parsing across chunks, multiline data, comments, oversized events, oversized responses and an unterminated stream. |
| Cancellation | A cancelled scope stops a pending provider read; MCP cancellation reaches the server and interrupts a running executor; closing a connection cancels an admitted but unfinished call. |
| Context and secrets | Bounded history, context limits, refusal of credentials in either the text or the label without explicit authorization, tool-output redaction, untrusted framing and injection warnings. |
| Tool contract | Schema validation before registration and execution, including `required` without a `properties` block, target resolution, command and SQL risk classification, grant enforcement, per-tool trusted mode, consent single use and expiry. |
| Command risk | Quoted tokens, environment assignments, wrapper commands (`env`, `nice`, `timeout`, `flock`, `xargs` and the rest), `env -S`/`--split-string` including GNU long-option abbreviations and `-u` value clusters, `$(...)`, `<(...)`, backtick substitutions and unparsed-input rejection. |
| SQL risk | Plain `EXPLAIN` is read-only, `EXPLAIN ANALYZE` keeps the explained statement's risk, `SELECT ... INTO` is a mutation, MySQL executable comments are classified, a `PRAGMA` assignment or parenthesized value (`user_version(7)`, `journal_mode(DELETE)`) is a mutation, and only query pragmas with a read argument stay read-only; `database.query` takes its risk from the statement. |
| Remote shell risk | `ssh.exec` is destructive even for a read-only remote command; trusted mode with an explicit `ssh.exec` trust entry still requires consent. |
| Agent loop | Confirmation and execution, denial returned to the conversation, out-of-scope refusal, read-only tool filtering, skill narrowing, step budget and completion events. |
| MCP | Framed transport, handshake and version check, connection authentication before the handshake, owner-bound client scopes, atomic pending admission and duplicate-id rejection, tool discovery, schema-checked calls, policy denial, disabled server, allowlisted tools, cancellation and close cleanup. |
| Audit | One bounded ring per owner with an owner cap, redacted detail and stable action codes; a busy owner cannot evict another owner's entries. |
| Server entry | `termera-server::assistant::Assistant` wires providers, conversations, runs, approval decisions, Skills and MCP registration into the v1 contract and Web routes, with bounded owner-scoped state and a cross-owner rejection test. |

## Local command set

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

## Hosted checks

| Workflow | Run | Jobs and result |
|---|---|---|
| `.github/workflows/ai.yml` | [48177527859](https://github.com/sagehou/termera/actions/runs/48177527859) | `Contracts and agent` (formatting, dependency boundaries, Clippy, the AI suite) passed on Ubuntu 24.04; `Compatibility` passed on Windows 2025 and macOS 15 Intel. |
| `.github/workflows/ci.yml` | [48177527777](https://github.com/sagehou/termera/actions/runs/48177527777) | The full workspace suite (formatting, check, boundaries, Clippy and tests) passed on Linux, Windows 2025 and macOS 15 Intel, including the `termera-server` assistant tests. |

The code commit is `1cc6c48`. It includes the first review round (risk classifiers, trusted policy, MCP lifecycle and owner checks, audit isolation, context and Skill secret checks, schema `required`, server entry), the second round (parenthesized `PRAGMA` writes, `env -S` split strings, and `ssh.exec` always destructive), and the third round (`SELECT ... INTO`, MySQL executable comments, GNU env long-option abbreviations and `-u` value clusters). The server entry itself is unchanged since `eb16ba3`, whose Web service run [48125746779](https://github.com/sagehou/termera/actions/runs/48125746779) remains the last Web build. This environment does not install dependencies, compile, or run tests locally; hosted CI is the acceptance evidence. Merging, closing the issue and releasing remain with the repository owner.
