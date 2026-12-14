# Database providers

`termera-databases` is the UI-independent database framework for P16 [#14](https://github.com/sagehou/termera/issues/14). It implements the provider contract, validated connection profiles with owner-scoped credential references, single-statement query execution, checked parameter binding, cancellation and timeouts, bounded result streaming, SQL adapters for SQLite, PostgreSQL/CockroachDB, MySQL/MariaDB/TiDB and rqlite, native-command adapters for Redis, MongoDB and Elasticsearch, and the workbench services described below. The native and Web workbench views, application routing, and the remaining reference engines are later increments.

The crate depends on `termera-domain` for request scope and stable errors and on `termera-security` for opaque credential references. It does not depend on Slint, Svelte, or a terminal engine.

## Provider contract

| Type | Responsibility |
|---|---|
| `DatabaseProvider` | Reports an engine and capabilities, then opens a `DatabaseConnection` for one `DatabaseProfile`. |
| `DatabaseConnection` | Executes one SQL statement or native command at a time and owns the engine session, including an open SQL transaction where supported. `close` cancels active work and releases the session. |
| `DatabaseProviders` | Explicit engine-to-provider registry for a workbench build. A duplicate engine is a conflict; an unregistered engine is unsupported. |
| `DatabaseProfile` | Validated routing metadata: identifier, display name, engine, endpoint, database, optional username, optional `SecretRef`, optional TLS root, and access policy. |
| `Query` | One SQL statement with checked positional or named parameters. |
| `QueryControl` | Caller-owned cancellation token kept by the UI or supervising task. |
| `QueryActivity` | Shared cancellation, deadline and abandonment state for a blocking producer and its result stream. |
| `RowSet` | Column metadata and a bounded `RowStream`; callers read pages until `None`. |

Every call receives `RequestContext` (owner, monotonic deadline, cancellation predicate). `execute` also receives a `QueryControl` so an in-flight query can be cancelled after the call has returned a stream. A connection binds to the owner from its successful `connect` call; a query from another owner returns `not_found`.

The provider registry is explicit rather than automatic. A build only exposes adapters it links, and the workbench can show the engines returned by `DatabaseProviders::engines`.

`PostgresProvider::new` reports PostgreSQL; `PostgresProvider::cockroach` reports CockroachDB; `PostgresProvider::for_engine` refuses other engines. `MysqlProvider::new`, `::mariadb`, `::tidb`, and `::for_engine` do the same for the MySQL family. `RedisProvider::new` and `MongoProvider::new` take the runtime handle used for their blocking worker; `RqliteProvider::new` and `ElasticsearchProvider::new` are stateless. Several provider instances can be registered together because each reports a distinct engine.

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
| SQLite | in-progress | Provider, connection, positional and named parameter binding, streaming, cancellation, transactions through SQL, `RETURNING`, read-only mode. Schema navigation, typed transactions, safe row editing, query history, result grid and CSV/JSON transfer services are implemented; the native UI is pending. |
| PostgreSQL | in-progress | Provider, connection, positional parameter binding, prepared statements, streaming, cancellation, transactions through SQL, `RETURNING`, read-only session mode, TLS with public roots or a profile CA. Schema navigation, typed transactions, safe row editing, query history, result grid and CSV/JSON transfer services are implemented; the native UI and complex result types are pending. |
| CockroachDB | in-progress | Uses the PostgreSQL adapter and pgwire path. Compatibility is defined by the scalar type and SQL boundaries below; `NUMERIC` results and arrays are not decoded yet. |
| MySQL | in-progress | Provider, connection, positional parameter binding, text/prepared execution, streaming, cancellation through a second `KILL QUERY` session, transactions through SQL, read-only session mode, TLS with public roots or a profile CA. Schema navigation, typed transactions, safe row editing, query history, result grid and CSV/JSON transfer services are implemented; the native UI is pending. |
| MariaDB | in-progress | Same adapter as MySQL. The provider does not advertise `ROW_RETURNING` because the guarantee does not hold across MySQL, MariaDB releases and TiDB. |
| TiDB | in-progress | MySQL wire protocol; the hosted suite covers connect, queries, parameters, streaming, transactions, read-only mode, schema navigation, safe row editing and cancellation against a standalone TiDB server. TiDB currently treats session read-only as a no-op; the adapter's statement allowlist is the write boundary. |
| rqlite | in-progress | Provider over the rqlite HTTP API. One SQL statement per request, positional parameters, bounded pages, local cancellation and a read-only query endpoint. No interactive transactions, named parameters or `ROW_RETURNING`. |
| Redis | in-progress | Provider over RESP. One command line per query, typed scalar/array results, bounded reply parsing, a read-only command allowlist and local cancellation by closing the socket. No SQL parameters or transactions. |
| MongoDB | in-progress | Provider over OP_MSG with BSON and SCRAM-SHA-256. One JSON command per query, cursor streaming through `getMore`, write-affecting counts, a read-only command policy and local cancellation by closing the socket. No SQL parameters or transactions. |
| Elasticsearch | in-progress | Provider over the HTTP API. JSON search body or `METHOD /path` request line, hit and scalar results, bounded HTTP bodies, a read-only method/path policy and request cancellation. No SQL parameters. |

Advertised `DatabaseCapabilities` flags mean the provider implements a usable behavior, not merely that the engine theoretically supports it:

| Flag | SQLite | PostgreSQL / CockroachDB | MySQL / MariaDB / TiDB | rqlite | Redis | MongoDB | Elasticsearch |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| `POSITIONAL_PARAMETERS` | yes | yes (`$1`, `$2`, ...) | yes (`?`) | yes (`?`) | no | no | no |
| `NAMED_PARAMETERS` | yes | no | no | no | no | no | no |
| `STREAMING_RESULTS` | yes | yes | yes | yes | yes | yes | yes |
| `QUERY_CANCELLATION` | yes | yes | yes | local | local | local | yes |
| `TRANSACTIONS` | yes | yes | yes | no | no | no | no |
| `ROW_RETURNING` | yes | yes | no | no | no | no | no |
| `READ_ONLY_MODE` | yes | yes | yes | yes | yes | yes | yes |

"Local" cancellation means the adapter stops waiting and closes the client transport; the server may continue a statement that has already been accepted. The Redis and MongoDB capabilities therefore describe a usable caller-facing cancel, not a server-side interrupt. The PostgreSQL and MySQL-family read-only connections remove `TRANSACTIONS` and `ROW_RETURNING` from their advertised capabilities because their statement policy rejects transaction control and data-changing returning statements. `READ_ONLY_MODE` remains set. SQLite keeps its existing capability flags and enforces read-only profiles with `PRAGMA query_only` plus `sqlite3_stmt_readonly`.

## Shared SQL statement rules

The SQL adapters accept exactly one statement. The network SQL adapters use a conservative lexical scanner before dispatch:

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

`BEGIN`, `COMMIT`, and `ROLLBACK` execute on the primary session. A read-only profile runs `SET SESSION TRANSACTION READ ONLY`, with `SET SESSION tx_read_only = 1` as the compatibility fallback for older servers. The statement allowlist rejects session changes, transaction control, and writes before dispatch. The server-side session mode remains the data boundary for MySQL and MariaDB; the read-only profile is not a sandbox for stored routines or server-side file operations. TiDB does not currently enforce session read-only (error `1235` identifies the no-op); for TiDB the adapter's statement allowlist is the only local write boundary and the database account's privileges are the remaining boundary.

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

## rqlite behavior

`RqliteProvider` sends one SQL statement to the rqlite HTTP API. The profile's database label is accepted as routing metadata but rqlite itself has no database or schema name; the endpoint decides the node and the server has one SQLite database per cluster.

- Reads go to `POST /db/query`; writes go to `POST /db/execute`. The adapter leaves consistency and timing options at the server defaults.
- Positional `?` parameters are sent as the rqlite statement array. Named parameters and binary parameters are not supported in this increment and return `unsupported`.
- The adapter uses the SQLite lexical scanner, so a script or a second statement is rejected before the request. A read-only profile uses the query endpoint and the `SELECT`/`EXPLAIN`/`VALUES`/`TABLE`/`WITH` allowlist.
- `INTEGER`, `REAL`, `TEXT`, `BOOLEAN`, `BLOB`, `NULL` and rqlite time values map to the framework's scalar values. A blob is decoded from rqlite's base64 representation. Column names and declared types are preserved when the response supplies them.
- rqlite commits one request at a time. Interactive `BEGIN`/`COMMIT` transactions, `ROW_RETURNING` and last-insert guarantees are outside this increment. Schema navigation uses a synthetic `main` database over `sqlite_schema`; typed transactions and safe row editing are therefore unavailable.
- Cancellation stops the local HTTP wait and closes the request; it cannot interrupt a statement already accepted by the server. The adapter therefore labels cancellation as local in the capability matrix.
- SQL errors are mapped from rqlite's error text without exposing that text to callers: missing relations become `not_found`, unique/constraint/lock failures become `conflict`, syntax and type errors become `invalid_input`, and authorization failures become `permission_denied`. A per-statement `error` in an HTTP 200 response is mapped through the same rules and is never treated as an empty or successful result; a top-level `error` keeps its existing status/error handling.

## Redis behavior

`RedisProvider` speaks RESP over TCP or rustls. A query is one command line:

```text
GET termera:session
HSET termera:session owner sage
HGETALL termera:session
```

- Arguments are split on whitespace. Single quotes are literal, double quotes accept backslash escapes, and a backslash escapes the next character outside quotes. Empty quoted arguments are preserved.
- SQL parameter sets are refused with `unsupported`; Redis values are part of the command text.
- Scalars become one `value` row. A flat array becomes one `value` row per element. `HGETALL` becomes `field`/`value` rows and `ZRANGE ... WITHSCORES` becomes `member`/`score` rows. An array of arrays becomes `value.0`, `value.1`, ... columns; mixed nested replies are rendered as a readable text value.
- A read-only profile allows read and diagnostic commands such as `GET`, `MGET`, `SCAN`, `HGETALL`, `LRANGE`, `SMEMBERS`, `ZRANGE`, `PING` and `DBSIZE`. Commands that change data, session state or server administration are rejected with `permission_denied`; administrative commands such as `SHUTDOWN`, `FLUSHALL`, `CONFIG`, `ACL`, `MONITOR`, `CLUSTER` and `REPLICAOF` are also rejected on writable profiles.
- A cancelled command closes the socket. The next call reconnects and authenticates again. The `SELECT` index is parsed from the profile database label.
- Authentication uses `AUTH` with a password or an ACL user name and password. TLS requires public roots plus an optional profile CA; `Disabled` is explicit and never a fallback.
- Reply parsing is bounded by a 16 MiB total reply budget, a 1 MiB bulk/argument budget and the framework's row/page budgets. An oversized reply returns `resource_exhausted` rather than being truncated.

## MongoDB behavior

`MongoProvider` speaks OP_MSG and a bounded BSON subset. A query is one command document, for example:

```text
{"find":"items","filter":{"active":true},"batchSize":256}
{"insert":"items","documents":[{"_id":1,"name":"alpha"}]}
{"aggregate":"items","pipeline":[{"$match":{"active":true}}]}
```

- Top-level key order is preserved, because MongoDB selects the command by the first key. The adapter appends `$db` from the profile and rejects a caller-supplied `$db`.
- Extended JSON values are accepted for ObjectId, `Int32`, `Int64`, double, date, binary, timestamp, MinKey and MaxKey. Other BSON types are rejected as `unsupported` rather than silently stringified.
- Cursor replies (`find`, `aggregate`, `listCollections`, `listIndexes`) stream through `getMore`. Each row has an `_id` value and a `document` JSON text cell. Write commands (`insert`, `update`, `delete`) report `n`/`nModified` as affected rows. `count` returns an `n` row and `distinct` returns `value` rows.
- A read-only profile allows `find`, `aggregate`, `count`, `distinct`, `explain`, `getMore`, listing, stats, `hello`/`isMaster` and `ping`. It rejects `$out` and `$merge` aggregation stages and nested writes in an `explain`. Administrative commands such as `shutdown`, `replSet*`, `setParameter`, `configureFailPoint` and `applyOps` are rejected on writable profiles as well.
- SCRAM-SHA-256 authentication is implemented for ASCII user names and passwords and authenticates against the `admin` database. TLS uses public roots plus an optional profile CA. Client certificates are not part of this increment.
- Cancellation closes the socket and reconnects for the next query; the server may finish the command or drop its cursor. Cursor ids are never exposed as caller state.

## Elasticsearch behavior

`ElasticsearchProvider` uses the Elasticsearch HTTP API. A query is either a JSON body sent to `POST /<database>/_search`, or a request line followed by an optional body:

```text
GET /_cluster/health
PUT /termera-items
{"settings":{"number_of_shards":1,"number_of_replicas":0}}
```

- The default index comes from the profile database label. A request line accepts `GET`, `POST`, `PUT`, `DELETE`, `HEAD` and `PATCH`; the path must start with `/`. The adapter never follows redirects and never uses a proxy.
- `_search` responses become rows with `_index`, `_id`, `_score` and `_source`; `_source` is compact JSON text. `_count` becomes a `count` row. `_cat` text becomes one `value` row per line. Other JSON objects use sorted top-level keys, and arrays of scalars use a `value` column.
- A read-only profile allows `GET`/`HEAD` and safe `POST` search, count, field-capability, explain and template paths. It rejects writes, bulk requests, update/delete-by-query and index-maintenance paths with `permission_denied`.
- Authentication uses HTTP Basic authentication. TLS uses public roots plus an optional profile CA. Request and response bodies are capped at 16 MiB and every body read observes cancellation and the request deadline.
- A cancellation drops the request future. Elasticsearch may continue a search that the server has already accepted, so cancellation is treated as a local stop. The cancellation regression test uses a local hanging HTTP fixture: it waits until the request headers arrive, then cancels before any response is written, so the assertion does not depend on cluster health or a fixed race.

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

The native adapters share the cell, row, page and cancellation budgets and add their own transport caps: Redis replies and rqlite/Elasticsearch HTTP bodies are capped at 16 MiB, MongoDB OP_MSG replies at 16 MiB, and MongoDB documents are further limited by the 1 MiB cell budget. A materialized Redis, rqlite or Elasticsearch result is delivered through the same four-page channel, so a slow consumer still applies backpressure.

## Security boundaries

SQL text and native command text are supplied by the database operator and are executed as requested. The adapters are not SQL or command sandboxes. Read-only profiles and engine permissions are the write boundary; the local filesystem permission of a SQLite path is the file boundary. MySQL `SELECT ... INTO OUTFILE`, server-side routines, PostgreSQL functions that write through the engine, Redis administrative commands, MongoDB administrative commands, and Elasticsearch maintenance paths remain governed by the database account's privileges and the server configuration, not by the profile flag alone.

Do not log SQL, command text, parameter values, row values, or credentials. The Debug implementations in this crate redact those payloads, and errors carry only stable domain codes. Network secrets are resolved only for the owner and released after authentication except where the selected driver retains its own connection options or the adapter must reconnect a native session. TLS roots are metadata; the file is read at connect and is not copied into the profile.

## Verification

The database workflow runs formatting, workspace-boundary checks, Clippy and the SQLite suite on every change. It also starts each network engine in a separate hosted job and runs the matching suite with `--ignored`: the SQL `network` suite for PostgreSQL, CockroachDB, MySQL, MariaDB and TiDB, and the `engines` suite for Redis, MongoDB, Elasticsearch and rqlite. The hosted results for the final workbench head are recorded on the draft PR.

Hosted evidence for this increment:

- Database providers run [47981209046](https://github.com/sagehou/termera/actions/runs/47981209046): SQLite, PostgreSQL, CockroachDB, MySQL, MariaDB, TiDB, Redis, MongoDB, Elasticsearch and rqlite jobs passed.
- Rust CI run [47981209090](https://github.com/sagehou/termera/actions/runs/47981209090): Linux, macOS and Windows workspace jobs passed.
- Draft PR [#68](https://github.com/sagehou/termera/pull/68).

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

The same environment convention applies to `TERMERA_TEST_COCKROACH_*`, `TERMERA_TEST_MYSQL_*`, `TERMERA_TEST_MARIADB_*`, `TERMERA_TEST_TIDB_*`, `TERMERA_TEST_REDIS_*`, `TERMERA_TEST_MONGODB_*`, `TERMERA_TEST_ELASTICSEARCH_*` and `TERMERA_TEST_RQLITE_*`. `TLS_ROOT` is optional and points at the profile CA. Redis uses a numeric database index; rqlite accepts the database label as routing metadata only.

| Acceptance area | Tests |
|---|---|
| Parameter binding | `parameters_enforce_names_counts_and_byte_budgets`, `binds_positional_named_and_missing_parameters`, `sqlite_executes_parameterized_statements_end_to_end`, `sqlite_rejects_cross_owner_and_invalid_bindings`, `parameter_round_trip` in the network suite |
| Cancellation and timeouts | `sqlite_cancels_running_statements_and_recovers`, `sqlite_honors_request_cancellation_and_deadlines`, `sqlite_cancels_streaming_results_and_rejects_concurrent_queries`, `streams_deliver_pages_and_observe_cancellation_and_deadlines`, `cancellation` and `deadline` in the network suite, `elasticsearch_cancels_an_inflight_request` |
| Bounded result streaming | `rows_and_pages_enforce_bounded_budgets`, `sqlite_streams_large_results_in_bounded_pages`, `bounded_streaming` in the network suite |
| SQLite end-to-end | `sqlite_executes_parameterized_statements_end_to_end`, `sqlite_keeps_transaction_state_on_one_connection`, `sqlite_file_lifecycle_read_only_and_reopen` |
| Workbench services | `workbench_schema_navigation_lists_sqlite_objects`, `workbench_transaction_commits_and_rolls_back`, `workbench_safe_row_editing_uses_optimistic_concurrency`, `workbench_result_grid_and_transfer_are_bounded_and_round_trip`, `workbench_services` in the network suite, and the `workbench::*` unit suites |
| Network end-to-end | `create_items`, `parameter_round_trip`, `metadata_and_errors`, `transactions`, `read_only`, `ownership_and_close`, `tls_root_validation` in the network suite |
| Ownership and lifecycle | `sqlite_rejects_cross_owner_and_invalid_bindings`, `sqlite_file_lifecycle_read_only_and_reopen`, `dropping_a_stream_abandons_the_query`, `ownership_and_close` in the network suite |
| Read-only policy | `access_policy_rejects_implicit_creation_and_read_only_creation`, `ensure_read_only` scanner tests, `read_only` in the network suite |
| Native command results | `command_parser_handles_quotes_and_escapes`, `hgetall_is_presented_as_field_value_pairs`, `maps_hits_to_bounded_rows`, `documents_round_trip`, `commands_keep_top_level_order` |
| Native read-only policy | `read_only_policy_allows_reads_and_rejects_writes`, `read_only_policy_accepts_reads_and_rejects_writes`, `read_only_profiles_allow_search_and_reject_writes` |
| Native integration | `run_redis_suite`, `run_mongodb_suite`, `run_elasticsearch_suite`, `run_rqlite_suite` in the `engines` suite |
| MongoDB cleanup | `run_mongodb_suite` drops a missing and an existing collection, `namespace_not_found_is_the_only_not_found_code` |
| rqlite statement errors | `http_success_with_statement_error_is_not_a_success` |

The hosted matrix is:

| Job | Engine and fixture |
|---|---|
| `sqlite` | Bundled SQLite; unit and integration suite. |
| `postgres` | `postgres:17` service; PG wire, TLS-disabled local fixture, full network suite. |
| `cockroach` | `cockroachdb/cockroach:v24.3.0` insecure single node; full network suite. |
| `mysql` | `mysql:8.4` service; full network suite. |
| `mariadb` | `mariadb:11.4` service; full network suite. |
| `tidb` | `pingcap/tidb:v8.5.0` standalone unistore; full network suite. |
| `redis` | `redis:7.4-alpine` service; command, read-only, streaming, cancellation and lifecycle checks. |
| `mongodb` | `mongo:7.0` service; command, cursor streaming, write counts, clean/repeat cleanup, read-only, cancellation, SCRAM/TLS boundary and lifecycle checks. |
| `elasticsearch` | `elasticsearch:8.15.3` service plus a local hanging HTTP fixture; request DSL, hits/count, bulk streaming, read-only, deterministic cancellation and lifecycle checks. |
| `rqlite` | `rqlite/rqlite:8.36.0` service; SQL, positional parameters, read-only, streaming, result-level error mapping and lifecycle checks. |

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
| `reqwest` | 0.13.5 | MIT / Apache-2.0 | rqlite and Elasticsearch HTTP transport; already locked for protocol adapters |
| `base64` | 0.22.1 | MIT / Apache-2.0 | rqlite blob and MongoDB SCRAM payload encoding |
| `hmac` | 0.12.1 | MIT / Apache-2.0 | MongoDB SCRAM-SHA-256 client proof |
| `sha2` | 0.10.9 | MIT / Apache-2.0 | MongoDB SCRAM-SHA-256 digest |
| `getrandom` | 0.4.3 | MIT / Apache-2.0 | MongoDB SCRAM client nonce |
| `serde` | 1.0.229 | MIT / Apache-2.0 | Ordered MongoDB command JSON decoding |

`webpki-roots` remains the public trust bundle used elsewhere in the workspace; the MPL-2.0 notice obligations are already tracked by the P02 dependency review. No system C library is added: MySQL uses the pure-Rust flate2 backend, and both drivers use rustls rather than OpenSSL or native-tls.

## Compatibility boundaries

| Area | Boundary |
|---|---|
| PostgreSQL | 12+ wire protocol; scalar mapping above. `COPY`, cursors, large objects, custom types and arrays need later adapters. |
| CockroachDB | PostgreSQL wire path; scalar types above. `NUMERIC`, arrays, ranges, and Cockroach-specific types are not decoded yet. |
| MySQL | 5.7/8.0 wire protocol; `mysql_native_password` and `caching_sha2_password`; TLS required by default. |
| MariaDB | MySQL wire protocol; `ed25519` and client certificates are not enabled. `SET SESSION TRANSACTION READ ONLY` falls back to `tx_read_only`. |
| TiDB | MySQL wire protocol; standalone unistore fixture in CI; TiDB-specific error codes are mapped where they reach the driver. Session read-only is a TiDB no-op, so the local statement allowlist is the write boundary. |
| TLS | Public roots plus one optional profile CA. No custom cipher policy, SNI override, or client certificate yet. |
| Types | SQL network results are scalar; complex SQL types return `unsupported` rather than being silently stringified. Native adapters render documents and objects as JSON text. |
| Parameters | SQL network adapters are positional only; Redis, MongoDB and Elasticsearch do not accept SQL parameter sets. |
| SQL | One SQL statement per `Query`; MySQL executable comments are rejected. rqlite requests are one statement each. |
| Redis | RESP2 scalar/array replies; cluster redirection and RESP3 maps are not supported yet. |
| rqlite | HTTP API; redirects are not followed, so the endpoint should be the reachable node. One statement per request; no interactive transactions. |
| MongoDB | OP_MSG and the documented BSON subset; no client certificates, compression, sessions or change streams. SCRAM passwords are ASCII. |
| Elasticsearch | HTTP JSON API; no redirects, proxies or compressed bodies. API keys and client certificates are not part of this increment. |

## Independent verification engines

Issue [#14](https://github.com/sagehou/termera/issues/14) also lists engines that require their own driver, host and vendor validation rather than a compatible wire adapter. They remain `validating` and have no provider in this increment:

| Engine | State | Required independent evidence |
|---|---|---|
| Oracle | validating | Oracle client/OCI or a reviewed wire implementation on each supported OS and architecture; vendor license terms, client libraries and a reachable fixture; TLS and authentication matrix; `ROWID`/`NUMBER`/`DATE`/large-object boundaries. |
| SQL Server | validating | TDS client or reviewed driver, TLS negotiation, Windows and Linux fixtures, SQL Server authentication and Azure AD boundary, `IDENTITY`/`MONEY`/`DATETIME2` mappings. |
| ClickHouse | validating | HTTP or native protocol fixture, compression and TLS policy, distributed/cluster behavior, type and mutation semantics, cancellation and query limits. |
| DM (Dameng) | validating | The exact ODBC/vendor driver ABI, OS/architecture matrix, license and redistribution terms, TLS and authentication, and a supported fixture. |
| GBase 8s | validating | Informix-compatible driver ABI, OS/architecture matrix, vendor redistribution terms, authentication and a reachable fixture. |

These engines must not be advertised as supported until the evidence is recorded and the provider is implemented behind the same owner, cancellation, timeout and bounded-stream contract. Profiles for them are not registered in `DatabaseProviders`.

## Workbench services

The workbench layer is UI-independent and sits directly on the provider contracts. It does not resolve saved profiles or own the native/Web views.

| Service | Behavior |
|---|---|
| `QueryDraft` | Validates an editable statement buffer. Empty drafts are allowed while editing; execution reuses the normal `Query` checks. |
| `QueryHistory` | A bounded, owner- and connection-scoped in-memory ring. It stores SQL text plus stable outcome codes, never parameters or row values, and is never logged or persisted. Defaults: 100 entries and 4 MiB of statement text. |
| `ResultGrid` | A forward-only virtualized page cache over `RowSet`. Default bounds: 16 cached pages and 65,536 observed rows. Loaded pages evict from the front; a request for an evicted or not-yet-loaded page returns `not_found` so the view can load forward or ask the user to rerun. |
| `SchemaNavigator` | One-level-at-a-time tree listing, capped at 512 nodes per call. SQLite roots are attached databases; PostgreSQL/CockroachDB roots are schemas; MySQL/MariaDB/TiDB roots are databases; rqlite exposes a synthetic `main`; Redis lists `SCAN` keys; MongoDB lists collections and indexes; Elasticsearch lists indices. System catalogs are hidden by default. |
| `Transaction` | A typed `BEGIN`/`COMMIT`/`ROLLBACK` guard over one serialized connection. A cancellation, deadline, or lost transport while finishing reports `outcome_unknown` because the server may have committed first. Dropping a `Transaction` does not silently roll back; the caller must finish it. |
| Row mutations | `RowInsert`, `RowUpdate` and `RowDelete` quote identifiers and bind every value. Updates and deletes require stable key values and may carry an optimistic version column. Each mutation shows its engine, qualified table, operation and expected row count; update/delete require confirmation. Exactly one affected row is required, otherwise the transaction rolls back with `source_changed`. Read-only profiles are refused before dispatch. |
| CSV/JSON transfer | Export consumes a `RowSet` and streams bounded chunks to a caller-supplied sink. CSV import is one transaction, one parameterized multi-row statement per batch, and rolls back on any malformed or rejected row. Limits: 16 MiB, 100,000 rows, 256 columns, 1 MiB per field and 4 MiB per row. CSV export guards spreadsheet formulas by default; `null_text` defaults to `\N`. |

Schema listings are display metadata only. They are not used to build identifiers for row editing; the caller supplies a separately validated `SqlTable` and key columns. Row values and SQL text are omitted from Debug output throughout this layer.

The native and Web workbench UI, virtualized table rendering, query-editor controls, and application routing remain follow-up work. The services are ready to be consumed in-process or through the shared application boundary.

## Next increments

P24E starts with PostgreSQL on Windows and Web. Test the complete path from a protected profile to a cancellable query and bounded results before extending the UI to additional engines. [P24 delivery order](EXECUTION_ORDER.md#p24-delivery-order)

1. Route saved database profiles and `Capability::Database` through the shared application boundary.
2. Add the native and Web workbench views that consume `SchemaNavigator`, `ResultGrid`, `QueryHistory`, transactions and row mutations.
3. Add custom CA and client-certificate profile fields, then positive TLS fixtures for every network engine.
4. Add the independently validated engines (`Oracle`, `SQL Server`, `ClickHouse`, `DM`, `GBase 8s`) with their own capability matrices and fixtures.
5. Extend native schema detail (Redis value types, Elasticsearch mappings) and add JSON import if a concrete workflow requires it.
