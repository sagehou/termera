// SPDX-License-Identifier: GPL-3.0-only

//! Query draft validation and a bounded, owner-scoped query history.
//!
//! History is an in-memory workbench aid. It is never logged or persisted, and
//! it stores only statement text plus stable outcome metadata, never parameter
//! values or row contents.

use std::{
    collections::VecDeque,
    fmt,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use termera_domain::{ConnectionId, Error, Owner};

use crate::{MAX_SQL_BYTES, Parameters, Query};

/// Default number of recent statements retained per owner.
pub const MAX_HISTORY_ENTRIES: usize = 100;

/// Default statement-text budget for all retained history entries.
pub const MAX_HISTORY_BYTES: usize = 4 * 1024 * 1024;

/// An editable query buffer. An empty or whitespace-only draft is valid while
/// editing but cannot be prepared for execution.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct QueryDraft {
    sql: String,
}

impl QueryDraft {
    pub const fn new() -> Self {
        Self { sql: String::new() }
    }

    pub fn set_sql(&mut self, sql: impl Into<String>) -> Result<(), Error> {
        let sql = sql.into();
        if sql.len() > MAX_SQL_BYTES || sql.contains('\0') {
            return Err(if sql.len() > MAX_SQL_BYTES {
                Error::ResourceExhausted
            } else {
                Error::InvalidInput
            });
        }
        self.sql = sql;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.sql.clear();
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn is_empty(&self) -> bool {
        self.sql.trim().is_empty()
    }

    pub fn prepare(&self, parameters: Parameters) -> Result<Query, Error> {
        Query::new(self.sql.clone(), parameters)
    }
}

impl fmt::Debug for QueryDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QueryDraft")
            .field("sql_bytes", &self.sql.len())
            .field("empty", &self.is_empty())
            .finish()
    }
}

/// Stable metadata for one completed, failed, or cancelled statement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum QueryOutcome {
    Rows { rows: u64, complete: bool },
    Affected { rows: u64 },
    Failed { code: &'static str },
}

impl QueryOutcome {
    pub const fn failed(error: Error) -> Self {
        Self::Failed { code: error.code() }
    }
}

impl From<Error> for QueryOutcome {
    fn from(error: Error) -> Self {
        Self::failed(error)
    }
}

/// One query-history record. The SQL text is available to the editor but is
/// omitted from Debug output.
#[derive(Clone, Eq, PartialEq)]
pub struct QueryHistoryEntry {
    id: u64,
    owner: Owner,
    connection: ConnectionId,
    sql: String,
    started_at: SystemTime,
    elapsed: Duration,
    outcome: QueryOutcome,
}

impl QueryHistoryEntry {
    pub const fn id(&self) -> u64 {
        self.id
    }

    pub const fn connection(&self) -> ConnectionId {
        self.connection
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub const fn started_at(&self) -> SystemTime {
        self.started_at
    }

    pub const fn elapsed(&self) -> Duration {
        self.elapsed
    }

    pub const fn outcome(&self) -> QueryOutcome {
        self.outcome
    }
}

impl fmt::Debug for QueryHistoryEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QueryHistoryEntry")
            .field("id", &self.id)
            .field("connection", &self.connection)
            .field("sql_bytes", &self.sql.len())
            .field("started_at", &self.started_at)
            .field("elapsed", &self.elapsed)
            .field("outcome", &self.outcome)
            .finish()
    }
}

struct HistoryState {
    entries: VecDeque<QueryHistoryEntry>,
    next_id: u64,
    sql_bytes: usize,
}

/// A bounded, owner-scoped ring of recent statements. Cloning a history entry
/// out of the store is cheap enough for an editor recall action; the store
/// never exposes rows or parameter values.
pub struct QueryHistory {
    capacity: usize,
    max_bytes: usize,
    state: Mutex<HistoryState>,
}

impl Default for QueryHistory {
    fn default() -> Self {
        Self::new(MAX_HISTORY_ENTRIES, MAX_HISTORY_BYTES)
    }
}

impl QueryHistory {
    /// Create a history with at least one slot and one byte of budget. The
    /// defaults are [`MAX_HISTORY_ENTRIES`] and [`MAX_HISTORY_BYTES`].
    pub fn new(capacity: usize, max_bytes: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            max_bytes: max_bytes.max(1),
            state: Mutex::new(HistoryState {
                entries: VecDeque::new(),
                next_id: 1,
                sql_bytes: 0,
            }),
        }
    }

    /// Record one statement. Empty, NUL-containing, or oversized text is
    /// rejected; a valid entry is retained even when it forces older entries
    /// out of the byte or count budget.
    pub fn record(
        &self,
        owner: Owner,
        connection: ConnectionId,
        sql: impl Into<String>,
        elapsed: Duration,
        outcome: QueryOutcome,
    ) -> Result<u64, Error> {
        let sql = sql.into();
        if sql.trim().is_empty() || sql.contains('\0') {
            return Err(Error::InvalidInput);
        }
        if sql.len() > MAX_SQL_BYTES || sql.len() > self.max_bytes {
            return Err(Error::ResourceExhausted);
        }
        let mut state = self.state.lock().map_err(|_| Error::Internal)?;
        while state.entries.len() >= self.capacity
            || state.sql_bytes.saturating_add(sql.len()) > self.max_bytes
        {
            let Some(entry) = state.entries.pop_front() else {
                break;
            };
            state.sql_bytes = state.sql_bytes.saturating_sub(entry.sql.len());
        }
        if state.sql_bytes.saturating_add(sql.len()) > self.max_bytes {
            return Err(Error::ResourceExhausted);
        }
        let id = state.next_id;
        state.next_id = state.next_id.saturating_add(1);
        state.sql_bytes = state.sql_bytes.saturating_add(sql.len());
        state.entries.push_back(QueryHistoryEntry {
            id,
            owner,
            connection,
            sql,
            started_at: SystemTime::now(),
            elapsed,
            outcome,
        });
        Ok(id)
    }

    /// Return the newest entries for one connection and owner, newest first.
    pub fn recent(
        &self,
        owner: Owner,
        connection: ConnectionId,
        limit: usize,
    ) -> Result<Vec<QueryHistoryEntry>, Error> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let state = self.state.lock().map_err(|_| Error::Internal)?;
        Ok(state
            .entries
            .iter()
            .rev()
            .filter(|entry| entry.owner == owner && entry.connection == connection)
            .take(limit)
            .cloned()
            .collect())
    }

    /// Remove every entry owned by `owner`. Entries from other owners remain.
    pub fn clear(&self, owner: Owner) -> Result<(), Error> {
        let mut state = self.state.lock().map_err(|_| Error::Internal)?;
        state.entries.retain(|entry| entry.owner != owner);
        state.sql_bytes = state.entries.iter().map(|entry| entry.sql.len()).sum();
        Ok(())
    }

    /// Remove every retained entry.
    pub fn clear_all(&self) -> Result<(), Error> {
        let mut state = self.state.lock().map_err(|_| Error::Internal)?;
        state.entries.clear();
        state.sql_bytes = 0;
        Ok(())
    }

    pub fn len(&self, owner: Owner) -> Result<usize, Error> {
        let state = self.state.lock().map_err(|_| Error::Internal)?;
        Ok(state
            .entries
            .iter()
            .filter(|entry| entry.owner == owner)
            .count())
    }

    pub fn is_empty(&self, owner: Owner) -> Result<bool, Error> {
        self.len(owner).map(|len| len == 0)
    }
}

impl fmt::Debug for QueryHistory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QueryHistory")
            .field("capacity", &self.capacity)
            .field("max_bytes", &self.max_bytes)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termera_domain::{TenantId, UserId};

    fn owner(user: u128) -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(user).unwrap(),
        }
    }

    fn connection() -> ConnectionId {
        ConnectionId::new(1).unwrap()
    }

    #[test]
    fn a_draft_is_editable_while_empty_but_only_prepares_real_queries() {
        let mut draft = QueryDraft::new();
        assert!(draft.is_empty());
        assert_eq!(draft.prepare(Parameters::None), Err(Error::InvalidInput));
        draft.set_sql("SELECT 1").unwrap();
        assert!(!draft.is_empty());
        assert_eq!(draft.sql(), "SELECT 1");
        assert!(draft.prepare(Parameters::None).is_ok());
        assert_eq!(draft.set_sql("SELECT 1\0"), Err(Error::InvalidInput));
        assert_eq!(
            draft.set_sql("x".repeat(MAX_SQL_BYTES + 1)),
            Err(Error::ResourceExhausted)
        );
        assert!(!format!("{draft:?}").contains("SELECT"));
        draft.clear();
        assert!(draft.is_empty());
    }

    #[test]
    fn history_is_bounded_owner_scoped_and_redacted() {
        let history = QueryHistory::new(2, MAX_HISTORY_BYTES);
        let account = owner(1);
        history
            .record(
                account,
                connection(),
                "SELECT 1",
                Duration::from_millis(4),
                QueryOutcome::Rows {
                    rows: 1,
                    complete: true,
                },
            )
            .unwrap();
        history
            .record(
                account,
                connection(),
                "SELECT 2",
                Duration::from_millis(5),
                QueryOutcome::Affected { rows: 0 },
            )
            .unwrap();
        let recent = history.recent(account, connection(), 10).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].sql(), "SELECT 2");
        assert_eq!(recent[1].sql(), "SELECT 1");
        assert_eq!(history.len(account).unwrap(), 2);
        assert!(!history.is_empty(account).unwrap());
        assert!(!format!("{history:?}").contains("SELECT"));
        assert!(!format!("{:?}", recent[0]).contains("SELECT"));
        assert!(
            history
                .recent(owner(2), connection(), 10)
                .unwrap()
                .is_empty()
        );
        assert!(history.is_empty(owner(2)).unwrap());

        history
            .record(
                account,
                connection(),
                "SELECT 3",
                Duration::ZERO,
                QueryOutcome::from(Error::Conflict),
            )
            .unwrap();
        let recent = history.recent(account, connection(), 10).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].sql(), "SELECT 3");
        assert_eq!(
            recent[0].outcome(),
            QueryOutcome::Failed { code: "conflict" }
        );
        assert_eq!(recent[1].sql(), "SELECT 2");
    }

    #[test]
    fn history_enforces_its_byte_budget_and_rejects_oversized_statements() {
        let history = QueryHistory::new(10, 64);
        let owner = owner(1);
        let sql = format!("SELECT 1 -- {}", "x".repeat(40));
        assert!(sql.len() < 64);
        history
            .record(
                owner,
                connection(),
                sql.clone(),
                Duration::ZERO,
                QueryOutcome::Rows {
                    rows: 0,
                    complete: true,
                },
            )
            .unwrap();
        history
            .record(
                owner,
                connection(),
                sql,
                Duration::ZERO,
                QueryOutcome::Rows {
                    rows: 0,
                    complete: true,
                },
            )
            .unwrap();
        assert_eq!(history.len(owner).unwrap(), 1);
        assert_eq!(
            history.record(
                owner,
                connection(),
                "x".repeat(65),
                Duration::ZERO,
                QueryOutcome::Affected { rows: 0 },
            ),
            Err(Error::ResourceExhausted)
        );
        assert_eq!(
            history.record(
                owner,
                connection(),
                "",
                Duration::ZERO,
                QueryOutcome::Affected { rows: 0 },
            ),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn clearing_history_is_scoped_to_its_owner() {
        let history = QueryHistory::new(4, MAX_HISTORY_BYTES);
        let one = owner(1);
        let two = owner(2);
        for entry_owner in [one, two] {
            history
                .record(
                    entry_owner,
                    connection(),
                    "SELECT 1",
                    Duration::ZERO,
                    QueryOutcome::Affected { rows: 0 },
                )
                .unwrap();
        }
        history.clear(one).unwrap();
        assert!(history.is_empty(one).unwrap());
        assert_eq!(history.len(two).unwrap(), 1);
        history.clear_all().unwrap();
        assert!(history.is_empty(two).unwrap());
    }
}
