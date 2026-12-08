// SPDX-License-Identifier: GPL-3.0-only

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tempfile::tempdir;
use termera_databases::{
    Column, DatabaseConnection, DatabaseEndpoint, DatabaseEngine, DatabaseProfile,
    DatabaseProvider, MAX_BATCH_ROWS, Parameters, Query, QueryControl, QueryResult, Row, RowSet,
    SqliteProvider, Value,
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

fn memory_profile() -> DatabaseProfile {
    DatabaseProfile::new(
        ConnectionId::new(1).unwrap(),
        "Scratch",
        DatabaseEngine::Sqlite,
        DatabaseEndpoint::sqlite_memory(),
        "",
        None,
        None,
    )
    .unwrap()
}

fn file_profile(path: &Path, read_only: bool, create: bool) -> DatabaseProfile {
    DatabaseProfile::new(
        ConnectionId::new(2).unwrap(),
        "File",
        DatabaseEngine::Sqlite,
        DatabaseEndpoint::sqlite(path).unwrap(),
        "",
        None,
        None,
    )
    .unwrap()
    .with_access(read_only, create)
    .unwrap()
}

async fn connect(
    provider: &SqliteProvider,
    profile: &DatabaseProfile,
    owner: Owner,
) -> Result<Box<dyn DatabaseConnection>, Error> {
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    provider.connect(request, profile, None).await
}

async fn connect_error(
    provider: &SqliteProvider,
    profile: &DatabaseProfile,
    owner: Owner,
) -> Error {
    match connect(provider, profile, owner).await {
        Ok(_) => panic!("expected connect to fail"),
        Err(error) => error,
    }
}

async fn execute(
    connection: &dyn DatabaseConnection,
    owner: Owner,
    sql: &str,
    parameters: Parameters,
    control: &QueryControl,
) -> Result<QueryResult, Error> {
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    let query = Query::new(sql, parameters)?;
    connection.execute(request, query, control).await
}

async fn execute_sql(
    connection: &dyn DatabaseConnection,
    owner: Owner,
    sql: &str,
    parameters: Parameters,
) -> Result<QueryResult, Error> {
    let control = QueryControl::new();
    execute(connection, owner, sql, parameters, &control).await
}

async fn execute_ok(
    connection: &dyn DatabaseConnection,
    owner: Owner,
    sql: &str,
    parameters: Parameters,
) -> QueryResult {
    execute_sql(connection, owner, sql, parameters)
        .await
        .unwrap()
}

async fn collect_rows(mut rows: RowSet) -> Vec<Row> {
    let mut collected = Vec::new();
    while let Some(page) = rows.next_page().await.unwrap() {
        collected.extend(page.into_rows());
    }
    collected
}

async fn drain(result: QueryResult) {
    if let QueryResult::Rows(rows) = result {
        let _ = collect_rows(rows).await;
    }
}

fn affected(result: QueryResult) -> u64 {
    result
        .as_affected()
        .expect("expected affected result")
        .rows_affected()
}

async fn create_numbers(connection: &dyn DatabaseConnection, owner: Owner, count: usize) {
    execute_ok(
        connection,
        owner,
        "CREATE TABLE numbers (x INTEGER)",
        Parameters::None,
    )
    .await;
    let placeholders = vec!["(?)"; count].join(",");
    let values = (0..count as i64).map(Value::Integer).collect();
    let result = execute_ok(
        connection,
        owner,
        &format!("INSERT INTO numbers VALUES {placeholders}"),
        Parameters::positional(values).unwrap(),
    )
    .await;
    assert_eq!(affected(result), count as u64);
}

async fn recover(connection: &dyn DatabaseConnection, owner: Owner) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match execute_sql(connection, owner, "SELECT 1", Parameters::None).await {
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

fn spawn_long(
    connection: Arc<dyn DatabaseConnection>,
    owner: Owner,
    sql: &'static str,
    control: QueryControl,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<Result<QueryResult, Error>> {
    tokio::spawn(async move {
        let check = move || cancelled.load(Ordering::Acquire);
        let request = RequestContext::new(owner, deadline, &check);
        let query = Query::new(sql, Parameters::None).unwrap();
        connection.execute(request, query, &control).await
    })
}

async fn long_numbers(connection: &dyn DatabaseConnection, owner: Owner) {
    create_numbers(connection, owner, 1024).await;
    execute_ok(
        connection,
        owner,
        "CREATE TABLE sink (n INTEGER)",
        Parameters::None,
    )
    .await;
}

const LONG_INSERT: &str = "INSERT INTO sink SELECT count(*) FROM numbers a, numbers b, numbers c";
const LONG_SELECT: &str = "SELECT a.x, b.x, c.x FROM numbers a, numbers b, numbers c";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_executes_parameterized_statements_end_to_end() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let owner = owner(1);
    let connection = connect(&provider, &profile, owner).await.unwrap();

    execute_ok(
        &*connection,
        owner,
        "CREATE TABLE items (\
            id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL, payload BLOB, \
            flag INTEGER, note TEXT)",
        Parameters::None,
    )
    .await;

    let inserted = execute_ok(
        &*connection,
        owner,
        "INSERT INTO items VALUES (?, ?, ?, ?, ?, ?)",
        Parameters::positional(vec![
            Value::Integer(1),
            Value::Text("alpha".into()),
            Value::Real(1.5),
            Value::Bytes(vec![0, 1, 2]),
            Value::Bool(true),
            Value::Null,
        ])
        .unwrap(),
    )
    .await;
    assert_eq!(affected(inserted), 1);

    let inserted = execute_ok(
        &*connection,
        owner,
        "INSERT INTO items VALUES (:id, :name, :score, :payload, :flag, :note)",
        Parameters::named([
            ("id".into(), Value::Integer(2)),
            ("name".into(), Value::Text("beta".into())),
            ("score".into(), Value::Real(2.5)),
            ("payload".into(), Value::Bytes(vec![3, 4])),
            ("flag".into(), Value::Bool(false)),
            ("note".into(), Value::Text("second".into())),
        ])
        .unwrap(),
    )
    .await;
    assert_eq!(affected(inserted), 1);

    let result = execute_ok(
        &*connection,
        owner,
        "SELECT id, name, score, payload, flag, note FROM items WHERE name = ?",
        Parameters::positional(vec![Value::Text("alpha".into())]).unwrap(),
    )
    .await;
    let QueryResult::Rows(rows) = result else {
        panic!("expected rows");
    };
    let rows = collect_rows(rows).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(0), Some(&Value::Integer(1)));
    assert_eq!(rows[0].get(1), Some(&Value::Text("alpha".into())));
    assert_eq!(rows[0].get(2), Some(&Value::Real(1.5)));
    assert_eq!(rows[0].get(3), Some(&Value::Bytes(vec![0, 1, 2])));
    assert_eq!(rows[0].get(4), Some(&Value::Integer(1)));
    assert_eq!(rows[0].get(5), Some(&Value::Null));

    let result = execute_ok(
        &*connection,
        owner,
        "SELECT name FROM items WHERE name = :name",
        Parameters::named([("name".into(), Value::Text("beta".into()))]).unwrap(),
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(0), Some(&Value::Text("beta".into())));

    let injection = "alpha' OR 1=1 --";
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT name FROM items WHERE name = ?",
        Parameters::positional(vec![Value::Text(injection.into())]).unwrap(),
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert!(rows.is_empty());
    execute_ok(
        &*connection,
        owner,
        "INSERT INTO items VALUES (?, ?, ?, ?, ?, ?)",
        Parameters::positional(vec![
            Value::Integer(3),
            Value::Text(injection.into()),
            Value::Null,
            Value::Null,
            Value::Integer(0),
            Value::Null,
        ])
        .unwrap(),
    )
    .await;
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT name FROM items WHERE name = ?",
        Parameters::positional(vec![Value::Text(injection.into())]).unwrap(),
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(0), Some(&Value::Text(injection.into())));

    let updated = execute_ok(
        &*connection,
        owner,
        "UPDATE items SET note = ? WHERE id = ?",
        Parameters::positional(vec![Value::Text("updated".into()), Value::Integer(1)]).unwrap(),
    )
    .await;
    assert_eq!(affected(updated), 1);
    let deleted = execute_ok(
        &*connection,
        owner,
        "DELETE FROM items WHERE id = ?",
        Parameters::positional(vec![Value::Integer(2)]).unwrap(),
    )
    .await;
    assert_eq!(affected(deleted), 1);
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT count(*) FROM items",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(2)));

    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    connection.close(request).await.unwrap();
    let control = QueryControl::new();
    assert_eq!(
        execute(&*connection, owner, "SELECT 1", Parameters::None, &control)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_streams_large_results_in_bounded_pages() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let owner = owner(1);
    let connection = connect(&provider, &profile, owner).await.unwrap();
    create_numbers(&*connection, owner, 512).await;

    let result = execute_ok(
        &*connection,
        owner,
        "SELECT a.x, b.x FROM numbers a, numbers b",
        Parameters::None,
    )
    .await;
    let QueryResult::Rows(mut rows) = result else {
        panic!("expected rows");
    };
    let mut total = 0_usize;
    let mut max_page_rows = 0_usize;
    let mut pages = 0_usize;
    while let Some(page) = rows.next_page().await.unwrap() {
        pages += 1;
        total += page.len();
        max_page_rows = max_page_rows.max(page.len());
        if page.len() > 1 {
            let bytes: usize = page.rows().iter().map(Row::encoded_len).sum();
            assert!(bytes <= termera_databases::MAX_BATCH_BYTES);
        }
    }
    assert_eq!(total, 512 * 512);
    assert_eq!(max_page_rows, MAX_BATCH_ROWS);
    assert!(pages > 1);

    let result = execute_ok(
        &*connection,
        owner,
        "SELECT zeroblob(1048576)",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get(0), Some(&Value::Bytes(vec![0; 1024 * 1024])));

    let result = execute_ok(
        &*connection,
        owner,
        "SELECT zeroblob(1048577)",
        Parameters::None,
    )
    .await;
    let QueryResult::Rows(mut rows) = result else {
        panic!("expected rows");
    };
    assert_eq!(
        rows.next_page().await.unwrap_err(),
        Error::ResourceExhausted
    );

    execute_ok(
        &*connection,
        owner,
        "CREATE TABLE texts (value TEXT)",
        Parameters::None,
    )
    .await;
    let text = Value::Text("x".repeat(600 * 1024));
    execute_ok(
        &*connection,
        owner,
        "INSERT INTO texts VALUES (?), (?)",
        Parameters::positional(vec![text.clone(), text]).unwrap(),
    )
    .await;
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT value FROM texts",
        Parameters::None,
    )
    .await;
    let QueryResult::Rows(mut rows) = result else {
        panic!("expected rows");
    };
    while let Some(page) = rows.next_page().await.unwrap() {
        assert_eq!(page.len(), 1);
        assert_eq!(
            page.rows()[0].get(0).map(Value::encoded_len),
            Some(600 * 1024)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_cancels_running_statements_and_recovers() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let owner = owner(1);
    let connection = connect(&provider, &profile, owner).await.unwrap();
    long_numbers(&*connection, owner).await;
    let shared: Arc<dyn DatabaseConnection> = Arc::from(connection);

    let control = QueryControl::new();
    let task = spawn_long(
        shared.clone(),
        owner,
        LONG_INSERT,
        control.clone(),
        Instant::now() + WAIT,
        Arc::new(AtomicBool::new(false)),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    control.cancel();
    let result = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("cancellation did not stop the query")
        .unwrap();
    assert_eq!(result.unwrap_err(), Error::Cancelled);
    recover(&*shared, owner).await;
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    shared.close(request).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_honors_request_cancellation_and_deadlines() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let owner = owner(1);
    let connection = connect(&provider, &profile, owner).await.unwrap();
    long_numbers(&*connection, owner).await;
    let shared: Arc<dyn DatabaseConnection> = Arc::from(connection);

    let cancelled = Arc::new(AtomicBool::new(false));
    let task = spawn_long(
        shared.clone(),
        owner,
        LONG_INSERT,
        QueryControl::new(),
        Instant::now() + WAIT,
        cancelled.clone(),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancelled.store(true, Ordering::Release);
    let result = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("request cancellation did not stop the query")
        .unwrap();
    assert_eq!(result.unwrap_err(), Error::Cancelled);
    recover(&*shared, owner).await;

    let task = spawn_long(
        shared.clone(),
        owner,
        LONG_INSERT,
        QueryControl::new(),
        Instant::now() + Duration::from_millis(50),
        Arc::new(AtomicBool::new(false)),
    );
    let result = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("deadline did not stop the query")
        .unwrap();
    assert_eq!(result.unwrap_err(), Error::DeadlineExceeded);
    recover(&*shared, owner).await;

    let control = QueryControl::new();
    control.cancel();
    assert_eq!(
        execute(&*shared, owner, "SELECT 1", Parameters::None, &control)
            .await
            .unwrap_err(),
        Error::Cancelled
    );
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    shared.close(request).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_cancels_streaming_results_and_rejects_concurrent_queries() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let owner = owner(1);
    let connection = connect(&provider, &profile, owner).await.unwrap();
    long_numbers(&*connection, owner).await;
    let shared: Arc<dyn DatabaseConnection> = Arc::from(connection);

    let control = QueryControl::new();
    let result = execute(&*shared, owner, LONG_SELECT, Parameters::None, &control)
        .await
        .unwrap();
    let QueryResult::Rows(mut rows) = result else {
        panic!("expected rows");
    };
    let first = rows.next_page().await.unwrap().unwrap();
    assert!(!first.is_empty());
    control.cancel();
    assert_eq!(rows.next_page().await.unwrap_err(), Error::Cancelled);
    drop(rows);
    recover(&*shared, owner).await;

    let long_control = QueryControl::new();
    let task = spawn_long(
        shared.clone(),
        owner,
        LONG_INSERT,
        long_control.clone(),
        Instant::now() + WAIT,
        Arc::new(AtomicBool::new(false)),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = execute_sql(&*shared, owner, "SELECT 1", Parameters::None).await;
    assert_eq!(second.unwrap_err(), Error::ResourceExhausted);
    long_control.cancel();
    let result = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("cancellation did not stop the concurrent query")
        .unwrap();
    assert_eq!(result.unwrap_err(), Error::Cancelled);
    recover(&*shared, owner).await;
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    shared.close(request).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_file_lifecycle_read_only_and_reopen() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let owner = owner(1);
    let directory = tempdir().unwrap();
    let path = directory.path().join("fixture.sqlite");

    let connection = connect(&provider, &file_profile(&path, false, true), owner)
        .await
        .unwrap();
    execute_ok(
        &*connection,
        owner,
        "CREATE TABLE notes (value TEXT)",
        Parameters::None,
    )
    .await;
    execute_ok(
        &*connection,
        owner,
        "INSERT INTO notes VALUES (?)",
        Parameters::positional(vec![Value::Text("kept".into())]).unwrap(),
    )
    .await;
    let never = || false;
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    connection.close(request).await.unwrap();

    let connection = connect(&provider, &file_profile(&path, false, false), owner)
        .await
        .unwrap();
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT value FROM notes",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows[0].get(0), Some(&Value::Text("kept".into())));
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    connection.close(request).await.unwrap();

    let connection = connect(&provider, &file_profile(&path, true, false), owner)
        .await
        .unwrap();
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT value FROM notes",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows.len(), 1);
    let _ = execute_sql(
        &*connection,
        owner,
        "PRAGMA query_only = OFF",
        Parameters::None,
    )
    .await;
    assert_eq!(
        execute_sql(
            &*connection,
            owner,
            "INSERT INTO notes VALUES (?)",
            Parameters::positional(vec![Value::Text("blocked".into())]).unwrap(),
        )
        .await
        .unwrap_err(),
        Error::PermissionDenied
    );
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    connection.close(request).await.unwrap();
    let request = RequestContext::new(owner, Instant::now() + WAIT, &never);
    connection.close(request).await.unwrap();

    let missing = directory.path().join("missing.sqlite");
    assert_eq!(
        connect_error(&provider, &file_profile(&missing, false, false), owner).await,
        Error::NotFound
    );
    assert_eq!(
        connect_error(
            &provider,
            &file_profile(directory.path(), false, true),
            owner
        )
        .await,
        Error::InvalidInput
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_keeps_transaction_state_on_one_connection() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let owner = owner(1);
    let connection = connect(&provider, &profile, owner).await.unwrap();
    execute_ok(
        &*connection,
        owner,
        "CREATE TABLE items (value TEXT)",
        Parameters::None,
    )
    .await;

    execute_ok(&*connection, owner, "BEGIN", Parameters::None).await;
    execute_ok(
        &*connection,
        owner,
        "INSERT INTO items VALUES (?)",
        Parameters::positional(vec![Value::Text("rolled back".into())]).unwrap(),
    )
    .await;
    execute_ok(&*connection, owner, "ROLLBACK", Parameters::None).await;
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT count(*) FROM items",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(0)));

    execute_ok(&*connection, owner, "BEGIN", Parameters::None).await;
    execute_ok(
        &*connection,
        owner,
        "INSERT INTO items VALUES (?)",
        Parameters::positional(vec![Value::Text("committed".into())]).unwrap(),
    )
    .await;
    execute_ok(&*connection, owner, "COMMIT", Parameters::None).await;
    let result = execute_ok(
        &*connection,
        owner,
        "SELECT count(*) FROM items",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(1)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_rejects_cross_owner_and_invalid_bindings() {
    let runtime = tokio::runtime::Handle::current();
    let provider = SqliteProvider::new(runtime);
    let profile = memory_profile();
    let account = owner(1);
    let connection = connect(&provider, &profile, account).await.unwrap();

    let control = QueryControl::new();
    assert_eq!(
        execute(
            &*connection,
            owner(2),
            "SELECT 1",
            Parameters::None,
            &control
        )
        .await
        .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        execute(
            &*connection,
            account,
            "SELECT ?",
            Parameters::None,
            &control
        )
        .await
        .unwrap_err(),
        Error::InvalidInput
    );
    assert_eq!(
        execute(
            &*connection,
            account,
            "SELECT ?",
            Parameters::positional(vec![Value::Integer(1), Value::Integer(2)]).unwrap(),
            &control
        )
        .await
        .unwrap_err(),
        Error::InvalidInput
    );
    assert_eq!(
        execute(
            &*connection,
            account,
            "SELECT :name",
            Parameters::named([("other".into(), Value::Integer(1))]).unwrap(),
            &control
        )
        .await
        .unwrap_err(),
        Error::InvalidInput
    );
    assert_eq!(
        execute(
            &*connection,
            account,
            "SELECT 1; SELECT 2",
            Parameters::None,
            &control
        )
        .await
        .unwrap_err(),
        Error::Unsupported
    );

    let postgres = DatabaseProfile::new(
        ConnectionId::new(3).unwrap(),
        "Remote",
        DatabaseEngine::PostgreSql,
        DatabaseEndpoint::network(
            "db.example",
            std::num::NonZeroU16::new(5432).unwrap(),
            termera_databases::DatabaseTls::Required,
        )
        .unwrap(),
        "app",
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        connect_error(&provider, &postgres, account).await,
        Error::Unsupported
    );
    let secret = SecretBytes::new(b"unused".to_vec()).unwrap();
    let never = || false;
    let request = RequestContext::new(account, Instant::now() + WAIT, &never);
    let error = match provider.connect(request, &profile, Some(&secret)).await {
        Ok(_) => panic!("a SQLite profile cannot accept a credential"),
        Err(error) => error,
    };
    assert_eq!(error, Error::InvalidInput);
    let request = RequestContext::new(account, Instant::now(), &never);
    let error = match provider.connect(request, &profile, None).await {
        Ok(_) => panic!("an expired request must not open a connection"),
        Err(error) => error,
    };
    assert_eq!(error, Error::DeadlineExceeded);

    let result = execute_ok(&*connection, account, "SELECT 1 AS one", Parameters::None).await;
    let QueryResult::Rows(rows) = result else {
        panic!("expected rows");
    };
    assert_eq!(rows.columns(), &[Column::new("one", None).unwrap()]);
}
