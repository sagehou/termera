# Session runtime

`SessionManager` implements the shared `SessionProvider` port with an application-owned Tokio handle and a connector. Opening through `Application` commits a created session. The session then owns its transport and retry budget. The owner from the request scopes snapshots, subscriptions, input and close. [P08 / #6](https://github.com/sagehou/termera/issues/6) · [Shared service contract](CORE_API.md)

## Lifecycle

- The state machine starts at created and enters connecting. A working transport publishes active. Recoverable I/O failures enter reconnecting while retry capacity is available. Exhausted attempts and permanent errors publish failed with a stable error code.
- Connection attempts default to ten seconds. Writes and flushes default to five seconds. Idle reads wait for bytes and are cancellable. The default lifetime budget permits three retries with a one-second delay.
- A retry before the first transport uses `ConnectMode::Start`. After an active transport drops, the connector must resume the same logical interaction or return `unsupported`. Starting a fresh interaction creates a new session ID. Each open transport has its own input queue. Queued input and writes with ambiguous delivery are discarded on disconnect.
- Closing cancels a connection attempt, active I/O or retry delay, drops transport resources, publishes closing and closed, and waits for worker shutdown. Manager shutdown prevents further starts, cancels all workers, and waits for all of them. The runtime handle is owned by the caller and stays active through shutdown.
- A subscriber can leave without changing the session lifetime. Its replacement sees the latest state and subscribes to subsequent output. State events coalesce to the latest with an increasing per-session sequence.

Connector futures must yield while waiting for I/O. Dropping a pending connection or live transport releases that attempt's resources. The request deadline governs admission to the runtime. After admission, the session policy and explicit close govern the session. Session IDs are scoped to the manager instance. A server deployment must distinguish instances before accepting an old session ID.

A [tool call](AI.md#mcp) targeting a live session has its own cancellation scope. Dropping a suspended call must release its per-call resources. Keep the underlying session alive until its owner ends it or the runtime shuts down. Verify cancellation using server-side teardown and a subsequent request on the same connection.

## Resource budgets

| Resource | Bound and pressure behavior |
|---|---|
| Session registry | 32 entries. When full, the manager reclaims completed entries before admitting another session. |
| Input | 16 queued chunks of up to 4 KiB per transport and one in-flight write. A full queue returns `resource_exhausted` before copying the new input. |
| Output | 32 shared chunks of up to 4 KiB per session and a 4 KiB read buffer. Bytes with no subscribers are discarded. Slow subscribers receive `Lagged(count)` before reading the next retained chunk. |
| State | One latest event per retained session. Skipped transitions can be detected by the sequence. |
| Logs, mirrors and caches | The runtime retains zero payload bytes for logs, mirrors or caches. Terminal capture and replay consume explicit budgets in the owning feature. |

Output includes a transport generation. Consumers handle a generation change or lag as a stream discontinuity and resynchronize their terminal state. Input success acknowledges queuing. A disconnect can interrupt delivery. Subscriber-owned copies and provider allocations have their own limits. Metrics expose bytes and chunks, output high-water depth, subscriber lag, unattended output, input queue rejections and reconnect attempts. Payloads stay out of metrics.

## Verification

```sh
cargo test --locked -p termera-session
cargo test --locked -p termera-test-fixtures --test managed_session
```

Tests exercise cancellation before and during connect, reconnect delay cancellation, retry exhaustion, write timeouts, resume without stale input, and a provider declining resumption. A loopback TCP peer observes EOF after manager shutdown. Dropping the first subscriber leaves the same transport active for a later subscription. A buffered transport that always has data ready yields so that close can cancel its worker. The soak writes 64 MiB past a stalled subscriber and checks that the output ring peaks at 32 chunks and reports lag. The registry test opens all 32 slots, reclaims a closed slot, and verifies IDs are never reused within the manager. Native and Web clients can create managed sessions through the shared service.

The runtime pins Tokio 1.54.1 and tokio-util 0.7.20. Only the session crate and managed-session test consume these dependencies. The loopback fixture uses Tokio network APIs. The dependency check keeps the domain and application free of runtime and UI libraries. [Tokio](https://crates.io/crates/tokio/1.54.1) · [tokio-util](https://crates.io/crates/tokio-util/0.7.20) · [P02 dependency review](https://github.com/sagehou/termera/pull/28)
