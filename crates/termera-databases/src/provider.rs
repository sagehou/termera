// SPDX-License-Identifier: GPL-3.0-only

//! Engine routing and the provider/connection contracts consumed by the workbench.

use std::{collections::BTreeMap, fmt, sync::Arc};

use termera_domain::{CapabilityFuture, Error, RequestContext};
use termera_security::SecretBytes;

use crate::{DatabaseEngine, DatabaseProfile, Query, QueryControl, QueryResult};

/// Optional behavior advertised by a provider or connection. Callers must check
/// the relevant flag before offering an action; absence means `unsupported`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DatabaseCapabilities(u32);

impl DatabaseCapabilities {
    pub const POSITIONAL_PARAMETERS: Self = Self(1 << 0);
    pub const NAMED_PARAMETERS: Self = Self(1 << 1);
    pub const STREAMING_RESULTS: Self = Self(1 << 2);
    pub const QUERY_CANCELLATION: Self = Self(1 << 3);
    pub const TRANSACTIONS: Self = Self(1 << 4);
    pub const ROW_RETURNING: Self = Self(1 << 5);
    pub const READ_ONLY_MODE: Self = Self(1 << 6);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn bits(self) -> u32 {
        self.0
    }
}

impl std::ops::BitOr for DatabaseCapabilities {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

/// Create connections for one engine. A provider owns only framework state; each
/// connection is scoped to the owner from its successful `connect` request.
pub trait DatabaseProvider: Send + Sync {
    fn engine(&self) -> DatabaseEngine;

    fn capabilities(&self) -> DatabaseCapabilities;

    /// Open a connection. `credential` is the already-resolved secret for the
    /// profile's reference, or `None` for anonymous or credential-free engines.
    /// Providers must not retain it after connecting.
    fn connect<'a>(
        &'a self,
        request: RequestContext<'a>,
        profile: &'a DatabaseProfile,
        credential: Option<&'a SecretBytes>,
    ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>>;
}

/// A live database session. Queries on one connection observe that connection's
/// session state, including an open SQL transaction.
pub trait DatabaseConnection: Send + Sync {
    fn engine(&self) -> DatabaseEngine;

    fn capabilities(&self) -> DatabaseCapabilities;

    /// Execute one statement or engine-native command. Row-producing calls
    /// return a bounded stream; the caller reads it to completion or drops it to
    /// release the query.
    fn execute<'a>(
        &'a self,
        request: RequestContext<'a>,
        query: Query,
        control: &'a QueryControl,
    ) -> CapabilityFuture<'a, QueryResult>;

    /// Cancel active work and release the session. After a successful close, no
    /// query runs on the connection and later calls return `unavailable`.
    fn close<'a>(&'a self, request: RequestContext<'a>) -> CapabilityFuture<'a, ()>;
}

/// Engine-to-provider routing for the workbench. Registration is explicit so a
/// build only exposes adapters it actually links.
#[derive(Default)]
pub struct DatabaseProviders {
    providers: BTreeMap<DatabaseEngine, Arc<dyn DatabaseProvider>>,
}

impl DatabaseProviders {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn DatabaseProvider>) -> Result<(), Error> {
        let engine = provider.engine();
        if self.providers.contains_key(&engine) {
            return Err(Error::Conflict);
        }
        self.providers.insert(engine, provider);
        Ok(())
    }

    pub fn provider(&self, engine: DatabaseEngine) -> Result<Arc<dyn DatabaseProvider>, Error> {
        self.providers
            .get(&engine)
            .cloned()
            .ok_or(Error::Unsupported)
    }

    pub fn engines(&self) -> Vec<DatabaseEngine> {
        self.providers.keys().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

impl fmt::Debug for DatabaseProviders {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DatabaseProviders")
            .field("engines", &self.engines())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DummyProvider {
        engine: DatabaseEngine,
        connected: AtomicBool,
    }

    impl DatabaseProvider for DummyProvider {
        fn engine(&self) -> DatabaseEngine {
            self.engine
        }

        fn capabilities(&self) -> DatabaseCapabilities {
            DatabaseCapabilities::POSITIONAL_PARAMETERS | DatabaseCapabilities::STREAMING_RESULTS
        }

        fn connect<'a>(
            &'a self,
            request: RequestContext<'a>,
            _profile: &'a DatabaseProfile,
            _credential: Option<&'a SecretBytes>,
        ) -> CapabilityFuture<'a, Box<dyn DatabaseConnection>> {
            Box::pin(async move {
                request.check()?;
                self.connected.store(true, Ordering::Release);
                Err(Error::Unsupported)
            })
        }
    }

    #[test]
    fn capabilities_are_explicit_flags() {
        let capabilities =
            DatabaseCapabilities::POSITIONAL_PARAMETERS | DatabaseCapabilities::STREAMING_RESULTS;
        assert!(capabilities.contains(DatabaseCapabilities::POSITIONAL_PARAMETERS));
        assert!(capabilities.contains(DatabaseCapabilities::STREAMING_RESULTS));
        assert!(!capabilities.contains(DatabaseCapabilities::QUERY_CANCELLATION));
        assert_eq!(capabilities.bits(), 0b101);
        assert!(DatabaseCapabilities::empty().is_empty());
    }

    #[test]
    fn registry_routes_by_engine_and_rejects_duplicates() {
        let sqlite: Arc<dyn DatabaseProvider> = Arc::new(DummyProvider {
            engine: DatabaseEngine::Sqlite,
            connected: AtomicBool::new(false),
        });
        let postgres: Arc<dyn DatabaseProvider> = Arc::new(DummyProvider {
            engine: DatabaseEngine::PostgreSql,
            connected: AtomicBool::new(false),
        });
        let mut providers = DatabaseProviders::new();
        providers.register(sqlite).unwrap();
        providers.register(postgres).unwrap();
        assert_eq!(
            providers.engines(),
            vec![DatabaseEngine::Sqlite, DatabaseEngine::PostgreSql]
        );
        assert!(providers.provider(DatabaseEngine::Sqlite).is_ok());
        assert_eq!(
            providers.provider(DatabaseEngine::Redis).err().unwrap(),
            Error::Unsupported
        );
        assert_eq!(
            providers
                .register(Arc::new(DummyProvider {
                    engine: DatabaseEngine::Sqlite,
                    connected: AtomicBool::new(false),
                }))
                .err()
                .unwrap(),
            Error::Conflict
        );
        assert!(!providers.is_empty());
        assert!(format!("{providers:?}").contains("Sqlite"));
    }
}
