// SPDX-License-Identifier: GPL-3.0-only

//! Query values, validated parameter binding, and bounded result streaming.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use termera_domain::Error;
use tokio::sync::{mpsc, oneshot};

pub const MAX_SQL_BYTES: usize = 1024 * 1024;
pub const MAX_PARAMETERS: usize = 1024;
pub const MAX_PARAMETER_NAME_BYTES: usize = 64;
pub const MAX_PARAMETER_BYTES: usize = 1024 * 1024;
pub const MAX_PARAMETER_TOTAL_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_COLUMNS: usize = 256;
pub const MAX_COLUMN_NAME_BYTES: usize = 256;
pub const MAX_CELL_BYTES: usize = 1024 * 1024;
pub const MAX_ROW_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_BATCH_ROWS: usize = 256;
pub const MAX_BATCH_BYTES: usize = 1024 * 1024;

/// How often a waiting row stream re-checks its cancellation token.
pub const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A cancellation action supplied by a driver, such as a database interrupt.
pub type CancelHandle = Arc<dyn Fn() + Send + Sync>;

/// A typed SQL value. Debug output never reveals text or blob contents because
/// query parameters can contain credentials.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Bytes(Vec<u8>),
    Bool(bool),
}

impl Value {
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// A conservative in-memory size used for batch and row budgets.
    pub fn encoded_len(&self) -> usize {
        match self {
            Self::Null => 0,
            Self::Integer(_) | Self::Real(_) | Self::Bool(_) => 8,
            Self::Text(text) => text.len(),
            Self::Bytes(bytes) => bytes.len(),
        }
    }

    fn validate(&self) -> Result<(), Error> {
        if self.encoded_len() > MAX_CELL_BYTES {
            Err(Error::ResourceExhausted)
        } else {
            Ok(())
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => formatter.write_str("Null"),
            Self::Integer(_) => formatter.write_str("Integer(..)"),
            Self::Real(_) => formatter.write_str("Real(..)"),
            Self::Text(text) => write!(formatter, "Text({} bytes)", text.len()),
            Self::Bytes(bytes) => write!(formatter, "Bytes({} bytes)", bytes.len()),
            Self::Bool(_) => formatter.write_str("Bool(..)"),
        }
    }
}

/// A checked positional or named parameter set. Named keys are bare identifiers;
/// a driver maps them to its own placeholder syntax (SQLite uses `:name`).
#[derive(Clone, Default, PartialEq)]
pub enum Parameters {
    #[default]
    None,
    Positional(Vec<Value>),
    Named(BTreeMap<String, Value>),
}

impl Parameters {
    pub fn positional(values: Vec<Value>) -> Result<Self, Error> {
        validate_parameter_values(values.iter())?;
        Ok(Self::Positional(values))
    }

    pub fn named(entries: impl IntoIterator<Item = (String, Value)>) -> Result<Self, Error> {
        let mut values = BTreeMap::new();
        for (name, value) in entries {
            if !valid_parameter_name(&name) || values.insert(name, value).is_some() {
                return Err(Error::InvalidInput);
            }
        }
        validate_parameter_values(values.values())?;
        Ok(Self::Named(values))
    }

    pub fn len(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Positional(values) => values.len(),
            Self::Named(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn validate(&self) -> Result<(), Error> {
        match self {
            Self::None => Ok(()),
            Self::Positional(values) => validate_parameter_values(values.iter()),
            Self::Named(values) => {
                if values.keys().any(|name| !valid_parameter_name(name)) {
                    return Err(Error::InvalidInput);
                }
                validate_parameter_values(values.values())
            }
        }
    }
}

impl fmt::Debug for Parameters {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => formatter.write_str("None"),
            Self::Positional(values) => write!(formatter, "Positional({} values)", values.len()),
            Self::Named(values) => write!(formatter, "Named({} values)", values.len()),
        }
    }
}

fn validate_parameter_values<'a>(values: impl Iterator<Item = &'a Value>) -> Result<(), Error> {
    let mut count = 0_usize;
    let mut total = 0_usize;
    for value in values {
        count += 1;
        if count > MAX_PARAMETERS {
            return Err(Error::ResourceExhausted);
        }
        value.validate()?;
        if value.encoded_len() > MAX_PARAMETER_BYTES {
            return Err(Error::ResourceExhausted);
        }
        total = total.saturating_add(value.encoded_len());
        if total > MAX_PARAMETER_TOTAL_BYTES {
            return Err(Error::ResourceExhausted);
        }
    }
    Ok(())
}

fn valid_parameter_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    !name.is_empty()
        && name.len() <= MAX_PARAMETER_NAME_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// One SQL statement or engine-native command with a validated parameter set.
/// Multi-statement scripts are not part of this contract; send each statement
/// separately. SQL adapters interpret the text as SQL; the Redis, MongoDB and
/// Elasticsearch adapters interpret one command, command document or HTTP
/// request.
#[derive(Clone, PartialEq)]
pub struct Query {
    sql: String,
    parameters: Parameters,
}

impl Query {
    pub fn new(sql: impl Into<String>, parameters: Parameters) -> Result<Self, Error> {
        let sql = sql.into();
        if sql.trim().is_empty() || sql.contains('\0') {
            return Err(Error::InvalidInput);
        }
        if sql.len() > MAX_SQL_BYTES {
            return Err(Error::ResourceExhausted);
        }
        parameters.validate()?;
        Ok(Self { sql, parameters })
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn parameters(&self) -> &Parameters {
        &self.parameters
    }
}

impl fmt::Debug for Query {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Query")
            .field("sql_bytes", &self.sql.len())
            .field("parameters", &self.parameters)
            .finish()
    }
}

/// Column metadata. Names and declared types are schema information, not row data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Column {
    name: String,
    declared_type: Option<String>,
}

impl Column {
    pub fn new(name: impl Into<String>, declared_type: Option<String>) -> Result<Self, Error> {
        let name = name.into();
        if name.len() > MAX_COLUMN_NAME_BYTES || name.chars().any(char::is_control) {
            return Err(Error::InvalidInput);
        }
        if let Some(declared_type) = &declared_type
            && (declared_type.len() > MAX_COLUMN_NAME_BYTES
                || declared_type.chars().any(char::is_control))
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            name,
            declared_type,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn declared_type(&self) -> Option<&str> {
        self.declared_type.as_deref()
    }
}

/// One result row. Construction enforces the per-cell and per-row budgets.
#[derive(Clone, PartialEq)]
pub struct Row {
    values: Vec<Value>,
}

impl Row {
    pub fn new(values: Vec<Value>) -> Result<Self, Error> {
        if values.len() > MAX_COLUMNS {
            return Err(Error::ResourceExhausted);
        }
        let mut total = 0_usize;
        for value in &values {
            value.validate()?;
            total = total.saturating_add(value.encoded_len() + 8);
        }
        if total > MAX_ROW_BYTES {
            return Err(Error::ResourceExhausted);
        }
        Ok(Self { values })
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&Value> {
        self.values.get(index)
    }

    pub fn encoded_len(&self) -> usize {
        self.values
            .iter()
            .map(|value| value.encoded_len() + 8)
            .sum()
    }
}

impl fmt::Debug for Row {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Row")
            .field("values", &self.values)
            .finish()
    }
}

/// A bounded batch of rows. A single row may exceed `MAX_BATCH_BYTES`, but a
/// batch of more than one row may not.
#[derive(Clone, PartialEq)]
pub struct RowPage {
    rows: Vec<Row>,
    done: bool,
}

impl RowPage {
    pub fn new(rows: Vec<Row>, done: bool) -> Result<Self, Error> {
        if rows.len() > MAX_BATCH_ROWS {
            return Err(Error::ResourceExhausted);
        }
        let bytes: usize = rows.iter().map(Row::encoded_len).sum();
        if rows.len() > 1 && bytes > MAX_BATCH_BYTES {
            return Err(Error::ResourceExhausted);
        }
        Ok(Self { rows, done })
    }

    pub fn empty_done() -> Self {
        Self {
            rows: Vec::new(),
            done: true,
        }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn into_rows(self) -> Vec<Row> {
        self.rows
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl fmt::Debug for RowPage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowPage")
            .field("rows", &self.rows.len())
            .field("done", &self.done)
            .finish()
    }
}

/// A caller-owned cancellation token. The caller keeps a clone and calls
/// `cancel` from the UI or another task; the executing adapter observes it.
#[derive(Clone, Debug, Default)]
pub struct QueryControl {
    cancelled: Arc<AtomicBool>,
}

impl QueryControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Shared state between a query producer and its result stream. A driver creates
/// one activity per query, shares it with the blocking producer, and passes it to
/// the row stream. Dropping the stream abandons the query and invokes `cancel`.
#[derive(Clone)]
pub struct QueryActivity {
    inner: Arc<QueryActivityInner>,
}

struct QueryActivityInner {
    control: QueryControl,
    deadline: Instant,
    cancel: CancelHandle,
    abandoned: AtomicBool,
    completed: AtomicBool,
}

impl QueryActivity {
    pub fn new(control: QueryControl, deadline: Instant, cancel: CancelHandle) -> Self {
        Self {
            inner: Arc::new(QueryActivityInner {
                control,
                deadline,
                cancel,
                abandoned: AtomicBool::new(false),
                completed: AtomicBool::new(false),
            }),
        }
    }

    pub fn control(&self) -> &QueryControl {
        &self.inner.control
    }

    pub fn deadline(&self) -> Instant {
        self.inner.deadline
    }

    pub fn check(&self) -> Result<(), Error> {
        if self.inner.abandoned.load(Ordering::Acquire) || self.inner.control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.inner.deadline {
            return Err(Error::DeadlineExceeded);
        }
        Ok(())
    }

    pub fn is_abandoned(&self) -> bool {
        self.inner.abandoned.load(Ordering::Acquire)
    }

    /// Mark the producer finished. A stream dropped after this point must not
    /// send a cancellation request that could reach a later query.
    pub fn complete(&self) {
        self.inner.completed.store(true, Ordering::Release);
    }

    pub fn is_completed(&self) -> bool {
        self.inner.completed.load(Ordering::Acquire)
    }

    /// Mark the query abandoned and run the driver's cancellation action. Safe to
    /// call multiple times and from any thread.
    pub fn abandon(&self) {
        self.inner.abandoned.store(true, Ordering::Release);
        (self.inner.cancel)();
    }
}

impl fmt::Debug for QueryActivity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QueryActivity")
            .field("cancelled", &self.inner.control.is_cancelled())
            .field("abandoned", &self.is_abandoned())
            .field("completed", &self.is_completed())
            .finish()
    }
}

/// An asynchronous, bounded page stream. The channel capacity and page size are
/// chosen by the driver; this wrapper adds deadline and cancellation behavior to
/// every wait. Dropping the stream abandons the query.
pub struct RowStream {
    receiver: mpsc::Receiver<Result<RowPage, Error>>,
    activity: QueryActivity,
    completion: Option<oneshot::Receiver<()>>,
    finished: bool,
}

impl RowStream {
    pub fn new(receiver: mpsc::Receiver<Result<RowPage, Error>>, activity: QueryActivity) -> Self {
        Self {
            receiver,
            activity,
            completion: None,
            finished: false,
        }
    }

    /// Create a stream that waits for the producer's completion signal before
    /// returning its final page, error, or end-of-stream. A driver uses this
    /// when the producer owns a connection slot that the next statement needs.
    pub fn with_completion(
        receiver: mpsc::Receiver<Result<RowPage, Error>>,
        activity: QueryActivity,
        completion: oneshot::Receiver<()>,
    ) -> Self {
        Self {
            receiver,
            activity,
            completion: Some(completion),
            finished: false,
        }
    }

    async fn await_completion(&mut self) {
        if let Some(completion) = self.completion.take() {
            let _ = completion.await;
        }
    }

    /// Return the next bounded page, or `None` after the final page. A driver
    /// error is delivered as one `Err` item, after which the stream is finished.
    pub async fn next_page(&mut self) -> Result<Option<RowPage>, Error> {
        if self.finished {
            return Ok(None);
        }
        loop {
            if let Err(error) = self.activity.check() {
                if !self.activity.is_completed() {
                    self.activity.abandon();
                }
                self.finished = true;
                return Err(error);
            }
            let activity = self.activity.clone();
            let deadline = tokio::time::sleep_until(activity.deadline().into());
            let tick = tokio::time::sleep(CANCEL_POLL_INTERVAL);
            tokio::select! {
                item = self.receiver.recv() => {
                    return match item {
                        Some(Ok(page)) => {
                            if page.is_done() {
                                self.finished = true;
                                self.await_completion().await;
                            }
                            Ok(Some(page))
                        }
                        Some(Err(error)) => {
                            self.finished = true;
                            self.await_completion().await;
                            Err(error)
                        }
                        None => {
                            self.finished = true;
                            self.await_completion().await;
                            Ok(None)
                        }
                    };
                }
                () = deadline => {
                    if !self.activity.is_completed() {
                        self.activity.abandon();
                    }
                    self.finished = true;
                    return Err(Error::DeadlineExceeded);
                }
                () = tick => {}
            }
        }
    }
}

impl Drop for RowStream {
    fn drop(&mut self) {
        if !self.finished && !self.activity.is_completed() {
            self.activity.abandon();
        }
    }
}

impl fmt::Debug for RowStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowStream")
            .field("finished", &self.finished)
            .field("completion_pending", &self.completion.is_some())
            .field("activity", &self.activity)
            .finish()
    }
}

/// Columns and their bounded row stream. Callers read pages until `None`.
pub struct RowSet {
    columns: Vec<Column>,
    rows: RowStream,
}

impl RowSet {
    pub fn new(columns: Vec<Column>, rows: RowStream) -> Result<Self, Error> {
        if columns.len() > MAX_COLUMNS {
            return Err(Error::ResourceExhausted);
        }
        Ok(Self { columns, rows })
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    pub async fn next_page(&mut self) -> Result<Option<RowPage>, Error> {
        self.rows.next_page().await
    }

    pub fn into_parts(self) -> (Vec<Column>, RowStream) {
        (self.columns, self.rows)
    }
}

impl fmt::Debug for RowSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RowSet")
            .field("columns", &self.columns.len())
            .field("rows", &self.rows)
            .finish()
    }
}

/// The committed effect of a statement that does not return rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UpdateResult {
    rows_affected: u64,
    last_insert_rowid: Option<i64>,
}

impl UpdateResult {
    pub const fn new(rows_affected: u64, last_insert_rowid: Option<i64>) -> Self {
        Self {
            rows_affected,
            last_insert_rowid,
        }
    }

    pub const fn rows_affected(self) -> u64 {
        self.rows_affected
    }

    /// SQLite reports its connection's last inserted rowid. It can be stale for
    /// statements that did not insert a row.
    pub const fn last_insert_rowid(self) -> Option<i64> {
        self.last_insert_rowid
    }
}

#[non_exhaustive]
pub enum QueryResult {
    Rows(RowSet),
    Affected(UpdateResult),
}

impl QueryResult {
    pub fn rows(columns: Vec<Column>, rows: RowStream) -> Result<Self, Error> {
        RowSet::new(columns, rows).map(Self::Rows)
    }

    pub const fn affected(rows_affected: u64, last_insert_rowid: Option<i64>) -> Self {
        Self::Affected(UpdateResult::new(rows_affected, last_insert_rowid))
    }

    pub fn into_rows(self) -> Option<RowSet> {
        match self {
            Self::Rows(rows) => Some(rows),
            Self::Affected(_) => None,
        }
    }

    pub const fn as_affected(&self) -> Option<UpdateResult> {
        match self {
            Self::Rows(_) => None,
            Self::Affected(update) => Some(*update),
        }
    }
}

impl fmt::Debug for QueryResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rows(rows) => formatter.debug_tuple("Rows").field(rows).finish(),
            Self::Affected(update) => formatter.debug_tuple("Affected").field(update).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn queries_reject_empty_oversized_and_embedded_nul_text() {
        assert_eq!(Query::new("", Parameters::None), Err(Error::InvalidInput));
        assert_eq!(
            Query::new("  \n", Parameters::None),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            Query::new("SELECT 1\0", Parameters::None),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            Query::new("x".repeat(MAX_SQL_BYTES + 1), Parameters::None),
            Err(Error::ResourceExhausted)
        );
        assert!(Query::new("SELECT 1", Parameters::None).is_ok());
    }

    #[test]
    fn parameters_enforce_names_counts_and_byte_budgets() {
        assert_eq!(
            Parameters::named([("not valid".into(), Value::Integer(1))]),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            Parameters::named([
                ("name".into(), Value::Integer(1)),
                ("name".into(), Value::Integer(2)),
            ]),
            Err(Error::InvalidInput)
        );
        let too_many = (0..=MAX_PARAMETERS)
            .map(|index| (format!("p{index}"), Value::Integer(1)))
            .collect::<Vec<_>>();
        assert_eq!(Parameters::named(too_many), Err(Error::ResourceExhausted));
        assert_eq!(
            Parameters::positional(vec![Value::Text("x".repeat(MAX_PARAMETER_BYTES + 1))]),
            Err(Error::ResourceExhausted)
        );
        let many = (0..=MAX_PARAMETER_TOTAL_BYTES / MAX_PARAMETER_BYTES)
            .map(|_| Value::Text("x".repeat(MAX_PARAMETER_BYTES)))
            .collect();
        assert_eq!(
            Query::new("SELECT 1", Parameters::Positional(many)),
            Err(Error::ResourceExhausted)
        );
        let named = Parameters::named([
            ("alpha".into(), Value::Integer(1)),
            ("beta".into(), Value::Text("two".into())),
        ])
        .unwrap();
        assert_eq!(named.len(), 2);
        assert!(!named.is_empty());
    }

    #[test]
    fn rows_and_pages_enforce_bounded_budgets() {
        assert_eq!(
            Row::new(vec![Value::Null; MAX_COLUMNS + 1]),
            Err(Error::ResourceExhausted)
        );
        assert_eq!(
            Row::new(vec![Value::Bytes(vec![0; MAX_CELL_BYTES + 1])]),
            Err(Error::ResourceExhausted)
        );
        assert_eq!(
            Row::new(vec![
                Value::Bytes(vec![0; MAX_CELL_BYTES]),
                Value::Bytes(vec![0; MAX_CELL_BYTES]),
                Value::Bytes(vec![0; MAX_CELL_BYTES]),
                Value::Bytes(vec![0; MAX_CELL_BYTES]),
                Value::Bytes(vec![0; MAX_CELL_BYTES]),
            ]),
            Err(Error::ResourceExhausted)
        );
        let rows = (0..=MAX_BATCH_ROWS)
            .map(|_| Row::new(vec![Value::Integer(1)]).unwrap())
            .collect();
        assert_eq!(RowPage::new(rows, false), Err(Error::ResourceExhausted));
        let two_large = vec![
            Row::new(vec![Value::Text("x".repeat(MAX_BATCH_BYTES / 2 + 1))]).unwrap(),
            Row::new(vec![Value::Text("x".repeat(MAX_BATCH_BYTES / 2 + 1))]).unwrap(),
        ];
        assert_eq!(
            RowPage::new(two_large, false),
            Err(Error::ResourceExhausted)
        );
        let one_large = vec![
            Row::new(vec![
                Value::Text("x".repeat(MAX_BATCH_BYTES / 2 + 1)),
                Value::Text("x".repeat(MAX_BATCH_BYTES / 2 + 1)),
            ])
            .unwrap(),
        ];
        assert!(RowPage::new(one_large, false).is_ok());
    }

    #[test]
    fn debug_output_does_not_include_sql_text_or_parameter_contents() {
        let parameters = Parameters::named([
            ("password".into(), Value::Text("super-secret".into())),
            ("blob".into(), Value::Bytes(vec![1, 2, 3])),
        ])
        .unwrap();
        let query = Query::new("SELECT 'super-secret'", parameters).unwrap();
        let debug = format!("{query:?}");
        assert!(!debug.contains("super-secret"));
        assert!(!debug.contains("SELECT"));
        assert!(debug.contains("sql_bytes"));
        assert!(!format!("{:?}", Value::Text("super-secret".into())).contains("super-secret"));
        assert!(
            !format!(
                "{:?}",
                Row::new(vec![Value::Text("super-secret".into())]).unwrap()
            )
            .contains("super-secret")
        );
    }

    #[tokio::test]
    async fn streams_deliver_pages_and_observe_cancellation_and_deadlines() {
        let control = QueryControl::new();
        let activity = QueryActivity::new(
            control.clone(),
            Instant::now() + Duration::from_secs(5),
            Arc::new(|| {}),
        );
        let (sender, receiver) = mpsc::channel(1);
        sender
            .send(Ok(RowPage::new(
                vec![Row::new(vec![Value::Integer(1)]).unwrap()],
                true,
            )
            .unwrap()))
            .await
            .unwrap();
        let mut stream = RowStream::new(receiver, activity);
        let page = stream.next_page().await.unwrap().unwrap();
        assert_eq!(page.len(), 1);
        assert!(stream.next_page().await.unwrap().is_none());

        let cancelled = Arc::new(AtomicUsize::new(0));
        let counter = cancelled.clone();
        let activity = QueryActivity::new(
            control.clone(),
            Instant::now() + Duration::from_secs(5),
            Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let (_sender, receiver) = mpsc::channel(1);
        let mut stream = RowStream::new(receiver, activity);
        control.cancel();
        assert_eq!(stream.next_page().await, Err(Error::Cancelled));
        assert_eq!(cancelled.load(Ordering::Relaxed), 1);

        let expired = QueryActivity::new(QueryControl::new(), Instant::now(), Arc::new(|| {}));
        let (_sender, receiver) = mpsc::channel(1);
        let mut stream = RowStream::new(receiver, expired);
        assert_eq!(stream.next_page().await, Err(Error::DeadlineExceeded));
    }

    #[tokio::test]
    async fn completing_an_activity_prevents_a_late_abandon() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + Duration::from_secs(5),
            Arc::new(move || {
                flag.store(true, Ordering::Relaxed);
            }),
        );
        activity.complete();
        let (_sender, receiver) = mpsc::channel(1);
        let stream = RowStream::new(receiver, activity);
        drop(stream);
        assert!(!cancelled.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn dropping_a_stream_abandons_the_query() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let activity = QueryActivity::new(
            QueryControl::new(),
            Instant::now() + Duration::from_secs(5),
            Arc::new(move || {
                flag.store(true, Ordering::Relaxed);
            }),
        );
        let (_sender, receiver) = mpsc::channel(1);
        let stream = RowStream::new(receiver, activity);
        drop(stream);
        assert!(cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn parameter_direct_construction_is_still_validated_by_query() {
        let mut map = BTreeMap::new();
        map.insert("bad name".into(), Value::Integer(1));
        assert_eq!(
            Query::new("SELECT :bad", Parameters::Named(map)),
            Err(Error::InvalidInput)
        );
    }
}
