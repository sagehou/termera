# Database providers

`termera-databases` is the UI-independent database framework for P16 [#14](https://github.com/sagehou/termera/issues/14). This increment implements the provider contract, validated connection profiles with owner-scoped credential references, single-statement query execution, parameter binding, cancellation and timeouts, bounded result streaming, and the first SQLite end-to-end adapter. The workbench UI, schema tree, typed transactions, row editing and network drivers are later increments.

The crate depends on `termera-domain` for request scope and stable errors and on `termera-security` for opaque credential references. It does not depend on Slint, Svelte, or a terminal engine.

## Provider contract

| Type | Responsibility |
|---|---|
| `DatabaseProvider` | Reports an engine and capabilities, then opens a `DatabaseConnection` for one `DatabaseProfile`. |
| `DatabaseConnection` | Executes one statement at a time and owns the engine session, including an open SQL transaction. `close` cancels active work and releases the session. |
| `DatabaseProviders` | Explicit engine-to-provider registry for a workbench build. A duplicate engine is a conflict; an unregistered engine is unsupported. |
| `DatabaseProfile` | Validated routing metadata: identifier, display name, engine, endpoint, database, optional username, optional `SecretRef`, and access policy. |
| `Query` | One SQL statement with checked positional or named parameters. |
| `QueryControl` | Caller-owned cancellation token kept by the UI or supervising task. |
| `QueryActivity` | Shared cancellation, deadline and abandonment state for a blocking producer and its result stream. |
| `RowSet` | Column metadata and a bounded `RowStream`; callers read pages until `None`. |

Every call receives `RequestContext` (owner, monotonic deadline, cancellation predicate). `execute` also receives a `QueryControl` so an in-flight query can be cancelled after the call has returned a stream. A connection binds to the owner from its successful `connect` call; a query from another owner returns `not_found`.

The provider registry is explicit rather than automatic. A build only exposes adapters it links, and the workbench can show the engines returned by `DatabaseProviders::engines`.

## Connection profiles and credentials

A profile stores only routing metadata and an opaque credential reference. It never stores a password, token, or key.

- SQLite profiles use an absolute file path or the literal `:memory:`. They have no database name, username, or credential. A read-only SQLite profile cannot create a file, and a read-only in-memory profile is refused at connect because it would contain no data.
- Network profiles use a validated bare host and non-zero port, a required database name, an optional username, and an optional `SecretRef`. TLS defaults to `DatabaseTls::Required`; `Disabled` is an explicit choice and is never a fallback from a failed handshake.
- `resolve_credential` reads the referenced secret through the owner-scoped `termera-security::SecretStore`. `SecretStore::read` is blocking, so callers run it on an application-owned blocking worker. The provider receives the resolved `SecretBytes` only for the connection attempt and must not retain it.
- Debug output for profiles shows the reference, not secret bytes. Debug output for `Query`, `Parameters`, `Value`, `Row`, `RowPage`, `RowSet` and `RowStream` never includes SQL text, parameter contents, or row contents.

## Capability matrix

| Engine | State | Notes |
|---|---|---|
| SQLite | in-progress | Provider, connection, parameter binding, streaming, cancellation, transactions through SQL, `RETURNING`, read-only mode. Schema navigation, typed transactions and row editing are pending. |
| PostgreSQL / CockroachDB | planned | Network profile model is defined; no adapter yet. |
| MySQL / MariaDB / TiDB | planned | Network profile model is defined; no adapter yet. |
| Oracle, SQL Server, ClickHouse, DM, GBase 8s | planned | Validation and provider selection are separate work. |
| Redis, MongoDB, Elasticsearch | planned | Non-SQL engines use the same profile/credential and lifecycle contracts where applicable. |
| rqlite | planned | Planned as a SQL provider over its HTTP API. |

Advertised `DatabaseCapabilities` flags mean the provider implements a usable behavior, not merely that the engine theoretically supports it:

| Flag | SQLite | Meaning |
|---|:---:|---|
| `POSITIONAL_PARAMETERS` | yes | `?` and `?NNN` placeholders are bound, never interpolated. |
| `NAMED_PARAMETERS` | yes | Bare names map to SQLite `:name` placeholders. |
| `STREAMING_RESULTS` | yes | Rows arrive in bounded pages. |
| `QUERY_CANCELLATION` | yes | `QueryControl`, request cancellation and deadlines interrupt the statement. |
| `TRANSACTIONS` | yes | `BEGIN`/`COMMIT`/`ROLLBACK` execute on the same connection and keep session state. A typed transaction API is pending. |
| `ROW_RETURNING` | yes | `INSERT ... RETURNING` is delivered as a row stream. |
| `READ_ONLY_MODE` | yes | Non-read statements are rejected and `PRAGMA query_only` is set. |
| `SCHEMA_NAVIGATION` | no | Reserved for the schema tree increment. |

## SQLite behavior

`SqliteProvider` opens one SQLite connection per profile. The connection is serialized behind one permit, so an SQL transaction, temporary table, `PRAGMA`, or `:memory:` database persists across statements. A second query attempted while one is active returns `resource_exhausted` rather than queuing or sharing the statement cursor.

Opening applies `foreign_keys = ON`, `trusted_schema = OFF`, and `query_only = ON` for read-only profiles. The busy timeout is 100 ms or the remaining request deadline, whichever is shorter. Read-only mode is additionally enforced per statement with `sqlite3_stmt_readonly`; a statement that turns `query_only` off cannot then write, because the next write is rejected before execution.

The adapter prepares exactly one statement. A multi-statement script returns `unsupported`; send each statement separately. Positional parameters use `?` or `?NNN`. Named parameters use bare names and map to SQLite `:name` placeholders; `@name` and `$name` are not accepted by this adapter. Every declared parameter must be bound, and extra parameters are rejected.

Cancellation uses `sqlite3_interrupt` through the connection's interrupt handle. The request deadline and cancellation predicate are checked before dispatch and at a 20 ms cadence while a statement or stream is active. Cancelling a stream, dropping it, or closing the connection abandons the query activity and interrupts SQLite. A cancelled statement can take a short time to unwind; the connection reports `resource_exhausted` until its blocking worker has released the one query slot. Drain or drop a result stream before calling `close`; `close` waits for the active producer to release the slot.

Error mapping:

| SQLite condition | Domain error |
|---|---|
| Invalid or missing parameter, syntax error, type mismatch | `invalid_input` |
| Permission, authorization or read-only failure | `permission_denied` |
| Constraint violation | `conflict` |
| Busy, locked, cannot open, I/O or corrupt database | `unavailable` |
| Full disk, oversized value, out of memory | `resource_exhausted` |
| Interrupt caused by cancellation or deadline | `cancelled` or `deadline_exceeded` |
| Multiple statements, unsupported engine | `unsupported` |
| Missing file with create-if-missing disabled | `not_found` |

## Result bounds

| Resource | Bound and behavior |
|---|---|
| SQL text | 1 MiB; empty, comment-only and NUL-containing text is rejected. |
| Parameters | 1024 values; 1 MiB per value; 8 MiB total. |
| Result columns | 256 per statement; a column name or declared type is at most 256 bytes. |
| Cell | 1 MiB. A larger cell makes the stream report `resource_exhausted`; it is never truncated silently. |
| Row | 4 MiB including per-value overhead. |
| Page | 256 rows and 1 MiB; one row may exceed 1 MiB, up to the row limit. |
| In-flight pages | A four-page channel per query. A slow consumer receives backpressure; memory stays bounded. |
| Cancellation poll | 20 ms while a statement executes or a page waits. |

SQLite TEXT that is not valid UTF-8 is delivered as `Bytes` instead of failing the stream. The producer batches rows on the blocking thread. A page is sent only when the row or byte budget is reached or the statement ends. The final page carries `done`; a caller can stop at any page and drop the stream. The final page is delivered only after the blocking producer has released the connection slot, so a caller can issue the next statement immediately after the stream ends.

## Security boundaries

SQL text is supplied by the database operator and is executed as requested. The adapter is not a SQL sandbox. Read-only profiles and engine permissions are the write boundary; the local filesystem permission of the selected path is the file boundary.

Do not log SQL, parameter values, row values, or credentials. The Debug implementations in this crate redact those payloads, and errors carry only stable domain codes. A future network provider must use TLS by default, resolve secrets only for the owner, and release them after authentication.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --locked -p termera-databases --all-targets -- -D warnings
cargo test --locked -p termera-databases -- --test-threads=1
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

| Acceptance area | Tests |
|---|---|
| Parameter binding | `parameters_enforce_names_counts_and_byte_budgets`, `binds_positional_named_and_missing_parameters`, `sqlite_executes_parameterized_statements_end_to_end`, `sqlite_rejects_cross_owner_and_invalid_bindings` |
| Cancellation and timeouts | `sqlite_cancels_running_statements_and_recovers`, `sqlite_honors_request_cancellation_and_deadlines`, `sqlite_cancels_streaming_results_and_rejects_concurrent_queries`, `streams_deliver_pages_and_observe_cancellation_and_deadlines` |
| Bounded result streaming | `rows_and_pages_enforce_bounded_budgets`, `sqlite_streams_large_results_in_bounded_pages` |
| SQLite end-to-end | `sqlite_executes_parameterized_statements_end_to_end`, `sqlite_keeps_transaction_state_on_one_connection`, `sqlite_file_lifecycle_read_only_and_reopen` |
| Ownership and lifecycle | `sqlite_rejects_cross_owner_and_invalid_bindings`, `sqlite_file_lifecycle_read_only_and_reopen`, `dropping_a_stream_abandons_the_query` |

The hosted [Database providers workflow](../.github/workflows/databases.yml) runs the parameter, cancellation and bounded-result filters separately, then the full crate suite with one test thread. The normal workspace CI also runs `cargo test --workspace`.

The SQLite adapter uses the workspace's existing `rusqlite` 0.43.0 release with the bundled SQLite library and the `column_decltype` feature, the existing Tokio release, and the existing `termera-security` crate. It introduces no new external package.

## Next increments

1. Route saved database profiles and `Capability::Database` through the shared application boundary.
2. Add schema navigation and the native result grid with virtualized pages.
3. Add safe row editing with transactions and optimistic concurrency where the engine supports it.
4. Add query history, import/export and the network drivers, each with its own capability matrix and integration fixture.