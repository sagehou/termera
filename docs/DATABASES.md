# Database providers

`termera-databases` is the UI-independent database framework for P16 [#14](https://github.com/sagehou/termera/issues/14). It implements the provider contract, validated connection profiles with owner-scoped credential references, single-statement query execution, checked parameter binding, cancellation and timeouts, bounded result streaming, and SQL adapters for SQLite, PostgreSQL/CockroachDB, and MySQL/MariaDB/TiDB. The workbench UI, schema tree, typed transactions, row editing, and the remaining engines are later increments.

The crate depends on `termera-domain` for request scope and stable errors and on `termera-security` for opaque credential references. It does not depend on Slint, Svelte, or a terminal engine.

## Provider contract

| Type | Responsibility |
|---|---|
| `DatabaseProvider` | Reports an engine and capabilities, then opens a `DatabaseConnection` for one `DatabaseProfile`. |
| `DatabaseConnection` | Executes one statement at a time and owns the engine session, including an open SQL transaction. `close` cancels active work and releases the session. |
| `DatabaseProviders` | Explicit engine-to-provider registry for a workbench build. A duplicate engine is a conflict; an unregistered engine is unsupported. |
| `DatabaseProfile` | Validated routing metadata: identifier, display name, engine, endpoint, database, optional username, optional `SecretRef`, optional TLS root, and access policy. |
| `Query` | One SQL statement with checked positional or named parameters. |
| `QueryControl` | Caller-owned cancellation token kept by the UI or supervising task. |
| `QueryActivity` | Shared cancellation, deadline and abandonment state for a blocking producer and its result stream. |
| `RowSet` | Column metadata and a bounded `RowStream`; callers read pages until `None`. |

Every call receives `RequestContext` (owner, monotonic deadline, cancellation predicate). `execute` also receives a `QueryControl` so an in-flight query can be cancelled after the call has returned a stream. A connection binds to the owner from its successful `connect` call; a query from another owner returns `not_found`.

The provider registry is explicit rather than automatic. A build only exposes adapters it links, and the workbench can show the engines returned by `DatabaseProviders::engines`.

`PostgresProvider::new` reports PostgreSQL; `PostgresProvider::cockroach` reports CockroachDB; `PostgresProvider::for_engine` refuses other engines. `MysqlProvider::new`, `::mariadb`, `::tidb`, and `::for_engine` do the same for the MySQL family. Several provider instances can be registered together because each reports a distinct engine.

## Connection profiles and credentials

A profile stores only routing metadata and an opaque credential reference. It never stores a password, token, or key.

- SQLite profiles use an absolute file path or the literal `:memory:`. They have no database name, username, or credential. A read-only SQLite profile cannot create a file, and a read-only in-memory profile is refused at connect because it would contain no data.
- Network profiles use a validated bare host and non-zero port, a required database name, an optional username, and an optional `SecretRef`. TLS defaults to `DatabaseTls::Required`; `Disabled` is an explicit choice and is never a fallback from a failed handshake.
- `with_tls_root` adds an absolute PEM or DER certificate authority to a network profile that requires TLS. It is profile metadata only. A relative path or a root on a `Disabled` profile is refused at profile validation; the adapter reads the file at connect and reports a connection error when it is missing, unreadable, or malformed.
- `resolve_credential` reads the referenced secret through the owner-scoped `termera-security::SecretStore`. `SecretStore::read` is blocking, so callers run it on an application-owned blocking worker. The provider receives the resolved `SecretBytes` only for the connection attempt and must not retain it.
- Debug output for profiles shows the reference and TLS root path, not secret bytes. Debug output for `Query`, `Parameters`, `Value`, `Row`, `RowPage`, `RowSet`, `RowStream`, and adapter parameters never includes SQL text, parameter contents, or row contents.

## Capability matrix

| Engine | State | Notes |
|---|---|---|
| SQLite | in-progress | Provider, connection, positional and named parameter binding, streaming, cancellation, transactions through SQL, `RETURNING`, read-only mode. Schema navigation, typed transactions and row editing are pending. |
| PostgreSQL | in-progress | Provider, connection, positional parameter binding, prepared statements, streaming, cancellation, transactions through SQL, `RETURNING`, read-only session mode, TLS with public roots or a profile CA. Schema navigation, typed transactions and row editing are pending. |
| CockroachDB | in-progress | Uses the PostgreSQL adapter and pgwire path. Compatibility is defined by the scalar type and SQL boundaries below; `NUMERIC` results and arrays are not decoded yet. |
| MySQL | in-progress | Provider, connection, positional parameter binding, text/prepared execution, streaming, cancellation through a second `KILL QUERY` session, transactions through SQL, read-only session mode, TLS with public roots or a profile CA. Schema navigation, typed transactions and row editing are pending. |
| MariaDB | in-progress | Same adapter as MySQL. The provider does not advertise `ROW_RETURNING` because the guarantee does not hold across MySQL, MariaDB releases and TiDB. |
| TiDB | in-progress | MySQL wire protocol; the hosted suite covers connect, queries, parameters, streaming, transactions, read-only mode and cancellation against a standalone TiDB server. |

Advertised `DatabaseCapabilities` flags mean the provider implements a usable behavior, not merely that the engine theoretically supports it:

| Flag | SQLite | PostgreSQL / CockroachDB | MySQL / MariaDB / TiDB |
|---|:---:|:---:|:---:|
| `POSITIONAL_PARAMETERS` | yes | yes (`$1`, `$2`, ...) | yes (`?`) |
| `NAMED_PARAMETERS` | yes | no | no |
| `STREAMING_RESULTS` | yes | yes | yes |
| `QUERY_CANCELLATION` | yes | yes | yes |
| `TRANSACTIONS` | yes | yes | yes |
| `ROW_RETURNING` | yes | yes | no |
| `READ_ONLY_MODE` | yes | yes | yes |
| `SCHEMA_NAVIGATION` | no | no | no |

The PostgreSQL and MySQL-family read-only connections remove `TRANSACTIONS` and `ROW_RETURNING` from their advertised capabilities because their statement policy rejects transaction control and data-changing returning statements. `READ_ONLY_MODE` remains set. SQLite keeps its existing capability flags and enforces read-only profiles with `PRAGMA query_only` plus `sqlite3_stmt_readonly`.

## Shared statement rules

All adapters accept exactly one statement. The network adapters use a conservative lexical scanner before dispatch:

- Multi-statement text returns `unsupported`; the SQL driver is never asked to execute a script.
- MySQL executable comments (`/*! ... */`) return `unsupported` because they can hide additional statements. Ordinary block comments are skipped.
- Strings, quoted identifiers, PostgreSQL dollar quotes, and comments are skipped while looking for a top-level semicolon.
- Network adapters accept only positional parameters. A `Parameters::Named` set returns `unsupported` because rewriting bare names into `$n` or `?` correctly is dialect- and context-sensitive.
- Network read-only profiles additionally allow only `SELECT`, `SHOW`, `DESCRIBE`, `DESC`, `EXPLAIN`, `VALUES`, `TABLE`, and `WITH`. Other statements return `permission_denied` before reaching the engine; the engine's read-only session mode is the second boundary. Explicit transaction control is rejected on a network read-only connection; SQLite continues to let its parser decide statement read-only status.

The scanner is a contract guard, not a SQL parser. It intentionally refuses constructs it cannot prove safe rather than attempting a rewrite. A network cancellation is treated as a short driver operation: before the next statement starts, the connection waits for outstanding cancel work to settle. A late cancel request therefore cannot interrupt a newly started statement.

## PostgreSQL and CockroachDB behavior

`PostgresProvider` opens one `postgres::Client` per profile. Queries are serialized behind one permit, so an open transaction, session setting, temporary table, or prepared statement cache persists across statements. A second query attempted while one is active returns `resource_exhausted`.

### SQL and results

- Positional placeholders use PostgreSQL syntax (`$1`, `$2`, ...). The adapter prepares the statement, verifies the declared parameter count, and binds the typed values. A count or type mismatch returns `invalid_input` before execution.
- Row-producing statements use the streaming row iterator. A statement with no result columns uses `execute` and reports affected rows; PostgreSQL has no last-insert rowid, so `last_insert_rowid` is `None`.
- Utility statements that do not return rows (`BEGIN`, `COMMIT`, `ROLLBACK`, `SET`, DDL, `VACUUM`, `ANALYZE`, and the other keywords in the implementation) use the simple batch path. This keeps transaction control and session setup independent of prepared-statement restrictions. `SELECT`, `VALUES`, `TABLE`, `EXPLAIN`, `SHOW`, `WITH`, and `INSERT/UPDATE/DELETE ... RETURNING` use the prepared streaming path.
- Multi-statement text is rejected before preparation. `COPY`, cursors, and other statements that need a dedicated protocol are not part of this increment and surface as `unsupported` or a driver error.

Scalar result decoding:

| PostgreSQL type | `Value` |
|---|---|
| `BOOL` | `Bool` |
| `INT2`, `INT4`, `INT8`, `OID` | `Integer` |
| `FLOAT4`, `FLOAT8` | `Real` |
| `BYTEA` | `Bytes` |
| `TEXT`, `VARCHAR`, `BPCHAR`, `NAME`, `UNKNOWN`, `citext` | `Text` |
| `UUID` | `Text` in canonical form |
| `JSON`, `JSONB` | `Text` containing compact JSON |
| `DATE`, `TIME`, `TIMESTAMP` | `Text` in ISO-like form |
| `TIMESTAMPTZ` | `Text` in RFC 3339 form |
| `INET` | `Text` |

`NUMERIC`, arrays, ranges, multiranges, composite types, geometric types, `INTERVAL`, `TIMETZ`, `BIT`, and `VARBIT` return `unsupported` when a result contains them. `NUMERIC` and temporal values can still be sent as text parameters when the prepared statement infers that type; result decoding is the remaining boundary. CockroachDB exposes the same boundaries through its PostgreSQL wire types.

### Transactions and read-only profiles

`BEGIN`, `COMMIT`, and `ROLLBACK` execute on the same session and keep transaction state. A read-only profile sets `default_transaction_read_only = on` before the connection is returned; the statement allowlist also rejects changes to session or transaction state. Read-only mode is an accident-prevention and least-privilege boundary, not a sandbox against a database operator who can call functions such as `set_config`.

### Cancellation and timeouts

The adapter keeps a `CancelToken` for the session. When the caller cancels, drops the stream, or reaches the request deadline, a short-lived worker sends a PostgreSQL cancel request. The request is retried while the connection reports an active query, which closes the race between a cancel arriving just before the statement starts and one arriving during execution. A 20 ms poll checks `QueryControl`, the request predicate, and the deadline.

A server-side cancellation maps SQLSTATE `57014` to `cancelled` (or `deadline_exceeded` when the local deadline is the cause). A cancel request that cannot connect does not change the caller's stable error; the stream still reports the local cancellation or deadline.

### Error mapping

| PostgreSQL condition | Domain error |
|---|---|
| Invalid parameter count or type, syntax error, data exception | `invalid_input` |
| Authentication failure (`28*`) | `authentication_failed` |
| Insufficient privilege, read-only transaction | `permission_denied` |
| Constraint, unique, foreign-key, serialization or deadlock failure | `conflict` |
| Missing relation, database or schema | `not_found` |
| Connection, server shutdown or closed connection | `unavailable` |
| Too many connections, resource or configuration limit | `resource_exhausted` |
| Query cancelled | `cancelled` |
| Unsupported SQL feature, multi-statement script, unsupported result type | `unsupported` |
| Deadline exceeded | `deadline_exceeded` |

## MySQL, MariaDB and TiDB behavior

`MysqlProvider` opens one primary session and one administrative session per profile. The primary session is serialized behind one permit, so transactions and session state persist. The second session exists only to issue `KILL QUERY` for the primary connection and is not exposed to callers. A profile therefore consumes two server connections and the account must be allowed to kill its own query, which MySQL, MariaDB and TiDB permit for the owning account.

### SQL and results

- Positional placeholders use `?`. Statements without parameters use the text protocol; statements with parameters use a prepared statement. Every declared value is bound, never interpolated.
- Row-producing statements stream rows in bounded pages. A statement with no result columns reports `affected_rows` and, when the server supplies it, `last_insert_id` converted to the framework's `i64` if it fits.
- `ROW_RETURNING` is not advertised. MariaDB servers that return rows for `INSERT ... RETURNING` still deliver them through the same generic row path, but the workbench must not present returning as a portable capability.
- Decimal values are delivered as `Text` so no precision is lost. Unsigned integers above `i64::MAX` are also delivered as `Text`.
- Text and binary strings are distinguished with the protocol binary flag and character set. `BLOB` with a text character set is text; binary blobs, `BIT`, `GEOMETRY`, and `VECTOR` are bytes; JSON, ENUM, SET, and decimal values are text when valid UTF-8.
- `DATE`, `TIME`, `DATETIME`, `TIMESTAMP`, and `YEAR` are delivered as formatted `Text`. A zero time component is omitted for a date.

### Transactions and read-only profiles

`BEGIN`, `COMMIT`, and `ROLLBACK` execute on the primary session. A read-only profile runs `SET SESSION TRANSACTION READ ONLY`, with `SET SESSION tx_read_only = 1` as the compatibility fallback for older servers. The statement allowlist rejects session changes, transaction control, and writes before dispatch. The server-side session mode remains the data boundary; the read-only profile is not a sandbox for stored routines or server-side file operations.

### Cancellation and timeouts

The adapter asks the primary session for `CONNECTION_ID()` and the administrative session issues `KILL QUERY <id>` when the caller cancels, drops the stream, or reaches the deadline. Querying the id preserves TiDB's 64-bit identifiers rather than truncating the 32-bit protocol handshake field. A dedicated canceller thread sends the kill and retries for up to one second while the primary query is marked active; this covers the race before the statement starts and avoids blocking the runtime on network I/O. The canceller is shut down when the connection closes. A cancelled server query maps MySQL error `1317` (or MariaDB `1927`) to `cancelled`, and `3024`/`1969` to `deadline_exceeded` with the local activity check taking precedence.

### Error mapping

| MySQL-family condition | Domain error |
|---|---|
| Access denied for a bad password or locked account | `authentication_failed` |
| Database/table/column privilege denial, read-only server or transaction | `permission_denied` |
| Duplicate key, foreign key, check, deadlock or lock wait timeout | `conflict` |
| Unknown database, table or view | `not_found` |
| Syntax error, unknown column, invalid JSON, data conversion | `invalid_input` |
| Too many connections, packet too large, disk/record/memory limits | `resource_exhausted` |
| Connection lost, server shutdown, host blocked | `unavailable` |
| Query interrupted or connection killed | `cancelled` |
| Query timeout | `deadline_exceeded` |
| Unsupported prepared statement or unsupported SQL feature | `unsupported` |

TiDB's common transaction and availability codes (`9004`, `9001`, `9002`, `9005`, `8027`) are mapped to `conflict` or `unavailable`.

### TLS and authentication boundaries

- TLS uses rustls with the public webpki roots plus the optional profile CA. The TLS `Disabled` setting performs no fallback attempt. The adapter requests TLS whenever the profile requires it and fails the connection if the server does not negotiate it.
- MySQL `mysql_native_password` and `caching_sha2_password` are supported by the driver. MariaDB `ed25519` and exotic authentication plugins are not enabled in this increment and surface as `unsupported` or an authentication failure.
- Client-certificate authentication is not exposed by the profile model yet. A server that requires a client certificate is outside the current boundary.
- PostgreSQL TLS follows the same public-roots-plus-profile-CA rule. PostgreSQL client certificates and `sslmode=verify-full` custom policies are later profile work.
- The MySQL driver retains the connection options, including the password, for the lifetime of the session and its administrative connection. The adapter does not copy the secret into Debug output or logs; the runtime copy is a documented driver boundary.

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

The network producers decode rows on the blocking worker and send only bounded pages. A page is sent when the row or byte budget is reached or the statement ends. The final page carries `done`; a caller can stop at any page and drop the stream. The final page is delivered only after the blocking producer has released the connection slot, so a caller can issue the next statement immediately after the stream ends. A dropped stream abandons the query and triggers the driver cancellation path.

## Security boundaries

SQL text is supplied by the database operator and is executed as requested. The adapters are not SQL sandboxes. Read-only profiles and engine permissions are the write boundary; the local filesystem permission of a SQLite path is the file boundary. MySQL `SELECT ... INTO OUTFILE`, server-side routines, and PostgreSQL functions that write through the engine remain governed by the database account's privileges and the server configuration, not by the profile flag alone.

Do not log SQL, parameter values, row values, or credentials. The Debug implementations in this crate redact those payloads, and errors carry only stable domain codes. Network secrets are resolved only for the owner and released after authentication except where the selected driver retains its own connection options. TLS roots are metadata; the file is read at connect and is not copied into the profile.

## Verification

The database workflow runs formatting, workspace-boundary checks, Clippy and the SQLite suite on every change. It also starts each network engine in a separate hosted job and runs the matching `network` suite with `--ignored`.

```sh
cargo fmt --all -- --check
cargo clippy --locked -p termera-databases --all-targets -- -D warnings
cargo test --locked -p termera-databases -- --test-threads=1
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

Network suites are explicit because they need a running server:

```sh
TERMERA_TEST_POSTGRES_HOST=127.0.0.1 \
TERMERA_TEST_POSTGRES_PORT=5432 \
TERMERA_TEST_POSTGRES_DATABASE=termera \
TERMERA_TEST_POSTGRES_USER=termera \
TERMERA_TEST_POSTGRES_PASSWORD=termera \
cargo test --locked -p termera-databases --test network -- --ignored --test-threads=1 postgres_suite
```

The same environment convention applies to `TERMERA_TEST_COCKROACH_*`, `TERMERA_TEST_MYSQL_*`, `TERMERA_TEST_MARIADB_*`, and `TERMERA_TEST_TIDB_*`. `TLS_ROOT` is optional and points at the profile CA.

| Acceptance area | Tests |
|---|---|
| Parameter binding | `parameters_enforce_names_counts_and_byte_budgets`, `binds_positional_named_and_missing_parameters`, `sqlite_executes_parameterized_statements_end_to_end`, `sqlite_rejects_cross_owner_and_invalid_bindings`, `parameter_round_trip` in the network suite |
| Cancellation and timeouts | `sqlite_cancels_running_statements_and_recovers`, `sqlite_honors_request_cancellation_and_deadlines`, `sqlite_cancels_streaming_results_and_rejects_concurrent_queries`, `streams_deliver_pages_and_observe_cancellation_and_deadlines`, `cancellation` and `deadline` in the network suite |
| Bounded result streaming | `rows_and_pages_enforce_bounded_budgets`, `sqlite_streams_large_results_in_bounded_pages`, `bounded_streaming` in the network suite |
| SQLite end-to-end | `sqlite_executes_parameterized_statements_end_to_end`, `sqlite_keeps_transaction_state_on_one_connection`, `sqlite_file_lifecycle_read_only_and_reopen` |
| Network end-to-end | `create_items`, `parameter_round_trip`, `metadata_and_errors`, `transactions`, `read_only`, `ownership_and_close`, `tls_root_validation` in the network suite |
| Ownership and lifecycle | `sqlite_rejects_cross_owner_and_invalid_bindings`, `sqlite_file_lifecycle_read_only_and_reopen`, `dropping_a_stream_abandons_the_query`, `ownership_and_close` in the network suite |
| Read-only policy | `access_policy_rejects_implicit_creation_and_read_only_creation`, `ensure_read_only` scanner tests, `read_only` in the network suite |

The hosted matrix is:

| Job | Engine and fixture |
|---|---|
| `sqlite` | Bundled SQLite; unit and integration suite. |
| `postgres` | `postgres:17` service; PG wire, TLS-disabled local fixture, full network suite. |
| `cockroach` | `cockroachdb/cockroach:v24.3.0` insecure single node; full network suite. |
| `mysql` | `mysql:8.4` service; full network suite. |
| `mariadb` | `mariadb:11.4` service; full network suite. |
| `tidb` | `pingcap/tidb:v8.5.0` standalone unistore; full network suite. |

A hosted result is the acceptance evidence for an engine. The draft PR must show the matching hosted job before merge; a local run without a server proves only compilation and the SQLite path.

## Dependency and license review

The network adapters add reviewed crates; all are compatible with GPL-3.0-only distribution:

| Crate | Locked release | License | Role |
|---|---|---|---|
| `postgres` | 0.19.15 | MIT / Apache-2.0 | PostgreSQL sync client |
| `tokio-postgres` | 0.7.19 | MIT / Apache-2.0 | Wire protocol used by `postgres` |
| `tokio-postgres-rustls` | 0.14.0 | MIT | rustls TLS connector |
| `mysql` | 28.0.4 | MIT | MySQL-family sync client |
| `mysql_common` | 0.37.3 | MIT / Apache-2.0 | MySQL protocol types |
| `rustls` | 0.23.x | Apache-2.0 / MIT / ISC | TLS implementation |
| `rustls-pemfile` | 2.2.0 | Apache-2.0 / MIT / ISC | Profile CA PEM parsing |
| `webpki-roots` | 1.0.x | MPL-2.0 | Public root store; already used by protocol adapters |
| `chrono` | 0.4.x | MIT / Apache-2.0 | PostgreSQL temporal decoding |
| `uuid` | 1.29.x | Apache-2.0 / MIT | PostgreSQL UUID decoding |
| `serde_json` | 1.0.x | MIT / Apache-2.0 | PostgreSQL JSON decoding |
| `bytes` | 1.12.x | MIT | PostgreSQL parameter buffers |

`webpki-roots` remains the public trust bundle used elsewhere in the workspace; the MPL-2.0 notice obligations are already tracked by the P02 dependency review. No system C library is added: MySQL uses the pure-Rust flate2 backend, and both drivers use rustls rather than OpenSSL or native-tls.

## Compatibility boundaries

| Area | Boundary |
|---|---|
| PostgreSQL | 12+ wire protocol; scalar mapping above. `COPY`, cursors, large objects, custom types and arrays need later adapters. |
| CockroachDB | PostgreSQL wire path; scalar types above. `NUMERIC`, arrays, ranges, and Cockroach-specific types are not decoded yet. |
| MySQL | 5.7/8.0 wire protocol; `mysql_native_password` and `caching_sha2_password`; TLS required by default. |
| MariaDB | MySQL wire protocol; `ed25519` and client certificates are not enabled. `SET SESSION TRANSACTION READ ONLY` falls back to `tx_read_only`. |
| TiDB | MySQL wire protocol; standalone unistore fixture in CI; TiDB-specific error codes are mapped where they reach the driver. |
| TLS | Public roots plus one optional profile CA. No custom cipher policy, SNI override, or client certificate yet. |
| Types | Network results are scalar; complex types return `unsupported` rather than being silently stringified. |
| Parameters | Network adapters are positional only. |
| SQL | One statement per `Query`; MySQL executable comments are rejected. |

## Next increments

1. Route saved database profiles and `Capability::Database` through the shared application boundary.
2. Add schema navigation and the native result grid with virtualized pages.
3. Add safe row editing with transactions and optimistic concurrency where the engine supports it.
4. Add custom CA and client-certificate profile fields, then positive TLS fixtures for every network engine.
5. Add the remaining engines (`Oracle`, `SQL Server`, `ClickHouse`, `DM`, `GBase 8s`, `rqlite`, Redis, MongoDB, Elasticsearch) with their own capability matrices and fixtures.
6. Add query history, import/export, and typed transaction APIs.
