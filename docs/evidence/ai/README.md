# AI integration evidence

P20 [#16](https://github.com/sagehou/termera/issues/16) is delivered by the UI-independent `termera-ai` crate. This directory records the checks that accept the increment.

## What the suite covers

| Area | Evidence |
|---|---|
| OpenAI-compatible provider | Request body, headers and base URL; streamed text, tool calls and usage; `[DONE]` handling; status mapping. |
| Anthropic-compatible provider | `/messages` request with a merged system prompt and tool-result blocks; message, content-block and usage events. |
| Streaming boundaries | Incremental SSE parsing across chunks, multiline data, comments, oversized events, oversized responses and an unterminated stream. |
| Cancellation | A cancelled scope stops a pending provider read; MCP cancellation reaches the server and interrupts a running executor. |
| Context and secrets | Bounded history, context limits, refusal of credentials without explicit authorization, tool-output redaction, untrusted framing and injection warnings. |
| Tool contract | Schema validation before registration and execution, target resolution, command and SQL risk classification, grant enforcement, policy decisions, consent single use and expiry. |
| Agent loop | Confirmation and execution, denial returned to the conversation, out-of-scope refusal, read-only tool filtering, skill narrowing, step budget and completion events. |
| MCP | Framed transport, handshake and version check, authentication rejection, tool discovery, schema-checked calls, policy denial, disabled server, allowlisted tools and cancellation. |
| Audit | Owner scoping, bounded ring, redacted detail and stable action codes. |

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
| `.github/workflows/ai.yml` | [48092888600](https://github.com/sagehou/termera/actions/runs/48092888600) | `Contracts and agent` (formatting, dependency boundaries, Clippy, the AI suite) passed on Ubuntu 24.04; `Compatibility` passed on Windows 2025 and macOS 15 Intel. |
| `.github/workflows/ci.yml` | [48092888745](https://github.com/sagehou/termera/actions/runs/48092888745) | The full workspace suite (formatting, check, boundaries, Clippy and tests) passed on Linux, Windows 2025 and macOS 15 Intel. |

The code commit is `b16a293`. This environment does not install dependencies, compile, or run tests locally; hosted CI is the acceptance evidence. Merging, closing the issue and releasing remain with the repository owner.
