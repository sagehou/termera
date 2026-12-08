// SPDX-License-Identifier: GPL-3.0-only

//! Hosted network-engine integration checks.
//!
//! These tests are ignored by default. The Database providers workflow starts
//! one engine per job, exports the `TERMERA_TEST_*` settings below, and runs the
//! matching suite with `--ignored`.
//!
//! - `TERMERA_TEST_POSTGRES_{HOST,PORT,DATABASE,USER,PASSWORD,TLS_ROOT}`
//! - `TERMERA_TEST_COCKROACH_{...}`
//! - `TERMERA_TEST_MYSQL_{...}`
//! - `TERMERA_TEST_MARIADB_{...}`
//! - `TERMERA_TEST_TIDB_{...}`

use std::{
    env,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use termera_databases::{
    DatabaseConnection, DatabaseEndpoint, DatabaseEngine, DatabaseProfile, DatabaseProvider,
    DatabaseTls, MAX_BATCH_ROWS, MysqlProvider, Parameters, PostgresProvider, Query, QueryControl,
    QueryResult, Row, RowDelete, RowInsert, RowMutation, RowSet, RowUpdate, SchemaNavigator,
    SchemaNodeKind, SchemaPath, SqlTable, Value,
};
use termera_domain::{ConnectionId, Error, Owner, RequestContext, TenantId, UserId};
use termera_security::SecretBytes;

const WAIT: Duration = Duration::from_secs(30);

fn owner(user: u128) -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(user).unwrap(),
    }
}

struct TestServer {
    engine: DatabaseEngine,
    host: String,
    port: u16,
    database: String,
    username: Option<String>,
    secret: Option<String>,
    tls_root: Option<PathBuf>,
}

impl TestServer {
    fn from_env(prefix: &str, engine: DatabaseEngine) -> Self {
        let variable = |suffix: &str| format!("{prefix}_{suffix}");
        let host = env::var(variable("HOST")).unwrap_or_else(|_| {
            panic!(
                "{} is required for the {} suite",
                variable("HOST"),
                engine.name()
            )
        });
        let port = env::var(variable("PORT")).unwrap_or_else(|_| {
            panic!(
                "{} is required for the {} suite",
                variable("PORT"),
                engine.name()
            )
        });
        let database = env::var(variable("DATABASE")).unwrap_or_else(|_| {
            panic!(
                "{} is required for the {} suite",
                variable("DATABASE"),
                engine.name()
            )
        });
        let username = env::var(variable("USER")).ok().filter(|s| !s.is_empty());
        let secret = env::var(variable("PASSWORD"))
            .ok()
            .filter(|s| !s.is_empty());
        let tls_root = env::var_os(variable("TLS_ROOT")).map(PathBuf::from);
        Self {
            engine,
            host,
            port: port.parse().expect("test database port"),
            database,
            username,
            secret,
            tls_root,
        }
    }

    fn postgres(&self) -> bool {
        matches!(
            self.engine,
            DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb
        )
    }

    fn profile(&self, read_only: bool, tls: DatabaseTls) -> DatabaseProfile {
        let endpoint = DatabaseEndpoint::network(
            self.host.as_str(),
            std::num::NonZeroU16::new(self.port).expect("non-zero test port"),
            tls,
        )
        .expect("valid test endpoint");
        let profile = DatabaseProfile::new(
            ConnectionId::new(1).unwrap(),
            "Network test",
            self.engine,
            endpoint,
            self.database.as_str(),
            self.username.clone(),
            None,
        )
        .expect("valid test profile")
        .with_access(read_only, false)
        .expect("valid access policy");
        match &self.tls_root {
            Some(path) => profile.with_tls_root(path.clone()).expect("valid TLS root"),
            None => profile,
        }
    }

    fn credential(&self) -> Option<SecretBytes> {
        self.secret
            .as_ref()
            .map(|secret| SecretBytes::new(secret.as_bytes().to_vec()).expect("test secret"))
    }

    fn long_query(&self) -> &'static str {
        if self.postgres() {
            "SELECT pg_sleep(30)"
        } else {
            "SELECT SLEEP(30)"
        }
    }

    fn insert_values(&self, columns: usize, rows: usize) -> String {
        let mut index = 1_usize;
        let mut tuples = Vec::with_capacity(rows);
        for _ in 0..rows {
            let mut placeholders = Vec::with_capacity(columns);
            for _ in 0..columns {
                if self.postgres() {
                    placeholders.push(format!("${index}"));
                    index += 1;
                } else {
                    placeholders.push("?".to_owned());
                }
            }
            tuples.push(format!("({})", placeholders.join(", ")));
        }
        tuples.join(", ")
    }
}

async fn connect(
    provider: &dyn DatabaseProvider,
    server: &TestServer,
    read_only: bool,
    tls: DatabaseTls,
) -> Box<dyn DatabaseConnection> {
    let profile = server.profile(read_only, tls);
    let credential = server.credential();
    let never = || false;
    let startup = Instant::now() + Duration::from_secs(60);
    loop {
        let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
        match provider
            .connect(request, &profile, credential.as_ref())
            .await
        {
            Ok(connection) => return connection,
            Err(Error::Unavailable | Error::DeadlineExceeded) if Instant::now() < startup => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(error) => panic!("test connection failed: {error:?}"),
        }
    }
}

async fn execute(
    connection: &dyn DatabaseConnection,
    owner: Owner,
    sql: &str,
    parameters: Parameters,
) -> Result<QueryResult, Error> {
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    let query = Query::new(sql, parameters)?;
    connection.execute(request, query, &control).await
}

async fn execute_ok(
    connection: &dyn DatabaseConnection,
    sql: &str,
    parameters: Parameters,
) -> QueryResult {
    execute(connection, owner(1), sql, parameters)
        .await
        .unwrap_or_else(|error| panic!("{sql} failed: {error:?}"))
}

async fn drain(result: QueryResult) {
    if let QueryResult::Rows(mut rows) = result {
        while rows.next_page().await.expect("drain rows").is_some() {}
    }
}

async fn collect_rows(mut rows: RowSet) -> Vec<Row> {
    let mut collected = Vec::new();
    while let Some(page) = rows.next_page().await.expect("read page") {
        assert!(page.len() <= MAX_BATCH_ROWS);
        collected.extend(page.into_rows());
    }
    collected
}

fn affected(result: QueryResult) -> u64 {
    result
        .as_affected()
        .expect("expected an affected-row result")
        .rows_affected()
}

async fn recover(connection: &dyn DatabaseConnection) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match execute(connection, owner(1), "SELECT 1", Parameters::None).await {
            Ok(result) => {
                drain(result).await;
                return;
            }
            Err(Error::ResourceExhausted | Error::Unavailable) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("connection did not recover: {error:?}"),
        }
    }
}

async fn count(connection: &dyn DatabaseConnection) -> i64 {
    let result = execute_ok(
        connection,
        "SELECT COUNT(*) FROM termera_network_items",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().expect("count rows")).await;
    match rows.first().and_then(|row| row.get(0)) {
        Some(&Value::Integer(value)) => value,
        other => panic!("unexpected count value: {other:?}"),
    }
}

async fn run_network_suite(server: &TestServer, provider: Arc<dyn DatabaseProvider>) {
    let connection = connect(provider.as_ref(), server, false, DatabaseTls::Disabled).await;

    create_items(connection.as_ref(), server).await;
    parameter_round_trip(connection.as_ref()).await;
    metadata_and_errors(connection.as_ref(), server).await;
    transactions(connection.as_ref()).await;
    workbench_services(connection.as_ref(), server).await;
    bounded_streaming(connection.as_ref(), server).await;
    cancellation(connection.as_ref(), server).await;
    deadline(connection.as_ref(), server).await;
    ownership_and_close(provider.as_ref(), server, connection.as_ref()).await;
    read_only(provider.as_ref(), server).await;
    tls_root_validation(server).await;
}

async fn create_items(connection: &dyn DatabaseConnection, server: &TestServer) {
    execute_ok(
        connection,
        "DROP TABLE IF EXISTS termera_network_items",
        Parameters::None,
    )
    .await;
    execute_ok(
        connection,
        "DROP TABLE IF EXISTS termera_network_numbers",
        Parameters::None,
    )
    .await;
    let payload = if server.postgres() { "BYTEA" } else { "BLOB" };
    execute_ok(
        connection,
        &format!(
            "CREATE TABLE termera_network_items (\
                id BIGINT PRIMARY KEY, name VARCHAR(64) NOT NULL, \
                score DOUBLE PRECISION, payload {payload}, flag BOOLEAN, note TEXT)"
        ),
        Parameters::None,
    )
    .await;
    execute_ok(
        connection,
        "CREATE TABLE termera_network_numbers (id BIGINT PRIMARY KEY)",
        Parameters::None,
    )
    .await;
}

async fn parameter_round_trip(connection: &dyn DatabaseConnection) {
    let placeholders = if matches!(
        connection.engine(),
        DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb
    ) {
        "$1, $2, $3, $4, $5, $6"
    } else {
        "?, ?, ?, ?, ?, ?"
    };
    let inserted = execute_ok(
        connection,
        &format!(
            "INSERT INTO termera_network_items \
             (id, name, score, payload, flag, note) VALUES ({placeholders})"
        ),
        Parameters::positional(vec![
            Value::Integer(1),
            Value::Text("alpha".into()),
            Value::Real(1.5),
            Value::Bytes(vec![1, 2, 3]),
            Value::Bool(true),
            Value::Text("a note".into()),
        ])
        .unwrap(),
    )
    .await;
    assert_eq!(affected(inserted), 1);

    let predicate = if matches!(
        connection.engine(),
        DatabaseEngine::PostgreSql | DatabaseEngine::CockroachDb
    ) {
        "$1"
    } else {
        "?"
    };
    let result = execute_ok(
        connection,
        &format!(
            "SELECT id, name, score, payload, flag, note \
             FROM termera_network_items WHERE id = {predicate}"
        ),
        Parameters::positional(vec![Value::Integer(1)]).unwrap(),
    )
    .await;
    let rows = collect_rows(result.into_rows().expect("selected rows")).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.get(0), Some(&Value::Integer(1)));
    assert_eq!(row.get(1), Some(&Value::Text("alpha".into())));
    assert_eq!(row.get(2), Some(&Value::Real(1.5)));
    assert_eq!(row.get(3), Some(&Value::Bytes(vec![1, 2, 3])));
    assert!(
        matches!(
            row.get(4),
            Some(&Value::Bool(true)) | Some(&Value::Integer(1))
        ),
        "unexpected boolean value: {:?}",
        row.get(4)
    );
    assert_eq!(row.get(5), Some(&Value::Text("a note".into())));
}

async fn metadata_and_errors(connection: &dyn DatabaseConnection, server: &TestServer) {
    let result = execute_ok(
        connection,
        "SELECT id AS item_id, name FROM termera_network_items WHERE 1 = 0",
        Parameters::None,
    )
    .await;
    let rows = result.into_rows().expect("metadata rows");
    let columns = rows.columns().to_vec();
    assert_eq!(columns.len(), 2);
    assert_eq!(columns[0].name(), "item_id");
    assert_eq!(columns[1].name(), "name");
    assert!(columns[0].declared_type().is_some());
    drain(QueryResult::Rows(rows)).await;

    let duplicate_insert = execute(
        connection,
        owner(1),
        &format!(
            "INSERT INTO termera_network_items (id, name) VALUES ({}, {})",
            if server.postgres() { "$1" } else { "?" },
            if server.postgres() { "$2" } else { "?" }
        ),
        Parameters::positional(vec![Value::Integer(1), Value::Text("duplicate".into())]).unwrap(),
    )
    .await;
    assert_eq!(duplicate_insert.err(), Some(Error::Conflict));

    let syntax = execute(connection, owner(1), "SELEC 1", Parameters::None).await;
    assert_eq!(syntax.err(), Some(Error::InvalidInput));

    let missing = execute(
        connection,
        owner(1),
        "SELECT * FROM termera_network_missing_table",
        Parameters::None,
    )
    .await;
    assert_eq!(missing.err(), Some(Error::NotFound));

    let script = execute(connection, owner(1), "SELECT 1; SELECT 2", Parameters::None).await;
    assert_eq!(script.err(), Some(Error::Unsupported));

    let named = Query::new(
        "SELECT 1",
        Parameters::named([("value".into(), Value::Integer(1))]).unwrap(),
    )
    .unwrap();
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    assert_eq!(
        connection.execute(request, named, &control).await.err(),
        Some(Error::Unsupported)
    );
}

async fn transactions(connection: &dyn DatabaseConnection) {
    assert!(
        connection
            .capabilities()
            .contains(termera_databases::DatabaseCapabilities::TRANSACTIONS)
    );
    execute_ok(connection, "BEGIN", Parameters::None).await;
    execute_ok(
        connection,
        "INSERT INTO termera_network_items (id, name) VALUES (2, 'rolled back')",
        Parameters::None,
    )
    .await;
    execute_ok(connection, "ROLLBACK", Parameters::None).await;
    assert_eq!(count(connection).await, 1);

    execute_ok(connection, "BEGIN", Parameters::None).await;
    execute_ok(
        connection,
        "INSERT INTO termera_network_items (id, name) VALUES (3, 'committed')",
        Parameters::None,
    )
    .await;
    execute_ok(connection, "COMMIT", Parameters::None).await;
    assert_eq!(count(connection).await, 2);
}

async fn workbench_services(connection: &dyn DatabaseConnection, server: &TestServer) {
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    let navigator = SchemaNavigator::new(connection, server.engine).expect("schema navigator");
    let root = navigator
        .list(request, &control, &SchemaPath::root())
        .await
        .expect("schema roots");
    let (kind, name) = if server.postgres() {
        (SchemaNodeKind::Schema, "public")
    } else {
        (SchemaNodeKind::Database, server.database.as_str())
    };
    assert!(
        root.nodes()
            .iter()
            .any(|node| node.kind() == kind && node.name() == name),
        "missing schema root {name}"
    );
    let database = SchemaPath::root().push(kind, name).expect("schema path");
    let tables = navigator
        .list(request, &control, &database)
        .await
        .expect("schema tables");
    assert!(
        tables
            .nodes()
            .iter()
            .any(|node| node.name() == "termera_network_items"),
        "missing network items table"
    );
    let table_path = database
        .push(SchemaNodeKind::Table, "termera_network_items")
        .expect("table path");
    let columns = navigator
        .list(request, &control, &table_path)
        .await
        .expect("schema columns");
    let column_names = columns
        .nodes()
        .iter()
        .filter(|node| node.kind() == SchemaNodeKind::Column)
        .map(|node| node.name())
        .collect::<Vec<_>>();
    assert!(column_names.contains(&"id"));
    assert!(column_names.contains(&"name"));

    execute_ok(
        connection,
        "DROP TABLE IF EXISTS termera_network_edit",
        Parameters::None,
    )
    .await;
    execute_ok(
        connection,
        "CREATE TABLE termera_network_edit (\
            id BIGINT PRIMARY KEY, name VARCHAR(64) NOT NULL, version BIGINT NOT NULL)",
        Parameters::None,
    )
    .await;
    let table = SqlTable::new("termera_network_edit").expect("edit table");
    let table = if server.postgres() {
        table.in_schema("public").expect("edit schema")
    } else {
        table
            .in_database(server.database.as_str())
            .expect("edit database")
    };
    let insert = RowMutation::Insert(
        RowInsert::new(
            table.clone(),
            [
                ("id".to_owned(), Value::Integer(1)),
                ("name".to_owned(), Value::Text("alpha".to_owned())),
                ("version".to_owned(), Value::Integer(1)),
            ],
        )
        .expect("insert plan"),
    );
    let outcome = insert
        .apply(connection, server.engine, false, request, &control)
        .await
        .expect("insert row");
    assert_eq!(outcome.affected_rows(), 1);

    let update = RowMutation::Update(
        RowUpdate::new(
            table.clone(),
            [("id".to_owned(), Value::Integer(1))],
            [
                ("name".to_owned(), Value::Text("beta".to_owned())),
                ("version".to_owned(), Value::Integer(2)),
            ],
        )
        .expect("update plan")
        .with_version("version", Value::Integer(1))
        .expect("version guard"),
    );
    update
        .apply(connection, server.engine, false, request, &control)
        .await
        .expect("update row");

    let stale = RowMutation::Update(
        RowUpdate::new(
            table.clone(),
            [("id".to_owned(), Value::Integer(1))],
            [("name".to_owned(), Value::Text("gamma".to_owned()))],
        )
        .expect("stale plan")
        .with_version("version", Value::Integer(1))
        .expect("stale guard"),
    );
    assert_eq!(
        stale
            .apply(connection, server.engine, false, request, &control)
            .await
            .expect_err("stale update"),
        Error::SourceChanged
    );

    let delete = RowMutation::Delete(
        RowDelete::new(table, [("id".to_owned(), Value::Integer(1))])
            .expect("delete plan")
            .with_version("version", Value::Integer(2))
            .expect("delete guard"),
    );
    let outcome = delete
        .apply(connection, server.engine, false, request, &control)
        .await
        .expect("delete row");
    assert_eq!(outcome.affected_rows(), 1);
}

async fn bounded_streaming(connection: &dyn DatabaseConnection, server: &TestServer) {
    let rows = 600_usize;
    let values = (1..=rows)
        .map(|value| Value::Integer(value as i64))
        .collect::<Vec<_>>();
    let values_sql = server.insert_values(1, rows);
    let inserted = execute_ok(
        connection,
        &format!("INSERT INTO termera_network_numbers (id) VALUES {values_sql}"),
        Parameters::positional(values).unwrap(),
    )
    .await;
    assert_eq!(affected(inserted), rows as u64);

    let result = execute_ok(
        connection,
        "SELECT id FROM termera_network_numbers ORDER BY id",
        Parameters::None,
    )
    .await;
    let mut stream = result.into_rows().expect("number rows");
    let mut seen = 0_usize;
    while let Some(page) = stream.next_page().await.expect("stream page") {
        assert!(page.len() <= MAX_BATCH_ROWS);
        seen += page.len();
    }
    assert_eq!(seen, rows);
}

async fn cancellation(connection: &dyn DatabaseConnection, server: &TestServer) {
    let control = QueryControl::new();
    let cancel = control.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    });
    let never = || false;
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    let query = Query::new(server.long_query(), Parameters::None).unwrap();
    match connection.execute(request, query, &control).await {
        Ok(result) => {
            let mut rows = result.into_rows().expect("long query rows");
            assert_eq!(rows.next_page().await.err(), Some(Error::Cancelled));
            drop(rows);
        }
        Err(Error::Cancelled) => {}
        Err(error) => panic!("unexpected cancellation error: {error:?}"),
    }
    handle.await.unwrap();

    recover(connection).await;
}

async fn deadline(connection: &dyn DatabaseConnection, server: &TestServer) {
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(
        owner(1),
        Instant::now() + Duration::from_millis(300),
        &never,
    );
    let query = Query::new(server.long_query(), Parameters::None).unwrap();
    match connection.execute(request, query, &control).await {
        Ok(result) => {
            let mut rows = result.into_rows().expect("deadline rows");
            assert_eq!(rows.next_page().await.err(), Some(Error::DeadlineExceeded));
        }
        Err(Error::DeadlineExceeded) => {}
        Err(error) => panic!("unexpected deadline error: {error:?}"),
    }
    recover(connection).await;
}

async fn ownership_and_close(
    provider: &dyn DatabaseProvider,
    server: &TestServer,
    connection: &dyn DatabaseConnection,
) {
    let foreign = execute(connection, owner(2), "SELECT 1", Parameters::None).await;
    assert_eq!(foreign.err(), Some(Error::NotFound));

    let closing = connect(provider, server, false, DatabaseTls::Disabled).await;
    let never = || false;
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    closing.close(request).await.expect("close connection");
    assert_eq!(
        execute(closing.as_ref(), owner(1), "SELECT 1", Parameters::None)
            .await
            .err(),
        Some(Error::Unavailable)
    );
}

async fn read_only(provider: &dyn DatabaseProvider, server: &TestServer) {
    let connection = connect(provider, server, true, DatabaseTls::Disabled).await;
    let capabilities = connection.capabilities();
    assert!(capabilities.contains(termera_databases::DatabaseCapabilities::READ_ONLY_MODE));
    assert!(!capabilities.contains(termera_databases::DatabaseCapabilities::TRANSACTIONS));
    let selected = execute_ok(
        connection.as_ref(),
        "SELECT COUNT(*) FROM termera_network_items",
        Parameters::None,
    )
    .await;
    drain(selected).await;
    let write = execute(
        connection.as_ref(),
        owner(1),
        "INSERT INTO termera_network_items (id, name) VALUES (99, 'forbidden')",
        Parameters::None,
    )
    .await;
    assert_eq!(write.err(), Some(Error::PermissionDenied));
    let transaction = execute(connection.as_ref(), owner(1), "BEGIN", Parameters::None).await;
    assert_eq!(transaction.err(), Some(Error::PermissionDenied));
}

async fn tls_root_validation(server: &TestServer) {
    let mut profile = server.profile(false, DatabaseTls::Disabled);
    assert!(
        profile
            .clone()
            .with_tls_root("/tmp/termera-ca.pem")
            .is_err()
    );
    profile = server.profile(false, DatabaseTls::Required);
    let relative = profile.clone().with_tls_root("relative-ca.pem");
    assert_eq!(relative.err(), Some(Error::InvalidInput));
}

fn postgres_provider(engine: DatabaseEngine) -> Arc<dyn DatabaseProvider> {
    let runtime = tokio::runtime::Handle::current();
    Arc::new(PostgresProvider::for_engine(runtime, engine).expect("Postgres provider"))
}

fn mysql_provider(engine: DatabaseEngine) -> Arc<dyn DatabaseProvider> {
    let runtime = tokio::runtime::Handle::current();
    Arc::new(MysqlProvider::for_engine(runtime, engine).expect("MySQL provider"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_POSTGRES_* and the Database providers workflow"]
async fn postgres_suite() {
    let server = TestServer::from_env("TERMERA_TEST_POSTGRES", DatabaseEngine::PostgreSql);
    run_network_suite(&server, postgres_provider(DatabaseEngine::PostgreSql)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_COCKROACH_* and the Database providers workflow"]
async fn cockroach_suite() {
    let server = TestServer::from_env("TERMERA_TEST_COCKROACH", DatabaseEngine::CockroachDb);
    run_network_suite(&server, postgres_provider(DatabaseEngine::CockroachDb)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_MYSQL_* and the Database providers workflow"]
async fn mysql_suite() {
    let server = TestServer::from_env("TERMERA_TEST_MYSQL", DatabaseEngine::MySql);
    run_network_suite(&server, mysql_provider(DatabaseEngine::MySql)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_MARIADB_* and the Database providers workflow"]
async fn mariadb_suite() {
    let server = TestServer::from_env("TERMERA_TEST_MARIADB", DatabaseEngine::MariaDb);
    run_network_suite(&server, mysql_provider(DatabaseEngine::MariaDb)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_TIDB_* and the Database providers workflow"]
async fn tidb_suite() {
    let server = TestServer::from_env("TERMERA_TEST_TIDB", DatabaseEngine::TiDb);
    run_network_suite(&server, mysql_provider(DatabaseEngine::TiDb)).await;
}
