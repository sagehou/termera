// SPDX-License-Identifier: GPL-3.0-only

//! Typed SQL transactions over one provider connection.
//!
//! The provider contract already serializes statements on a connection, so a
//! transaction is a small typed guard around `BEGIN`, the caller's statements,
//! and exactly one of `COMMIT` or `ROLLBACK`. A timeout, cancellation, or lost
//! transport while finishing a transaction is reported as `outcome_unknown`
//! because the server may have committed before the client observed the loss.

use std::fmt;

use termera_domain::{Error, RequestContext};

use crate::{
    DatabaseCapabilities, DatabaseConnection, DatabaseEngine, Parameters, Query, QueryControl,
    QueryResult,
};

/// An open SQL transaction. Commit or roll back exactly once. Dropping the
/// value does not send `ROLLBACK`; the caller must finish it explicitly.
#[must_use = "a transaction must be committed or rolled back"]
pub struct Transaction<'a> {
    connection: &'a dyn DatabaseConnection,
}

impl<'a> Transaction<'a> {
    pub async fn begin(
        connection: &'a dyn DatabaseConnection,
        request: RequestContext<'_>,
        control: &QueryControl,
    ) -> Result<Self, Error> {
        request.check()?;
        if control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if !connection
            .capabilities()
            .contains(DatabaseCapabilities::TRANSACTIONS)
        {
            return Err(Error::Unsupported);
        }
        let result = run_statement(connection, request, control, "BEGIN").await?;
        match result {
            QueryResult::Affected(_) => Ok(Self { connection }),
            QueryResult::Rows(_) => Err(Error::Internal),
        }
    }

    pub fn engine(&self) -> DatabaseEngine {
        self.connection.engine()
    }

    pub async fn execute(
        &self,
        request: RequestContext<'_>,
        control: &QueryControl,
        query: Query,
    ) -> Result<QueryResult, Error> {
        request.check()?;
        if control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.connection.execute(request, query, control).await
    }

    /// Commit the transaction. A cancellation, deadline, or unavailable
    /// transport while the statement is in flight maps to `outcome_unknown`.
    pub async fn commit(
        self,
        request: RequestContext<'_>,
        control: &QueryControl,
    ) -> Result<(), Error> {
        request.check()?;
        if control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match run_statement(self.connection, request, control, "COMMIT").await {
            Ok(QueryResult::Affected(_)) => Ok(()),
            Ok(QueryResult::Rows(_)) => Err(Error::Internal),
            Err(error) => Err(terminal_error(error)),
        }
    }

    /// Roll back the transaction. A cancellation, deadline, or unavailable
    /// transport while the statement is in flight maps to `outcome_unknown`.
    pub async fn rollback(
        self,
        request: RequestContext<'_>,
        control: &QueryControl,
    ) -> Result<(), Error> {
        request.check()?;
        if control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match run_statement(self.connection, request, control, "ROLLBACK").await {
            Ok(QueryResult::Affected(_)) => Ok(()),
            Ok(QueryResult::Rows(_)) => Err(Error::Internal),
            Err(error) => Err(terminal_error(error)),
        }
    }
}

impl fmt::Debug for Transaction<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Transaction")
            .field("engine", &self.connection.engine())
            .finish()
    }
}

async fn run_statement(
    connection: &dyn DatabaseConnection,
    request: RequestContext<'_>,
    control: &QueryControl,
    sql: &str,
) -> Result<QueryResult, Error> {
    let query = Query::new(sql, Parameters::None)?;
    connection.execute(request, query, control).await
}

pub(crate) async fn rollback_after_error(
    transaction: Transaction<'_>,
    request: RequestContext<'_>,
    control: &QueryControl,
    error: Error,
) -> Error {
    match transaction.rollback(request, control).await {
        Ok(()) => error,
        Err(_) => Error::OutcomeUnknown,
    }
}

fn terminal_error(error: Error) -> Error {
    match error {
        Error::Cancelled | Error::DeadlineExceeded | Error::Unavailable => Error::OutcomeUnknown,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_errors_become_outcome_unknown() {
        assert_eq!(terminal_error(Error::Cancelled), Error::OutcomeUnknown);
        assert_eq!(
            terminal_error(Error::DeadlineExceeded),
            Error::OutcomeUnknown
        );
        assert_eq!(terminal_error(Error::Unavailable), Error::OutcomeUnknown);
        assert_eq!(terminal_error(Error::Conflict), Error::Conflict);
        assert_eq!(terminal_error(Error::InvalidInput), Error::InvalidInput);
    }
}
