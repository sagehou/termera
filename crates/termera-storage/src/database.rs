// SPDX-License-Identifier: GPL-3.0-only

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rusqlite::{Connection, ErrorCode, TransactionBehavior};
use termera_domain::{Error, Owner, RequestContext};
use tokio::{runtime::Handle, sync::Semaphore};

const APPLICATION_ID: i32 = 0x5445_524d;
const SCHEMA_VERSION: i64 = 6;
const INITIAL_SCHEMA: &str = include_str!("schema_v1.sql");
const SSH_SCHEMA: &str = include_str!("schema_v2.sql");
const SETTINGS_SCHEMA: &str = include_str!("schema_v3.sql");
const BUSY_LIMIT: Duration = Duration::from_millis(100);
const MAX_PENDING: usize = 8;

pub struct SqliteStore {
    database: Arc<Mutex<Connection>>,
    pending: Arc<Semaphore>,
    runtime: Handle,
}

impl SqliteStore {
    /// Open and migrate at application startup on a blocking thread.
    pub fn open(path: impl AsRef<Path>, runtime: Handle) -> Result<Self, Error> {
        let mut database = Connection::open(path).map_err(database_error)?;
        database.busy_timeout(BUSY_LIMIT).map_err(database_error)?;
        database
            .pragma_update(None, "foreign_keys", true)
            .map_err(database_error)?;
        database
            .pragma_update(None, "trusted_schema", false)
            .map_err(database_error)?;
        migrate(&mut database, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA)?;
        Ok(Self {
            database: Arc::new(Mutex::new(database)),
            pending: Arc::new(Semaphore::new(MAX_PENDING)),
            runtime,
        })
    }

    pub(crate) async fn read<T: Send + 'static>(
        &self,
        request: RequestContext<'_>,
        work: impl FnOnce(&Connection, Owner) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        self.transaction(request, TransactionBehavior::Deferred, work)
            .await
    }

    pub(crate) async fn write<T: Send + 'static>(
        &self,
        request: RequestContext<'_>,
        work: impl FnOnce(&Connection, Owner) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        self.transaction(request, TransactionBehavior::Immediate, work)
            .await
    }

    async fn transaction<T: Send + 'static>(
        &self,
        request: RequestContext<'_>,
        behavior: TransactionBehavior,
        work: impl FnOnce(&Connection, Owner) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        request.check()?;
        let owner = request.owner();
        let deadline = request.deadline();
        let database = Arc::clone(&self.database);
        let permit = Arc::clone(&self.pending)
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelOnDrop(Arc::clone(&cancelled));
        self.runtime
            .spawn_blocking(move || {
                let _permit = permit;
                let mut database = database.lock().map_err(|_| Error::Internal)?;
                let remaining = remaining_time(deadline, &cancelled)?;
                database
                    .busy_timeout(remaining.min(BUSY_LIMIT))
                    .map_err(database_error)?;
                let tx = database
                    .transaction_with_behavior(behavior)
                    .map_err(database_error)?;
                let value = work(&tx, owner)?;
                let remaining = remaining_time(deadline, &cancelled)?;
                tx.busy_timeout(remaining.min(BUSY_LIMIT))
                    .map_err(database_error)?;
                remaining_time(deadline, &cancelled)?;
                tx.commit().map_err(database_error)?;
                Ok(value)
            })
            .await
            .map_err(|_| Error::Internal)?
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn remaining_time(deadline: Instant, cancelled: &AtomicBool) -> Result<Duration, Error> {
    if cancelled.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or(Error::DeadlineExceeded)
}

fn migrate(
    database: &mut Connection,
    initial_schema: &str,
    ssh_schema: &str,
    settings_schema: &str,
) -> Result<(), Error> {
    let tx = database
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(database_error)?;
    let app: i32 = tx
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(database_error)?;
    match (app, version) {
        (APPLICATION_ID, version) if (1..=SCHEMA_VERSION).contains(&version) => {}
        (0, 0) => {
            let occupied: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get(0)
                })
                .map_err(database_error)?;
            if occupied {
                return Err(Error::Conflict);
            }
            tx.execute_batch(initial_schema).map_err(database_error)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)
                .map_err(database_error)?;
        }
        (APPLICATION_ID, _) => return Err(Error::Unsupported),
        _ => return Err(Error::Conflict),
    }
    let mut current = if version == 0 { 1 } else { version };
    if current < 2 {
        tx.execute_batch(ssh_schema).map_err(database_error)?;
        current = 2;
    }
    if current < 3 {
        tx.execute_batch(settings_schema).map_err(database_error)?;
        current = 3;
    }
    if current < 4 {
        tx.execute_batch(include_str!("schema_v4.sql"))
            .map_err(database_error)?;
        current = 4;
    }
    if current < 5 {
        tx.execute_batch(include_str!("schema_v5.sql"))
            .map_err(database_error)?;
        current = 5;
    }
    if current < 6 {
        tx.execute_batch(include_str!("schema_v6.sql"))
            .map_err(database_error)?;
        current = 6;
    }
    debug_assert_eq!(current, SCHEMA_VERSION);
    if version < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(database_error)?;
    }
    tx.commit().map_err(database_error)
}

pub(crate) fn database_error(error: rusqlite::Error) -> Error {
    match error {
        rusqlite::Error::QueryReturnedNoRows => Error::NotFound,
        rusqlite::Error::SqliteFailure(err, _) => match err.code {
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked | ErrorCode::CannotOpen => {
                Error::Unavailable
            }
            ErrorCode::ReadOnly | ErrorCode::PermissionDenied => Error::PermissionDenied,
            ErrorCode::ConstraintViolation => Error::Conflict,
            ErrorCode::DiskFull | ErrorCode::TooBig => Error::ResourceExhausted,
            _ => Error::Internal,
        },
        _ => Error::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::poll_fn, task::Poll};
    use termera_domain::{TenantId, UserId};
    use tokio::sync::oneshot;

    #[test]
    fn failed_migration_rolls_back_ddl_and_version() {
        let mut db = Connection::open_in_memory().unwrap();
        assert_eq!(
            migrate(
                &mut db,
                "CREATE TABLE incomplete (id INTEGER); INVALID_SQL;",
                SSH_SCHEMA,
                SETTINGS_SCHEMA,
            ),
            Err(Error::Internal)
        );
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA).unwrap();
        migrate(&mut db, "INVALID_SQL;", "INVALID_SQL;", "INVALID_SQL;").unwrap();
        db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert_eq!(
            migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA),
            Err(Error::Unsupported)
        );
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION + 1
        );
    }

    #[test]
    fn refuses_to_claim_a_foreign_database() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE other_app (id INTEGER);")
            .unwrap();
        assert_eq!(
            migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA),
            Err(Error::Conflict)
        );
    }

    #[test]
    fn v4_display_choices_survive_cursor_migration() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema_v4.sql")).unwrap();
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        db.pragma_update(None, "user_version", 4).unwrap();
        db.execute(
            "INSERT INTO terminal_preferences VALUES ('t', 'u', 19, 1500)",
            [],
        )
        .unwrap();
        migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA).unwrap();
        let values: (u8, u16, u8, bool) = db.query_row(
            "SELECT font_px, history_lines, cursor_shape, cursor_blink FROM terminal_preferences",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).unwrap();
        assert_eq!(values, (19, 1500, 0, false));
        for invalid in ["cursor_shape = 3", "cursor_blink = 2"] {
            assert!(
                db.execute(&format!("UPDATE terminal_preferences SET {invalid}"), [])
                    .is_err()
            );
        }
    }

    #[test]
    fn adds_settings_table_when_upgrading_from_version_two() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(INITIAL_SCHEMA).unwrap();
        db.execute_batch(SSH_SCHEMA).unwrap();
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        db.pragma_update(None, "user_version", 2).unwrap();
        db.execute("INSERT INTO preferences VALUES ('t', 'u', 'de')", [])
            .unwrap();
        migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA).unwrap();
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert_eq!(
            db.query_row("SELECT locale FROM preferences", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "de"
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'settings'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn upgrades_legacy_database_atomically() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(INITIAL_SCHEMA).unwrap();
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        db.execute("INSERT INTO preferences VALUES ('t', 'u', 'en')", [])
            .unwrap();
        assert_eq!(
            migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, "INVALID_SQL;"),
            Err(Error::Internal)
        );
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        migrate(&mut db, INITIAL_SCHEMA, SSH_SCHEMA, SETTINGS_SCHEMA).unwrap();
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert_eq!(
            db.query_row("SELECT locale FROM preferences", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "en"
        );
    }

    #[tokio::test]
    async fn dropping_an_in_flight_write_rolls_back() {
        let store = SqliteStore::open(":memory:", Handle::current()).unwrap();
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        let request =
            RequestContext::new(owner, Instant::now() + Duration::from_secs(5), &|| false);
        let (written, applied) = oneshot::channel();
        let (release, paused) = std::sync::mpsc::channel();
        let mut pending_write = Box::pin(store.write(request, move |db, _| {
            db.execute("INSERT INTO preferences VALUES ('t', 'u', 'en')", [])
                .map_err(database_error)?;
            written.send(()).map_err(|_| Error::Internal)?;
            paused
                .recv_timeout(Duration::from_secs(3))
                .map_err(|_| Error::Internal)?;
            Ok(())
        }));
        poll_fn(|cx| {
            assert!(std::future::Future::poll(pending_write.as_mut(), cx).is_pending());
            Poll::Ready(())
        })
        .await;
        applied.await.unwrap();
        drop(pending_write);
        release.send(()).unwrap();

        let count: i64 = store
            .read(request, |db, _| {
                db.query_row("SELECT count(*) FROM preferences", [], |row| row.get(0))
                    .map_err(database_error)
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}
