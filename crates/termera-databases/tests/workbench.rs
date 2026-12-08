// SPDX-License-Identifier: GPL-3.0-only

//! End-to-end workbench services over the bundled SQLite provider.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use termera_databases::{
    CsvExportOptions, CsvImportOptions, DatabaseConnection, DatabaseEndpoint, DatabaseEngine,
    DatabaseProfile, DatabaseProvider, JsonExportOptions, Parameters, Query, QueryControl,
    QueryResult, ResultGrid, Row, RowDelete, RowInsert, RowMutation, RowSet, RowUpdate,
    SchemaNavigator, SchemaNodeKind, SchemaOptions, SchemaPath, SqlTable, SqliteProvider,
    Transaction, Value, export_csv, export_json, import_csv,
};
use termera_domain::{ConnectionId, Error, Owner, RequestContext, TenantId, UserId};

const WAIT: Duration = Duration::from_secs(30);

fn owner() -> Owner {
    Owner {
        tenant_id: TenantId::new(1).unwrap(),
        user_id: UserId::new(1).unwrap(),
    }
}

fn memory_profile() -> DatabaseProfile {
    DatabaseProfile::new(
        ConnectionId::new(1).unwrap(),
        "Workbench",
        DatabaseEngine::Sqlite,
        DatabaseEndpoint::sqlite_memory(),
        "",
        None,
        None,
    )
    .unwrap()
}

async fn connect() -> Box<dyn DatabaseConnection> {
    let provider = SqliteProvider::new(tokio::runtime::Handle::current());
    let never = || false;
    let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);
    provider
        .connect(request, &memory_profile(), None)
        .await
        .unwrap()
}

async fn execute_sql(
    connection: &dyn DatabaseConnection,
    sql: &str,
    parameters: Parameters,
) -> Result<QueryResult, Error> {
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);
    let query = Query::new(sql, parameters)?;
    connection.execute(request, query, &control).await
}

async fn execute_ok(
    connection: &dyn DatabaseConnection,
    sql: &str,
    parameters: Parameters,
) -> QueryResult {
    execute_sql(connection, sql, parameters)
        .await
        .unwrap_or_else(|error| panic!("{sql} failed: {error:?}"))
}

async fn collect_rows(mut rows: RowSet) -> Vec<Row> {
    let mut collected = Vec::new();
    while let Some(page) = rows.next_page().await.unwrap() {
        collected.extend(page.into_rows());
    }
    collected
}

async fn count(connection: &dyn DatabaseConnection, table: &str) -> i64 {
    let result = execute_ok(
        connection,
        &format!("SELECT COUNT(*) FROM {table}"),
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    match rows.first().and_then(|row| row.get(0)) {
        Some(Value::Integer(value)) => *value,
        other => panic!("unexpected count: {other:?}"),
    }
}

async fn create_edit_table(connection: &dyn DatabaseConnection) {
    execute_ok(
        connection,
        "CREATE TABLE items (\
            id INTEGER PRIMARY KEY, name TEXT NOT NULL, version INTEGER NOT NULL)",
        Parameters::None,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workbench_schema_navigation_lists_sqlite_objects() {
    let connection = connect().await;
    create_edit_table(&*connection).await;
    execute_ok(
        &*connection,
        "CREATE INDEX items_name ON items(name)",
        Parameters::None,
    )
    .await;

    let navigator = SchemaNavigator::new(&*connection, DatabaseEngine::Sqlite).unwrap();
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);

    let root = navigator
        .list(request, &control, &SchemaPath::root())
        .await
        .unwrap();
    assert!(!root.is_truncated());
    let database = root
        .nodes()
        .iter()
        .find(|node| node.name() == "main")
        .expect("main database");
    assert_eq!(database.kind(), SchemaNodeKind::Database);
    assert!(database.has_children());

    let database_path = SchemaPath::root()
        .push(SchemaNodeKind::Database, "main")
        .unwrap();
    let tables = navigator
        .list(request, &control, &database_path)
        .await
        .unwrap();
    let table = tables
        .nodes()
        .iter()
        .find(|node| node.name() == "items")
        .expect("items table");
    assert_eq!(table.kind(), SchemaNodeKind::Table);
    assert!(table.has_children());

    let table_path = database_path.push(SchemaNodeKind::Table, "items").unwrap();
    let children = navigator
        .list(request, &control, &table_path)
        .await
        .unwrap();
    let column_names = children
        .nodes()
        .iter()
        .filter(|node| node.kind() == SchemaNodeKind::Column)
        .map(|node| node.name())
        .collect::<Vec<_>>();
    assert_eq!(column_names, vec!["id", "name", "version"]);
    assert!(
        children
            .nodes()
            .iter()
            .any(|node| node.kind() == SchemaNodeKind::Index && node.name() == "items_name")
    );
    assert!(
        children
            .nodes()
            .iter()
            .find(|node| node.name() == "id")
            .and_then(|node| node.detail())
            .is_some_and(|detail| detail.contains("primary key"))
    );

    let wrong = database_path.push(SchemaNodeKind::Schema, "items").unwrap();
    assert_eq!(
        navigator.list(request, &control, &wrong).await.unwrap_err(),
        Error::InvalidInput
    );
    let system_navigator = navigator.with_options(SchemaOptions::with_system_objects(true));
    assert!(
        !system_navigator
            .list(request, &control, &SchemaPath::root())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workbench_transaction_commits_and_rolls_back() {
    let connection = connect().await;
    create_edit_table(&*connection).await;
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);

    let transaction = Transaction::begin(&*connection, request, &control)
        .await
        .unwrap();
    transaction
        .execute(
            request,
            &control,
            Query::new(
                "INSERT INTO items (id, name, version) VALUES (?, ?, ?)",
                Parameters::positional(vec![
                    Value::Integer(1),
                    Value::Text("rolled back".into()),
                    Value::Integer(1),
                ])
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    transaction.rollback(request, &control).await.unwrap();
    assert_eq!(count(&*connection, "items").await, 0);

    let transaction = Transaction::begin(&*connection, request, &control)
        .await
        .unwrap();
    transaction
        .execute(
            request,
            &control,
            Query::new(
                "INSERT INTO items (id, name, version) VALUES (?, ?, ?)",
                Parameters::positional(vec![
                    Value::Integer(2),
                    Value::Text("committed".into()),
                    Value::Integer(1),
                ])
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    transaction.commit(request, &control).await.unwrap();
    assert_eq!(count(&*connection, "items").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workbench_safe_row_editing_uses_optimistic_concurrency() {
    let connection = connect().await;
    create_edit_table(&*connection).await;
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(), Instant::now() + WAIT, &never);
    let table = SqlTable::new("items").unwrap();

    let insert = RowMutation::Insert(
        RowInsert::new(
            table.clone(),
            [
                ("id".to_owned(), Value::Integer(1)),
                ("name".to_owned(), Value::Text("alpha".into())),
                ("version".to_owned(), Value::Integer(1)),
            ],
        )
        .unwrap(),
    );
    let outcome = insert
        .apply(
            &*connection,
            DatabaseEngine::Sqlite,
            false,
            request,
            &control,
        )
        .await
        .unwrap();
    assert_eq!(outcome.affected_rows(), 1);
    assert!(!outcome.preview().requires_confirmation());

    let update = RowMutation::Update(
        RowUpdate::new(
            table.clone(),
            [("id".to_owned(), Value::Integer(1))],
            [
                ("name".to_owned(), Value::Text("beta".into())),
                ("version".to_owned(), Value::Integer(2)),
            ],
        )
        .unwrap()
        .with_version("version", Value::Integer(1))
        .unwrap(),
    );
    update
        .apply(
            &*connection,
            DatabaseEngine::Sqlite,
            false,
            request,
            &control,
        )
        .await
        .unwrap();
    let result = execute_ok(
        &*connection,
        "SELECT name FROM items WHERE id = 1",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows[0].get(0), Some(&Value::Text("beta".into())));

    let stale = RowMutation::Update(
        RowUpdate::new(
            table.clone(),
            [("id".to_owned(), Value::Integer(1))],
            [("name".to_owned(), Value::Text("gamma".into()))],
        )
        .unwrap()
        .with_version("version", Value::Integer(1))
        .unwrap(),
    );
    assert_eq!(
        stale
            .apply(
                &*connection,
                DatabaseEngine::Sqlite,
                false,
                request,
                &control
            )
            .await
            .unwrap_err(),
        Error::SourceChanged
    );

    let stale_delete = RowMutation::Delete(
        RowDelete::new(table.clone(), [("id".to_owned(), Value::Integer(1))])
            .unwrap()
            .with_version("version", Value::Integer(1))
            .unwrap(),
    );
    assert_eq!(
        stale_delete
            .apply(
                &*connection,
                DatabaseEngine::Sqlite,
                false,
                request,
                &control
            )
            .await
            .unwrap_err(),
        Error::SourceChanged
    );
    let delete = RowMutation::Delete(
        RowDelete::new(table, [("id".to_owned(), Value::Integer(1))])
            .unwrap()
            .with_version("version", Value::Integer(2))
            .unwrap(),
    );
    let outcome = delete
        .apply(
            &*connection,
            DatabaseEngine::Sqlite,
            false,
            request,
            &control,
        )
        .await
        .unwrap();
    assert_eq!(outcome.affected_rows(), 1);
    assert_eq!(count(&*connection, "items").await, 0);

    assert_eq!(
        RowDelete::new(SqlTable::new("items").unwrap(), Vec::new()),
        Err(Error::InvalidInput)
    );
    let read_only_insert = RowMutation::Insert(
        RowInsert::new(
            SqlTable::new("items").unwrap(),
            [("id".to_owned(), Value::Integer(2))],
        )
        .unwrap(),
    );
    assert_eq!(
        read_only_insert
            .apply(
                &*connection,
                DatabaseEngine::Sqlite,
                true,
                request,
                &control
            )
            .await
            .unwrap_err(),
        Error::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workbench_result_grid_and_transfer_are_bounded_and_round_trip() {
    let connection = connect().await;
    execute_ok(
        &*connection,
        "CREATE TABLE numbers (value INTEGER)",
        Parameters::None,
    )
    .await;
    let placeholders = std::iter::repeat_n("(?)", 300)
        .collect::<Vec<_>>()
        .join(",");
    let values = (0..300).map(Value::Integer).collect();
    execute_ok(
        &*connection,
        &format!("INSERT INTO numbers VALUES {placeholders}"),
        Parameters::positional(values).unwrap(),
    )
    .await;

    let never = || false;
    let result = execute_ok(
        &*connection,
        "SELECT value FROM numbers ORDER BY value",
        Parameters::None,
    )
    .await;
    let mut grid = ResultGrid::new(result.into_rows().unwrap());
    assert_eq!(grid.columns()[0].name(), "value");
    assert!(grid.load_next().await.unwrap().is_some());
    assert_eq!(grid.loaded_rows(), 256);
    assert!(!grid.is_done());
    assert!(grid.load_next().await.unwrap().is_some());
    assert_eq!(grid.loaded_rows(), 300);
    assert!(grid.is_done());
    assert!(!grid.is_truncated());
    assert_eq!(
        grid.window(0, 2).unwrap().rows()[1].get(0),
        Some(&Value::Integer(1))
    );
    assert_eq!(
        grid.window(298, 5).unwrap().rows()[1].get(0),
        Some(&Value::Integer(299))
    );

    let result = execute_ok(
        &*connection,
        "SELECT value FROM numbers ORDER BY value",
        Parameters::None,
    )
    .await;
    let mut csv = Vec::new();
    let summary = export_csv(
        result.into_rows().unwrap(),
        &CsvExportOptions::default(),
        |chunk| {
            csv.extend_from_slice(chunk);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(summary.rows(), 300);
    let csv = String::from_utf8(csv).unwrap();
    assert!(csv.starts_with("value\n0\n1\n"));
    assert_eq!(csv.lines().count(), 301);

    let result = execute_ok(
        &*connection,
        "SELECT value FROM numbers ORDER BY value LIMIT 2",
        Parameters::None,
    )
    .await;
    let mut json = Vec::new();
    let summary = export_json(
        result.into_rows().unwrap(),
        &JsonExportOptions::default(),
        |chunk| {
            json.extend_from_slice(chunk);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(summary.rows(), 2);
    let document: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(document["columns"], serde_json::json!(["value"]));
    assert_eq!(document["rows"], serde_json::json!([[0], [1]]));

    execute_ok(
        &*connection,
        "CREATE TABLE imported (\
            id INTEGER PRIMARY KEY, name TEXT NOT NULL, version INTEGER NOT NULL)",
        Parameters::None,
    )
    .await;
    let csv = "id,name,version\n1,alpha,1\n2,\"be,ta\",2\n";
    let summary = import_csv(
        &*connection,
        false,
        &SqlTable::new("imported").unwrap(),
        csv,
        &CsvImportOptions::default(),
        RequestContext::new(owner(), Instant::now() + WAIT, &never),
        &QueryControl::new(),
    )
    .await
    .unwrap();
    assert_eq!(summary.rows(), 2);
    assert_eq!(summary.batches(), 1);
    assert_eq!(count(&*connection, "imported").await, 2);
    let result = execute_ok(
        &*connection,
        "SELECT name FROM imported WHERE id = 2",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(result.into_rows().unwrap()).await;
    assert_eq!(rows[0].get(0), Some(&Value::Text("be,ta".into())));

    execute_ok(
        &*connection,
        "CREATE TABLE imported_failure (name TEXT NOT NULL)",
        Parameters::None,
    )
    .await;
    let invalid = "name\nok\n\\N\n";
    let error = import_csv(
        &*connection,
        false,
        &SqlTable::new("imported_failure").unwrap(),
        invalid,
        &CsvImportOptions::default(),
        RequestContext::new(owner(), Instant::now() + WAIT, &never),
        &QueryControl::new(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Conflict | Error::InvalidInput));
    assert_eq!(count(&*connection, "imported_failure").await, 0);
}
