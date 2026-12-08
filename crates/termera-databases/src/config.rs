// SPDX-License-Identifier: GPL-3.0-only

//! Validated database connection metadata and owner-scoped credential references.

use std::{
    fmt,
    num::NonZeroU16,
    path::{Path, PathBuf},
};

use termera_domain::{ConnectionId, Error, Owner, SecretRef};
use termera_security::{SecretBytes, SecretStore};

/// Maximum bytes in a display name, database name, username or host.
pub const MAX_LABEL_BYTES: usize = 256;
pub const MAX_HOST_BYTES: usize = 253;
pub const MAX_PATH_BYTES: usize = 4096;

/// The SQL engines and native stores this framework can address. SQLite uses a
/// file endpoint; every other engine uses a network endpoint. The remaining
/// names reserve stable profile values until their independent validation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum DatabaseEngine {
    Sqlite,
    MySql,
    MariaDb,
    TiDb,
    PostgreSql,
    CockroachDb,
    Oracle,
    SqlServer,
    ClickHouse,
    Dameng,
    GBase8s,
    Redis,
    MongoDb,
    Elasticsearch,
    Rqlite,
}

impl DatabaseEngine {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::MySql => "mysql",
            Self::MariaDb => "mariadb",
            Self::TiDb => "tidb",
            Self::PostgreSql => "postgresql",
            Self::CockroachDb => "cockroachdb",
            Self::Oracle => "oracle",
            Self::SqlServer => "sqlserver",
            Self::ClickHouse => "clickhouse",
            Self::Dameng => "dameng",
            Self::GBase8s => "gbase8s",
            Self::Redis => "redis",
            Self::MongoDb => "mongodb",
            Self::Elasticsearch => "elasticsearch",
            Self::Rqlite => "rqlite",
        }
    }

    /// SQLite is the only file-backed engine in the current profile model.
    pub const fn uses_network_endpoint(self) -> bool {
        !matches!(self, Self::Sqlite)
    }
}

impl fmt::Display for DatabaseEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Transport protection for a network database. There is no silent fallback:
/// choose [`DatabaseTls::Disabled`] explicitly for clear-text development servers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum DatabaseTls {
    Disabled,
    #[default]
    Required,
}

/// The address of a database. SQLite uses a local file or an in-memory database;
/// every other engine uses a host and port.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DatabaseEndpoint {
    File {
        path: PathBuf,
    },
    Network {
        host: String,
        port: NonZeroU16,
        tls: DatabaseTls,
    },
}

impl DatabaseEndpoint {
    /// An absolute SQLite file path. The literal `:memory:` creates a private
    /// in-memory database for the connection.
    pub fn sqlite(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        if path == Path::new(":memory:") {
            return Ok(Self::File { path });
        }
        let bytes = path.as_os_str().as_encoded_bytes();
        if bytes.is_empty()
            || bytes.len() > MAX_PATH_BYTES
            || bytes.contains(&0)
            || !path.is_absolute()
            || path.to_string_lossy().chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self::File { path })
    }

    pub fn sqlite_memory() -> Self {
        Self::File {
            path: PathBuf::from(":memory:"),
        }
    }

    pub fn network(
        host: impl Into<String>,
        port: NonZeroU16,
        tls: DatabaseTls,
    ) -> Result<Self, Error> {
        let host = host.into();
        if !valid_host(&host) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Network { host, port, tls })
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File { path } => Some(path),
            Self::Network { .. } => None,
        }
    }

    pub fn host(&self) -> Option<&str> {
        match self {
            Self::File { .. } => None,
            Self::Network { host, .. } => Some(host),
        }
    }

    pub fn port(&self) -> Option<NonZeroU16> {
        match self {
            Self::File { .. } => None,
            Self::Network { port, .. } => Some(*port),
        }
    }

    pub fn tls(&self) -> Option<DatabaseTls> {
        match self {
            Self::File { .. } => None,
            Self::Network { tls, .. } => Some(*tls),
        }
    }

    pub fn is_memory(&self) -> bool {
        matches!(self, Self::File { path } if path == Path::new(":memory:"))
    }
}

/// A saved database connection. It contains routing metadata and an opaque
/// credential reference, never credential bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatabaseProfile {
    id: ConnectionId,
    name: String,
    engine: DatabaseEngine,
    endpoint: DatabaseEndpoint,
    database: String,
    username: Option<String>,
    credential: Option<SecretRef>,
    tls_root: Option<PathBuf>,
    read_only: bool,
    create_if_missing: bool,
}

impl DatabaseProfile {
    pub fn new(
        id: ConnectionId,
        name: impl Into<String>,
        engine: DatabaseEngine,
        endpoint: DatabaseEndpoint,
        database: impl Into<String>,
        username: Option<String>,
        credential: Option<SecretRef>,
    ) -> Result<Self, Error> {
        let name = name.into();
        let database = database.into();
        if !valid_label(&name) {
            return Err(Error::InvalidInput);
        }
        match (engine, &endpoint) {
            (DatabaseEngine::Sqlite, DatabaseEndpoint::File { .. }) => {
                if !database.is_empty() || username.is_some() || credential.is_some() {
                    return Err(Error::InvalidInput);
                }
            }
            (DatabaseEngine::Sqlite, DatabaseEndpoint::Network { .. }) => {
                return Err(Error::InvalidInput);
            }
            (_, DatabaseEndpoint::File { .. }) => return Err(Error::InvalidInput),
            (_, DatabaseEndpoint::Network { .. }) => {
                if database.is_empty()
                    || database.len() > MAX_LABEL_BYTES
                    || database.chars().any(char::is_control)
                    || username.as_deref().is_some_and(|value| !valid_label(value))
                {
                    return Err(Error::InvalidInput);
                }
            }
        }
        Ok(Self {
            id,
            name,
            engine,
            endpoint,
            database,
            username,
            credential,
            tls_root: None,
            read_only: false,
            create_if_missing: false,
        })
    }

    /// Trust an additional PEM or DER certificate authority for this network
    /// profile. The path is metadata; the adapter reads it only while opening a
    /// TLS connection. TLS must be required, and SQLite profiles cannot carry a
    /// TLS root.
    pub fn with_tls_root(mut self, path: impl Into<PathBuf>) -> Result<Self, Error> {
        if self.engine == DatabaseEngine::Sqlite
            || self.endpoint.tls() != Some(DatabaseTls::Required)
        {
            return Err(Error::InvalidInput);
        }
        let path = path.into();
        let bytes = path.as_os_str().as_encoded_bytes();
        if bytes.is_empty()
            || bytes.len() > MAX_PATH_BYTES
            || bytes.contains(&0)
            || !path.is_absolute()
            || path.to_string_lossy().chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        self.tls_root = Some(path);
        Ok(self)
    }

    /// Set the connection's access policy. A read-only profile never creates a
    /// database file. Network engines cannot create a missing database implicitly.
    pub fn with_access(mut self, read_only: bool, create_if_missing: bool) -> Result<Self, Error> {
        if (read_only && create_if_missing)
            || (create_if_missing && self.engine != DatabaseEngine::Sqlite)
        {
            return Err(Error::InvalidInput);
        }
        self.read_only = read_only;
        self.create_if_missing = create_if_missing;
        Ok(self)
    }

    pub const fn id(&self) -> ConnectionId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn engine(&self) -> DatabaseEngine {
        self.engine
    }

    pub const fn endpoint(&self) -> &DatabaseEndpoint {
        &self.endpoint
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    pub const fn credential(&self) -> Option<SecretRef> {
        self.credential
    }

    pub fn tls_root(&self) -> Option<&Path> {
        self.tls_root.as_deref()
    }

    pub const fn read_only(&self) -> bool {
        self.read_only
    }

    pub const fn create_if_missing(&self) -> bool {
        self.create_if_missing
    }
}

/// Resolve the profile's credential through an owner-scoped secret store.
///
/// `SecretStore::read` is blocking. Run this on an application-owned blocking
/// worker, not on the async executor. The returned bytes are only for the
/// adapter that opens the connection; do not log or persist them.
pub fn resolve_credential(
    store: &dyn SecretStore,
    owner: Owner,
    profile: &DatabaseProfile,
) -> Result<Option<SecretBytes>, Error> {
    let Some(reference) = profile.credential() else {
        return Ok(None);
    };
    if profile.engine() == DatabaseEngine::Sqlite {
        return Err(Error::InvalidInput);
    }
    store.read(owner, reference).map(Some)
}

fn valid_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_LABEL_BYTES
        && !text.chars().any(char::is_control)
        && !text.trim().is_empty()
}

/// A bare host or IP address, without user info, a path or an embedded port.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_BYTES
        && !host
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        && !host.contains(['@', '/', '?', '#', '\\'])
        && (!host.contains(':') || host.parse::<std::net::Ipv6Addr>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU16;
    use termera_domain::{TenantId, UserId};

    fn owner() -> Owner {
        Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(2).unwrap(),
        }
    }

    fn id() -> ConnectionId {
        ConnectionId::new(9).unwrap()
    }

    fn reference() -> SecretRef {
        SecretRef::new(7).unwrap()
    }

    struct FixtureStore;

    impl SecretStore for FixtureStore {
        fn read(&self, owner: Owner, reference: SecretRef) -> Result<SecretBytes, Error> {
            if owner == self::owner() && reference == self::reference() {
                SecretBytes::new(b"fixture-password".to_vec())
            } else {
                Err(Error::NotFound)
            }
        }

        fn write(
            &self,
            _owner: Owner,
            _reference: SecretRef,
            _secret: &SecretBytes,
        ) -> Result<(), Error> {
            Err(Error::Unsupported)
        }

        fn delete(&self, _owner: Owner, _reference: SecretRef) -> Result<(), Error> {
            Err(Error::Unsupported)
        }
    }

    #[test]
    fn sqlite_profiles_use_files_and_never_hold_a_password() {
        let memory = DatabaseProfile::new(
            id(),
            "Scratch",
            DatabaseEngine::Sqlite,
            DatabaseEndpoint::sqlite_memory(),
            "",
            None,
            None,
        )
        .unwrap();
        assert!(memory.endpoint().is_memory());
        assert_eq!(memory.engine().name(), "sqlite");
        assert_eq!(
            DatabaseProfile::new(
                id(),
                "Scratch",
                DatabaseEngine::Sqlite,
                DatabaseEndpoint::sqlite_memory(),
                "",
                None,
                Some(reference())
            ),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DatabaseProfile::new(
                id(),
                "Scratch",
                DatabaseEngine::Sqlite,
                DatabaseEndpoint::sqlite_memory(),
                "main",
                None,
                None
            ),
            Err(Error::InvalidInput)
        );
        let absolute = std::env::temp_dir().join("termera-profile.sqlite");
        let file = DatabaseEndpoint::sqlite(&absolute).unwrap();
        assert_eq!(file.path(), Some(absolute.as_path()));
        assert_eq!(
            DatabaseEndpoint::sqlite("relative.sqlite"),
            Err(Error::InvalidInput)
        );
        assert_eq!(DatabaseEndpoint::sqlite(""), Err(Error::InvalidInput));
    }

    #[test]
    fn network_profiles_require_a_database_and_keep_the_credential_reference() {
        let endpoint = DatabaseEndpoint::network(
            "db.example",
            NonZeroU16::new(5432).unwrap(),
            DatabaseTls::Required,
        )
        .unwrap();
        let profile = DatabaseProfile::new(
            id(),
            "Primary",
            DatabaseEngine::PostgreSql,
            endpoint,
            "app",
            Some("reader".into()),
            Some(reference()),
        )
        .unwrap();
        assert_eq!(profile.engine(), DatabaseEngine::PostgreSql);
        assert_eq!(profile.database(), "app");
        assert_eq!(profile.username(), Some("reader"));
        assert_eq!(profile.credential(), Some(reference()));
        assert_eq!(profile.endpoint().tls(), Some(DatabaseTls::Required));
        assert_eq!(
            DatabaseProfile::new(
                id(),
                "Primary",
                DatabaseEngine::PostgreSql,
                DatabaseEndpoint::network(
                    "db.example",
                    NonZeroU16::new(5432).unwrap(),
                    DatabaseTls::Required
                )
                .unwrap(),
                "",
                None,
                None
            ),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            DatabaseEndpoint::network(
                "db example",
                NonZeroU16::new(5432).unwrap(),
                DatabaseTls::Required
            ),
            Err(Error::InvalidInput)
        );
    }

    #[test]
    fn access_policy_rejects_implicit_creation_and_read_only_creation() {
        let sqlite = DatabaseProfile::new(
            id(),
            "File",
            DatabaseEngine::Sqlite,
            DatabaseEndpoint::sqlite_memory(),
            "",
            None,
            None,
        )
        .unwrap();
        assert!(sqlite.clone().with_access(false, true).is_ok());
        assert_eq!(
            sqlite.clone().with_access(true, true),
            Err(Error::InvalidInput)
        );
        assert!(sqlite.with_access(true, false).unwrap().read_only());
        let network = DatabaseProfile::new(
            id(),
            "Remote",
            DatabaseEngine::PostgreSql,
            DatabaseEndpoint::network(
                "db.example",
                NonZeroU16::new(5432).unwrap(),
                DatabaseTls::Required,
            )
            .unwrap(),
            "app",
            None,
            None,
        )
        .unwrap();
        assert_eq!(network.with_access(false, true), Err(Error::InvalidInput));
    }

    #[test]
    fn tls_roots_require_a_network_profile_with_required_tls() {
        let required = DatabaseProfile::new(
            id(),
            "Primary",
            DatabaseEngine::PostgreSql,
            DatabaseEndpoint::network(
                "db.example",
                NonZeroU16::new(5432).unwrap(),
                DatabaseTls::Required,
            )
            .unwrap(),
            "app",
            Some("reader".into()),
            None,
        )
        .unwrap();
        let root = std::env::temp_dir().join("termera-ca.pem");
        let with_root = required.clone().with_tls_root(root.clone()).unwrap();
        assert_eq!(with_root.tls_root(), Some(root.as_path()));
        assert_eq!(
            required.clone().with_tls_root("relative-ca.pem"),
            Err(Error::InvalidInput)
        );
        let disabled = DatabaseProfile::new(
            id(),
            "Clear",
            DatabaseEngine::PostgreSql,
            DatabaseEndpoint::network(
                "db.example",
                NonZeroU16::new(5432).unwrap(),
                DatabaseTls::Disabled,
            )
            .unwrap(),
            "app",
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            disabled.with_tls_root(root.clone()),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            memory_profile().with_tls_root(root),
            Err(Error::InvalidInput)
        );
    }

    fn memory_profile() -> DatabaseProfile {
        DatabaseProfile::new(
            id(),
            "Memory",
            DatabaseEngine::Sqlite,
            DatabaseEndpoint::sqlite_memory(),
            "",
            None,
            None,
        )
        .unwrap()
    }

    #[test]
    fn credentials_are_resolved_only_for_the_owning_account() {
        let profile = DatabaseProfile::new(
            id(),
            "Primary",
            DatabaseEngine::PostgreSql,
            DatabaseEndpoint::network(
                "db.example",
                NonZeroU16::new(5432).unwrap(),
                DatabaseTls::Required,
            )
            .unwrap(),
            "app",
            Some("reader".into()),
            Some(reference()),
        )
        .unwrap();
        let store = FixtureStore;
        let secret = resolve_credential(&store, owner(), &profile)
            .unwrap()
            .unwrap();
        assert_eq!(secret.as_bytes(), b"fixture-password");
        let other = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(3).unwrap(),
        };
        assert_eq!(
            resolve_credential(&store, other, &profile).unwrap_err(),
            Error::NotFound
        );
        assert!(!format!("{profile:?}").contains("fixture-password"));
        let anonymous = DatabaseProfile::new(
            id(),
            "Anonymous",
            DatabaseEngine::PostgreSql,
            DatabaseEndpoint::network(
                "db.example",
                NonZeroU16::new(5432).unwrap(),
                DatabaseTls::Required,
            )
            .unwrap(),
            "app",
            None,
            None,
        )
        .unwrap();
        assert!(
            resolve_credential(&store, owner(), &anonymous)
                .unwrap()
                .is_none()
        );
    }
}
