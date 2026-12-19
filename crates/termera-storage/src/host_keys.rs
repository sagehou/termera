// SPDX-License-Identifier: GPL-3.0-only

use rusqlite::{Connection, OptionalExtension, params};
use termera_domain::{
    CapabilityFuture, Error, HostKeyStore, Owner, RequestContext, SshEndpoint, SshFingerprint,
};

use crate::{SqliteStore, database::database_error};

const MAX_HOST_KEYS: i64 = 1024;

fn lookup(
    db: &Connection,
    owner: Owner,
    endpoint: &SshEndpoint,
) -> Result<Option<SshFingerprint>, Error> {
    db.query_row(
        "SELECT fingerprint FROM ssh_host_keys WHERE tenant=?1 AND user=?2 AND host=?3 AND port=?4",
        params![
            owner.tenant_id.to_string(),
            owner.user_id.to_string(),
            endpoint.host(),
            endpoint.port()
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(database_error)
}

impl SqliteStore {
    /// Snapshot of this owner's pinned endpoints only, including keys for
    /// removed profiles. The same hard limit applies when admitting new pins.
    pub async fn trusted_hosts(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<(SshEndpoint, SshFingerprint)>, Error> {
        self.read(request, |db, owner| {
            let mut statement = db
                .prepare(
                    "SELECT host, port, fingerprint FROM ssh_host_keys
                 WHERE tenant = ?1 AND user = ?2 ORDER BY host, port LIMIT ?3",
                )
                .map_err(database_error)?;
            let mut rows = statement
                .query(params![
                    owner.tenant_id.to_string(),
                    owner.user_id.to_string(),
                    MAX_HOST_KEYS
                ])
                .map_err(database_error)?;
            let mut keys = Vec::new();
            while let Some(row) = rows.next().map_err(database_error)? {
                let host: String = row.get(0).map_err(database_error)?;
                let port = std::num::NonZeroU16::new(row.get(1).map_err(database_error)?)
                    .ok_or(Error::InvalidInput)?;
                let endpoint = SshEndpoint::new(&host, port)?;
                if endpoint.host() != host {
                    return Err(Error::InvalidInput);
                }
                keys.push((endpoint, row.get(2).map_err(database_error)?));
            }
            Ok(keys)
        })
        .await
    }
}

impl HostKeyStore for SqliteStore {
    fn trusted_host_key<'a>(
        &'a self,
        request: RequestContext<'a>,
        endpoint: &'a SshEndpoint,
    ) -> CapabilityFuture<'a, Option<SshFingerprint>> {
        let endpoint = endpoint.clone();
        Box::pin(self.read(request, move |db, owner| lookup(db, owner, &endpoint)))
    }

    fn set_trusted_host_key<'a>(
        &'a self,
        request: RequestContext<'a>,
        endpoint: &'a SshEndpoint,
        expected: Option<SshFingerprint>,
        replacement: Option<SshFingerprint>,
    ) -> CapabilityFuture<'a, ()> {
        let endpoint = endpoint.clone();
        Box::pin(self.write(request, move |db, owner| {
            let current = lookup(db, owner, &endpoint)?;
            if current != expected {
                return Err(Error::Conflict);
            }
            if current == replacement {
                return Ok(());
            }
            let tenant = owner.tenant_id.to_string();
            let user = owner.user_id.to_string();
            if let Some(fingerprint) = replacement {
                if current.is_none() {
                    let count: i64 = db.query_row(
                        "SELECT count(*) FROM ssh_host_keys WHERE tenant=?1 AND user=?2",
                        params![tenant, user],
                        |row| row.get(0),
                    ).map_err(database_error)?;
                    if count >= MAX_HOST_KEYS {
                        return Err(Error::ResourceExhausted);
                    }
                }
                db.execute(
                    "INSERT INTO ssh_host_keys VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(tenant, user, host, port) DO UPDATE SET fingerprint=excluded.fingerprint",
                    params![tenant, user, endpoint.host(), endpoint.port(), fingerprint],
                )
            } else {
                db.execute(
                    "DELETE FROM ssh_host_keys WHERE tenant=?1 AND user=?2 AND host=?3 AND port=?4",
                    params![tenant, user, endpoint.host(), endpoint.port()],
                )
            }
            .map(|_| ())
            .map_err(database_error)
        }))
    }
}
