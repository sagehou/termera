// SPDX-License-Identifier: GPL-3.0-only

//! Hosted integration checks for the Redis, MongoDB, Elasticsearch and rqlite
//! adapters.
//!
//! The Database providers workflow starts one engine per job and exports the
//! matching `TERMERA_TEST_*` settings:
//!
//! - `TERMERA_TEST_REDIS_{HOST,PORT,DATABASE,USER,PASSWORD,TLS_ROOT}`
//! - `TERMERA_TEST_MONGODB_{...}`
//! - `TERMERA_TEST_ELASTICSEARCH_{...}`
//! - `TERMERA_TEST_RQLITE_{...}`

use std::{
    env,
    io::Read,
    net::TcpListener,
    num::NonZeroU16,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_databases::{
    DatabaseConnection, DatabaseEndpoint, DatabaseEngine, DatabaseProfile, DatabaseProvider,
    DatabaseTls, ElasticsearchProvider, MAX_BATCH_ROWS, MongoProvider, Parameters, Query,
    QueryControl, QueryResult, RedisProvider, Row, RowSet, RqliteProvider, Value,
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
        let username = env::var(variable("USER"))
            .ok()
            .filter(|value| !value.is_empty());
        let secret = env::var(variable("PASSWORD"))
            .ok()
            .filter(|value| !value.is_empty());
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

    fn profile(&self, read_only: bool, tls: DatabaseTls) -> DatabaseProfile {
        let endpoint = DatabaseEndpoint::network(
            self.host.as_str(),
            NonZeroU16::new(self.port).expect("non-zero test port"),
            tls,
        )
        .expect("valid test endpoint");
        let profile = DatabaseProfile::new(
            ConnectionId::new(1).unwrap(),
            "Engine test",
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
    let startup = Instant::now() + WAIT;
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

async fn recover(connection: &dyn DatabaseConnection, probe: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match execute(connection, owner(1), probe, Parameters::None).await {
            Ok(result) => {
                drain(result).await;
                return;
            }
            Err(Error::ResourceExhausted | Error::Unavailable | Error::DeadlineExceeded)
                if Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("connection did not recover: {error:?}"),
        }
    }
}

async fn ownership_and_close(provider: &dyn DatabaseProvider, server: &TestServer, probe: &str) {
    let connection = connect(provider, server, false, DatabaseTls::Disabled).await;
    assert_eq!(
        execute(connection.as_ref(), owner(2), probe, Parameters::None)
            .await
            .err(),
        Some(Error::NotFound)
    );
    let never = || false;
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    connection.close(request).await.expect("close connection");
    assert_eq!(
        execute(connection.as_ref(), owner(1), probe, Parameters::None)
            .await
            .err(),
        Some(Error::Unavailable)
    );
}

fn tls_root_validation(server: &TestServer) {
    let mut profile = server.profile(false, DatabaseTls::Disabled);
    assert!(
        profile
            .clone()
            .with_tls_root("/tmp/termera-ca.pem")
            .is_err()
    );
    profile = server.profile(false, DatabaseTls::Required);
    assert_eq!(
        profile.with_tls_root("relative-ca.pem").err(),
        Some(Error::InvalidInput)
    );
}

fn provider_runtime() -> tokio::runtime::Handle {
    tokio::runtime::Handle::current()
}

/// HTTP fixture that accepts one request, records that its headers arrived,
/// and then never writes a response. It makes cancellation deterministic
/// without depending on cluster health or a fixed sleep race.
struct HangingHttp {
    port: u16,
    started: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl HangingHttp {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind hanging HTTP fixture");
        let port = listener.local_addr().expect("fixture address").port();
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept hanging HTTP request");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(read) => {
                        request.extend_from_slice(&buffer[..read]);
                        if request.windows(4).any(|window| window == &b"\r\n\r\n"[..]) {
                            flag.store(true, Ordering::Release);
                            break;
                        }
                    }
                    Err(_) => return,
                }
            }
            // Hold the connection open without a response. The adapter's
            // cancellation path drops the request and closes the socket.
            let _ = stream.read(&mut buffer);
        });
        Self {
            port,
            started,
            worker: Some(worker),
        }
    }

    fn join(mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// MongoDB reports a missing namespace only for a clean or already-cleaned
/// collection. Any other drop failure remains a test failure; `execute_ok`
/// keeps its strict success assertion everywhere else.
async fn drop_mongo_collection(connection: &dyn DatabaseConnection, collection: &str) {
    let command = format!(r#"{{"drop":"{collection}"}}"#);
    match execute(connection, owner(1), &command, Parameters::None).await {
        Ok(result) => drain(result).await,
        Err(Error::NotFound) => {}
        Err(error) => panic!("drop {collection} failed: {error:?}"),
    }
}

async fn run_redis_suite(server: &TestServer, provider: Arc<dyn DatabaseProvider>) {
    let connection = connect(provider.as_ref(), server, false, DatabaseTls::Disabled).await;

    let ping = execute_ok(connection.as_ref(), "PING", Parameters::None).await;
    let rows = collect_rows(ping.into_rows().expect("PING rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Text("PONG".into())));

    execute_ok(
        connection.as_ref(),
        "SET termera:engine:key alpha",
        Parameters::None,
    )
    .await;
    let get = execute_ok(
        connection.as_ref(),
        "GET termera:engine:key",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(get.into_rows().expect("GET rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Text("alpha".into())));
    let deleted = execute_ok(
        connection.as_ref(),
        "DEL termera:engine:key",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(deleted.into_rows().expect("DEL rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(1)));

    let bound = Query::new(
        "GET termera:engine:key",
        Parameters::positional(vec![Value::Integer(1)]).unwrap(),
    )
    .unwrap();
    let never = || false;
    let control = QueryControl::new();
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    assert_eq!(
        connection.execute(request, bound, &control).await.err(),
        Some(Error::Unsupported)
    );

    let read_only = connect(provider.as_ref(), server, true, DatabaseTls::Disabled).await;
    assert_eq!(
        execute(
            read_only.as_ref(),
            owner(1),
            "SET termera:engine:key forbidden",
            Parameters::None,
        )
        .await
        .err(),
        Some(Error::PermissionDenied)
    );
    let read = execute_ok(
        read_only.as_ref(),
        "GET termera:engine:missing",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(read.into_rows().expect("GET rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Null));

    let mut command = String::from("RPUSH termera:engine:list");
    for index in 0..600 {
        command.push_str(&format!(" value{index}"));
    }
    drain(execute_ok(connection.as_ref(), &command, Parameters::None).await).await;
    let listed = execute_ok(
        connection.as_ref(),
        "LRANGE termera:engine:list 0 -1",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(listed.into_rows().expect("LRANGE rows")).await;
    assert_eq!(rows.len(), 600);
    drain(
        execute_ok(
            connection.as_ref(),
            "DEL termera:engine:list",
            Parameters::None,
        )
        .await,
    )
    .await;

    let control = QueryControl::new();
    let cancel = control.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    });
    let never = || false;
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    let query = Query::new("BLPOP termera:engine:blocked 30", Parameters::None).unwrap();
    match connection.execute(request, query, &control).await {
        Ok(result) => {
            let mut rows = result.into_rows().expect("BLPOP rows");
            assert_eq!(rows.next_page().await.err(), Some(Error::Cancelled));
        }
        Err(error) => assert_eq!(error, Error::Cancelled),
    }
    handle.await.unwrap();
    recover(connection.as_ref(), "PING").await;

    ownership_and_close(provider.as_ref(), server, "PING").await;
    tls_root_validation(server);
}

async fn run_mongodb_suite(server: &TestServer, provider: Arc<dyn DatabaseProvider>) {
    let connection = connect(provider.as_ref(), server, false, DatabaseTls::Disabled).await;

    let ping = execute_ok(connection.as_ref(), r#"{"ping":1}"#, Parameters::None).await;
    assert_eq!(affected(ping), 0);

    drop_mongo_collection(connection.as_ref(), "termera_engine_items").await;
    let cleanup_insert = execute_ok(
        connection.as_ref(),
        r#"{"insert":"termera_engine_items","documents":[{"_id":99,"name":"cleanup"}]}"#,
        Parameters::None,
    )
    .await;
    assert_eq!(affected(cleanup_insert), 1);
    drop_mongo_collection(connection.as_ref(), "termera_engine_items").await;
    drop_mongo_collection(connection.as_ref(), "termera_engine_items").await;
    let inserted = execute_ok(
        connection.as_ref(),
        r#"{"insert":"termera_engine_items","documents":[{"_id":1,"name":"alpha","value":7}]}"#,
        Parameters::None,
    )
    .await;
    assert_eq!(affected(inserted), 1);

    let found = execute_ok(
        connection.as_ref(),
        r#"{"find":"termera_engine_items","filter":{"_id":1}}"#,
        Parameters::None,
    )
    .await;
    let rows = collect_rows(found.into_rows().expect("find rows")).await;
    assert_eq!(rows.len(), 1);
    assert!(
        matches!(rows[0].get(1), Some(Value::Text(text)) if text.contains("alpha")),
        "unexpected document: {:?}",
        rows[0].get(1)
    );

    let counted = execute_ok(
        connection.as_ref(),
        r#"{"count":"termera_engine_items"}"#,
        Parameters::None,
    )
    .await;
    let rows = collect_rows(counted.into_rows().expect("count rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(1)));

    let updated = execute_ok(
        connection.as_ref(),
        r#"{"update":"termera_engine_items","updates":[{"q":{"_id":1},"u":{"$set":{"name":"beta"}}}]}"#,
        Parameters::None,
    )
    .await;
    assert_eq!(affected(updated), 1);

    let duplicate = execute(
        connection.as_ref(),
        owner(1),
        r#"{"insert":"termera_engine_items","documents":[{"_id":1}]}"#,
        Parameters::None,
    )
    .await;
    assert_eq!(duplicate.err(), Some(Error::Conflict));

    let malformed = execute(
        connection.as_ref(),
        owner(1),
        r#"{"find":"termera_engine_items""#,
        Parameters::None,
    )
    .await;
    assert_eq!(malformed.err(), Some(Error::InvalidInput));

    let read_only = connect(provider.as_ref(), server, true, DatabaseTls::Disabled).await;
    assert_eq!(
        execute(
            read_only.as_ref(),
            owner(1),
            r#"{"insert":"termera_engine_items","documents":[{"_id":2}]}"#,
            Parameters::None,
        )
        .await
        .err(),
        Some(Error::PermissionDenied)
    );
    let found = execute_ok(
        read_only.as_ref(),
        r#"{"find":"termera_engine_items","filter":{}}"#,
        Parameters::None,
    )
    .await;
    drain(found).await;

    let documents = (0..600)
        .map(|index| format!(r#"{{"_id":{},"name":"row{}"}}"#, index + 10, index))
        .collect::<Vec<_>>()
        .join(",");
    let inserted = execute_ok(
        connection.as_ref(),
        &format!(r#"{{"insert":"termera_engine_items","documents":[{documents}]}}"#),
        Parameters::None,
    )
    .await;
    assert_eq!(affected(inserted), 600);
    let found = execute_ok(
        connection.as_ref(),
        r#"{"find":"termera_engine_items","filter":{},"batchSize":100}"#,
        Parameters::None,
    )
    .await;
    let rows = collect_rows(found.into_rows().expect("stream rows")).await;
    assert_eq!(rows.len(), 601);

    let control = QueryControl::new();
    let cancel = control.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    });
    let never = || false;
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    let query = Query::new(
        r#"{"find":"termera_engine_items","filter":{"$where":"function() { var x = 0; for (var i = 0; i < 5000000000; i++) { x += i; } return true; }"}}"#,
        Parameters::None,
    )
    .unwrap();
    match connection.execute(request, query, &control).await {
        Ok(result) => {
            let mut rows = result.into_rows().expect("slow find rows");
            assert_eq!(rows.next_page().await.err(), Some(Error::Cancelled));
        }
        Err(error) => assert_eq!(error, Error::Cancelled),
    }
    handle.await.unwrap();
    recover(connection.as_ref(), r#"{"ping":1}"#).await;

    ownership_and_close(provider.as_ref(), server, r#"{"ping":1}"#).await;
    tls_root_validation(server);
}

async fn run_elasticsearch_suite(server: &TestServer, provider: Arc<dyn DatabaseProvider>) {
    let connection = connect(provider.as_ref(), server, false, DatabaseTls::Disabled).await;
    recover(connection.as_ref(), "GET /_cluster/health").await;
    let index = "termera-engine-items";
    let _ = execute(
        connection.as_ref(),
        owner(1),
        &format!("DELETE /{index}"),
        Parameters::None,
    )
    .await;
    execute_ok(
        connection.as_ref(),
        &format!(
            "PUT /{index}\n{{\"settings\":{{\"number_of_shards\":1,\"number_of_replicas\":0}}}}"
        ),
        Parameters::None,
    )
    .await;
    execute_ok(
        connection.as_ref(),
        &format!("PUT /{index}/_doc/1\n{{\"name\":\"alpha\",\"value\":7}}"),
        Parameters::None,
    )
    .await;
    execute_ok(
        connection.as_ref(),
        &format!("POST /{index}/_refresh"),
        Parameters::None,
    )
    .await;
    let searched = execute_ok(
        connection.as_ref(),
        &format!("POST /{index}/_search\n{{\"query\":{{\"match_all\":{{}}}}}}"),
        Parameters::None,
    )
    .await;
    let rows = collect_rows(searched.into_rows().expect("search rows")).await;
    assert_eq!(rows.len(), 1);
    assert!(
        matches!(rows[0].get(3), Some(Value::Text(source)) if source.contains("alpha")),
        "unexpected source: {:?}",
        rows[0].get(3)
    );

    let counted = execute_ok(
        connection.as_ref(),
        &format!("GET /{index}/_count"),
        Parameters::None,
    )
    .await;
    let rows = collect_rows(counted.into_rows().expect("count rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(1)));

    let documents = (0..600)
        .map(|value| {
            format!(
                "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"row{value}\"}}}}\n{{\"name\":\"row{value}\",\"value\":{value}}}"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    execute_ok(
        connection.as_ref(),
        &format!("POST /_bulk\n{documents}\n"),
        Parameters::None,
    )
    .await;
    execute_ok(
        connection.as_ref(),
        &format!("POST /{index}/_refresh"),
        Parameters::None,
    )
    .await;
    let searched = execute_ok(
        connection.as_ref(),
        &format!("POST /{index}/_search\n{{\"size\":601,\"query\":{{\"match_all\":{{}}}}}}"),
        Parameters::None,
    )
    .await;
    let rows = collect_rows(searched.into_rows().expect("stream rows")).await;
    assert_eq!(rows.len(), 601);

    let read_only = connect(provider.as_ref(), server, true, DatabaseTls::Disabled).await;
    let searched = execute_ok(
        read_only.as_ref(),
        &format!("POST /{index}/_search"),
        Parameters::None,
    )
    .await;
    drain(searched).await;
    assert_eq!(
        execute(
            read_only.as_ref(),
            owner(1),
            &format!("PUT /{index}/_doc/2\n{{\"name\":\"forbidden\"}}"),
            Parameters::None,
        )
        .await
        .err(),
        Some(Error::PermissionDenied)
    );

    ownership_and_close(provider.as_ref(), server, &format!("POST /{index}/_search")).await;
    tls_root_validation(server);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elasticsearch_cancels_an_inflight_request() {
    let fixture = HangingHttp::start();
    let server = TestServer {
        engine: DatabaseEngine::Elasticsearch,
        host: "127.0.0.1".into(),
        port: fixture.port,
        database: "termera-engine".into(),
        username: None,
        secret: None,
        tls_root: None,
    };
    let provider = ElasticsearchProvider::new();
    let connection = connect(&provider, &server, false, DatabaseTls::Disabled).await;
    let control = QueryControl::new();
    let started = fixture.started.clone();
    let cancel = control.clone();
    let canceller = tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                cancel.cancel();
                panic!("hanging request did not start");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel.cancel();
    });
    let never = || false;
    let request = RequestContext::new(owner(1), Instant::now() + WAIT, &never);
    let query = Query::new("GET /_search", Parameters::None).unwrap();
    assert_eq!(
        connection.execute(request, query, &control).await.err(),
        Some(Error::Cancelled)
    );
    canceller.await.unwrap();
    fixture.join();
}

async fn run_rqlite_suite(server: &TestServer, provider: Arc<dyn DatabaseProvider>) {
    let connection = connect(provider.as_ref(), server, false, DatabaseTls::Disabled).await;
    recover(connection.as_ref(), "SELECT 1").await;
    execute_ok(
        connection.as_ref(),
        "DROP TABLE IF EXISTS termera_engine_items",
        Parameters::None,
    )
    .await;
    execute_ok(
        connection.as_ref(),
        "CREATE TABLE termera_engine_items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        Parameters::None,
    )
    .await;
    let inserted = execute_ok(
        connection.as_ref(),
        "INSERT INTO termera_engine_items (id, name) VALUES (?, ?)",
        Parameters::positional(vec![Value::Integer(1), Value::Text("alpha".into())]).unwrap(),
    )
    .await;
    assert_eq!(affected(inserted), 1);
    let selected = execute_ok(
        connection.as_ref(),
        "SELECT id, name FROM termera_engine_items WHERE id = ?",
        Parameters::positional(vec![Value::Integer(1)]).unwrap(),
    )
    .await;
    let rows = collect_rows(selected.into_rows().expect("select rows")).await;
    assert_eq!(rows[0].get(0), Some(&Value::Integer(1)));
    assert_eq!(rows[0].get(1), Some(&Value::Text("alpha".into())));

    let duplicate = execute(
        connection.as_ref(),
        owner(1),
        "INSERT INTO termera_engine_items (id, name) VALUES (1, 'duplicate')",
        Parameters::None,
    )
    .await;
    assert_eq!(duplicate.err(), Some(Error::Conflict));
    let missing = execute(
        connection.as_ref(),
        owner(1),
        "SELECT * FROM termera_engine_missing",
        Parameters::None,
    )
    .await;
    assert_eq!(missing.err(), Some(Error::NotFound));
    let script = execute(
        connection.as_ref(),
        owner(1),
        "SELECT 1; SELECT 2",
        Parameters::None,
    )
    .await;
    assert_eq!(script.err(), Some(Error::Unsupported));

    let read_only = connect(provider.as_ref(), server, true, DatabaseTls::Disabled).await;
    let selected = execute_ok(
        read_only.as_ref(),
        "SELECT COUNT(*) FROM termera_engine_items",
        Parameters::None,
    )
    .await;
    drain(selected).await;
    assert_eq!(
        execute(
            read_only.as_ref(),
            owner(1),
            "INSERT INTO termera_engine_items (id, name) VALUES (2, 'forbidden')",
            Parameters::None,
        )
        .await
        .err(),
        Some(Error::PermissionDenied)
    );

    let mut statement = String::from("INSERT INTO termera_engine_items (id, name) VALUES ");
    let values = (100..700)
        .map(|value| format!("({value}, 'row{value}')"))
        .collect::<Vec<_>>()
        .join(", ");
    statement.push_str(&values);
    let inserted = execute_ok(connection.as_ref(), &statement, Parameters::None).await;
    assert_eq!(affected(inserted), 600);
    let selected = execute_ok(
        connection.as_ref(),
        "SELECT id FROM termera_engine_items ORDER BY id",
        Parameters::None,
    )
    .await;
    let rows = collect_rows(selected.into_rows().expect("stream rows")).await;
    assert_eq!(rows.len(), 601);

    ownership_and_close(provider.as_ref(), server, "SELECT 1").await;
    tls_root_validation(server);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_REDIS_* and the Database providers workflow"]
async fn redis_suite() {
    let server = TestServer::from_env("TERMERA_TEST_REDIS", DatabaseEngine::Redis);
    let provider: Arc<dyn DatabaseProvider> = Arc::new(RedisProvider::new(provider_runtime()));
    run_redis_suite(&server, provider).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_MONGODB_* and the Database providers workflow"]
async fn mongodb_suite() {
    let server = TestServer::from_env("TERMERA_TEST_MONGODB", DatabaseEngine::MongoDb);
    let provider: Arc<dyn DatabaseProvider> = Arc::new(MongoProvider::new(provider_runtime()));
    run_mongodb_suite(&server, provider).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_ELASTICSEARCH_* and the Database providers workflow"]
async fn elasticsearch_suite() {
    let server = TestServer::from_env("TERMERA_TEST_ELASTICSEARCH", DatabaseEngine::Elasticsearch);
    let provider: Arc<dyn DatabaseProvider> = Arc::new(ElasticsearchProvider::new());
    run_elasticsearch_suite(&server, provider).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires TERMERA_TEST_RQLITE_* and the Database providers workflow"]
async fn rqlite_suite() {
    let server = TestServer::from_env("TERMERA_TEST_RQLITE", DatabaseEngine::Rqlite);
    let provider: Arc<dyn DatabaseProvider> = Arc::new(RqliteProvider::new());
    run_rqlite_suite(&server, provider).await;
}
