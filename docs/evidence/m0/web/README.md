# P13 Web proof

The Svelte workspace calls the same `termera_core::Application` and `termera_session::SessionManager` available to native clients. The proof serves one mock echo connection per authenticated owner. The browser can open it, exchange UTF-8 text, reconnect to the same session and close it. Session admission, input queues and lifecycle stay in Rust. [P13 / #23](https://github.com/sagehou/termera/issues/23) · [Shared session runtime](../../../SESSION_RUNTIME.md)

## Run locally

Build the Svelte bundle and the pinned Rust executable from the repository root.

```sh
npm --prefix proofs/i18n-web ci --ignore-scripts
npm --prefix proofs/i18n-web run build
cargo build --locked -p termera-server --features web-proof --bin termera-web-proof
```

Generate a disposable 32-byte token in the shell. Write its SHA-256 digest to a private directory and present the original hexadecimal token to the local sign-in form.

```sh
proof_dir="$(mktemp -d)"
proof_token="$(openssl rand -hex 32)"
printf '%s' "$proof_token" | sha256sum | cut -d ' ' -f 1 > "$proof_dir/token-digest"
chmod 0400 "$proof_dir/token-digest"
TERMERA_WEB_TOKEN_DIGEST_FILE="$proof_dir/token-digest" target/debug/termera-web-proof
```

Open `http://127.0.0.1:8080`. The server defaults to that loopback listener. `TERMERA_WEB_BIND` overrides the socket address. Set `TERMERA_WEB_ORIGIN` to the browser's exact origin, including its nondefault port, when binding to a non-loopback interface or using a reverse proxy. Use HTTPS at the proxy and forward WebSocket upgrades. `TERMERA_WEB_BUNDLE` defaults to `proofs/i18n-web/dist`. The executable serves the same origin as the API.

## Docker

The image runs as UID 65532. The internal listener binds on port 8080, and the following command publishes it only on the host loopback address. Mount the token digest read-only. Session state and content live in memory. Locale preferences live in browser storage and require no container volume.

```sh
docker build --file proofs/web/Dockerfile --tag termera-web-proof .
chmod 0444 "$proof_dir/token-digest"
docker run --detach --name termera-web-proof --read-only \
  --publish 127.0.0.1:8080:8080 \
  --env TERMERA_WEB_ORIGIN=http://127.0.0.1:8080 \
  --env TERMERA_WEB_TOKEN_DIGEST_FILE=/run/termera/token-digest \
  --mount "type=bind,source=$proof_dir/token-digest,target=/run/termera/token-digest,readonly" \
  termera-web-proof
docker inspect --format '{{.State.Health.Status}}' termera-web-proof
docker stop --timeout 8 termera-web-proof
docker rm termera-web-proof
```

The read-only health route checks that the process can accept HTTP requests. SIGTERM closes active streams and waits for owned session workers. Keep bind mounts limited to the digest file. P14 owns production authentication, durable settings, backup and deployment behind a public reverse proxy. When distributing the image, provide the corresponding source and dependency notices under the project's GPLv3 distribution procedure. [License strategy](../../../LICENSE_STRATEGY.md)

## API v1

The HTTP routes accept `Authorization: Bearer <token>`. Both HTTP mutations and WebSocket upgrades use the owner selected by the server from the configured digest. A supplied HTTP Origin must match the configured origin. Upgrades require that origin. The sole health route is public. Failures from application handlers return `{"code":"not_found"}` or another stable v1 error code with the corresponding HTTP status.

| Method | Route | Response |
|---|---|---|
| GET | `/healthz` | 200 and `ok` |
| POST | `/api/v1/auth` | 204 for an accepted token |
| GET | `/api/v1/connections` | Owned profiles with `id`, `name`, `protocol` and `capabilities` |
| GET | `/api/v1/sessions` | Owned session snapshots that can be attached within the current lease |
| POST | `/api/v1/sessions` | 201 and `id`, `connection_id`, `capability`, `state`. The JSON request body contains `connection_id` and `capability`. |
| GET | `/api/v1/sessions/{id}/stream` | WebSocket upgrade for the owned session |
| DELETE | `/api/v1/sessions/{id}` | 204 after shutdown. Unknown or expired IDs return 404. |

Connection IDs and sequences are strings to avoid a browser integer precision limit. The session ID includes a random instance prefix so old IDs cannot name a session after the process restarts. Session states are `created`, `connecting`, `active`, `reconnecting`, `closing`, `closed` and `failed`. A state object carries `name` and an optional `error` with its stable code.

The client offers both `termera.v1` and `termera.auth.<token>` as protocols. The server selects `termera.v1` and only echoes that value in the handshake. Treat the incoming protocol header as credentials when configuring a reverse proxy's logging. HTTP authorization, the token protocol, terminal input and output remain outside audit records. A production audit event should carry a timestamp, request ID, authenticated tenant and user, operation, opaque session identifier and outcome. Events should cover authentication, authorization failures, open, attach, disconnect, expiry and close. [Architecture](../../../ARCHITECTURE.md)

| Direction | Frame | Payload |
|---|---|---|
| Client → server | Binary | 1–4096 input bytes |
| Server → client | Binary | Two-byte big-endian transport generation followed by up to 4096 output bytes |
| Server → client | JSON text | `session.state_changed` with `session_id`, `sequence` and `state` |
| Server → client | JSON text | `terminal.stream_gap` with a decimal string `skipped` |
| Server → client | JSON text | `error` with a stable `code` |

One WebSocket can attach at a time. The 32-session registry and 32-chunk output ring apply to the Web proof. The server caps HTTP JSON at 4 KiB, writes to each socket with a three-second deadline and checks pongs. A session stays attachable for ten seconds after creation or after its socket detaches. The timer survives a view or socket closing and reclaims an abandoned session. On attach the server sends the latest state and subscribes to subsequent output. Clients should reset the UTF-8 decoder on reconnect, generation change or a gap and never resend queued input automatically.

The Svelte workspace uses the existing Fluent catalogs. It resolves the stored local preference first, then the browser language list, then English. A language change does not affect the connection, session or output.

## Verification

```sh
cargo test --locked -p termera-server --features web-proof
cargo clippy --locked -p termera-server --features web-proof --all-targets -- -D warnings
python3 -B tools/check_workspace.py
npm --prefix proofs/i18n-web test
(
  cd proofs/i18n-web
  TERMERA_WEB_E2E_TOKEN="$proof_token" npx playwright test --config playwright.workspace.config.js
)
```

The Cargo tests cover authentication, cross-tenant denial, exclusive attachment, bounded request bodies, and lease reclamation with paused time. The dependency checks verify the native and core layers resolve independently of browser tooling. GitHub Actions builds the image from source, verifies container health, exercises Chromium and sends SIGTERM. [Web proof workflow](../../../../.github/workflows/web-proof.yml)

On 2026-12-03, Rust 1.100.1, Node 24.23.0 and Chromium Headless Shell 159 on Linux passed the three browser integration checks. The browser exercised the real Rust service, sent literal Unicode text, reconnected to the same session, and ended it through the interface. A 390-pixel viewport retained the saved language across a reload. The service exited with code 0 on SIGTERM. Five additional browser checks cover keyboard navigation, error announcements and pseudo-localization at 320 pixels. The eight Node tests cover locale matching, input limits, UTF-8 stream decoding and request cancellation.

GitHub Actions built the image at `f6e7c5e`, checked `/healthz` on a read-only container, passed the Chromium integration checks against the published loopback port, and verified exit code 0 after `docker stop`. The workspace and Web proof dependency checks passed at the same revision. [Hosted Docker and Chromium verification](https://github.com/sagehou/termera/actions/runs/47032411983)

## Dependency review

Axum 0.8.9 and tower-http 0.6.11 are MIT-licensed Tokio project crates. The HTTP and WebSocket layers use the locked Hyper and Tungstenite versions. These dependencies apply only to the optional Web proof. The proof reuses the workspace's Tokio, Serde, SHA-256 and OS RNG versions. The Web build reuses the pinned Svelte and Fluent packages from P10A. The OSV query on 2026-12-03 returned no advisory for the pinned Axum 0.8.9, axum-core 0.5.6, tower-http 0.6.11, Hyper 1.13.0, hyper-util 0.1.21, tokio-tungstenite 0.29.0 or Tungstenite 0.29.0 releases. [Axum](https://crates.io/crates/axum/0.8.9) · [Tower HTTP](https://crates.io/crates/tower-http/0.6.11) · [OSV](https://osv.dev/)
