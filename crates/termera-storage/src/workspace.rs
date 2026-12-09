// SPDX-License-Identifier: GPL-3.0-only

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use termera_domain::{ConnectionId, Error, Owner, RequestContext};

use crate::{SqliteStore, database::database_error, profiles::connection_exists};

pub(crate) const MAX_WORKSPACES: usize = 64;
const MAX_PANES: usize = 64;
const MAX_RECENT: i64 = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedWorkspace {
    name: String,
    profiles: Vec<ConnectionId>,
}

impl SavedWorkspace {
    pub fn new(name: String, profiles: Vec<ConnectionId>) -> Result<Self, Error> {
        if name.trim().is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
            || profiles.len() > MAX_PANES
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self { name, profiles })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn profiles(&self) -> &[ConnectionId] {
        &self.profiles
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceRecord {
    name: String,
    profiles: Vec<String>,
}

impl WorkspaceRecord {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

impl From<SavedWorkspace> for WorkspaceRecord {
    fn from(workspace: SavedWorkspace) -> Self {
        Self {
            name: workspace.name,
            profiles: workspace.profiles.iter().map(ToString::to_string).collect(),
        }
    }
}

impl TryFrom<WorkspaceRecord> for SavedWorkspace {
    type Error = Error;

    fn try_from(record: WorkspaceRecord) -> Result<Self, Self::Error> {
        let profiles = record
            .profiles
            .iter()
            .map(|id| id.parse())
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(record.name, profiles)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecentConnection {
    pub profile: ConnectionId,
    pub opened_at_unix_seconds: i64,
}

impl SqliteStore {
    pub async fn workspaces(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<SavedWorkspace>, Error> {
        self.read(request, workspaces).await
    }

    pub async fn save_workspace(
        &self,
        request: RequestContext<'_>,
        workspace: SavedWorkspace,
    ) -> Result<(), Error> {
        self.write(request, move |db, owner| {
            save_workspace(db, owner, workspace)
        })
        .await
    }

    pub async fn record_connection_opened(
        &self,
        request: RequestContext<'_>,
        recent: RecentConnection,
    ) -> Result<(), Error> {
        self.write(request, move |db, owner| {
            if recent.opened_at_unix_seconds < 0 {
                return Err(Error::InvalidInput);
            }
            if !connection_exists(db, owner, recent.profile)? {
                return Err(Error::NotFound);
            }
            let tenant = owner.tenant_id.to_string();
            let user = owner.user_id.to_string();
            db.execute(
                "INSERT INTO recent_connections (tenant, user, profile, opened_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (tenant, user, profile) DO UPDATE
                 SET opened_at = max(opened_at, excluded.opened_at)",
                params![
                    tenant,
                    user,
                    recent.profile.to_string(),
                    recent.opened_at_unix_seconds
                ],
            )
            .map_err(database_error)?;
            db.execute(
                "DELETE FROM recent_connections WHERE tenant = ?1 AND user = ?2 AND profile IN (
                     SELECT profile FROM recent_connections WHERE tenant = ?1 AND user = ?2
                     ORDER BY opened_at DESC, profile LIMIT -1 OFFSET ?3
                 )",
                params![tenant, user, MAX_RECENT],
            )
            .map_err(database_error)?;
            Ok(())
        })
        .await
    }

    pub async fn recent_connections(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<RecentConnection>, Error> {
        self.read(request, |db, owner| {
            let mut stmt = db
                .prepare(
                    "SELECT profile, opened_at FROM recent_connections
                     WHERE tenant = ?1 AND user = ?2 ORDER BY opened_at DESC, profile LIMIT ?3",
                )
                .map_err(database_error)?;
            let rows = stmt
                .query_map(
                    params![
                        owner.tenant_id.to_string(),
                        owner.user_id.to_string(),
                        MAX_RECENT
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
                )
                .map_err(database_error)?;
            rows.map(|row| {
                let (id, opened_at_unix_seconds) = row.map_err(database_error)?;
                Ok(RecentConnection {
                    profile: id.parse().map_err(|_| Error::Internal)?,
                    opened_at_unix_seconds,
                })
            })
            .collect()
        })
        .await
    }
}

pub(crate) fn workspaces(db: &Connection, owner: Owner) -> Result<Vec<SavedWorkspace>, Error> {
    let mut stmt = db
        .prepare(
            "SELECT name, profiles FROM workspaces WHERE tenant = ?1 AND user = ?2
             ORDER BY name LIMIT ?3",
        )
        .map_err(database_error)?;
    let rows = stmt
        .query_map(
            params![
                owner.tenant_id.to_string(),
                owner.user_id.to_string(),
                (MAX_WORKSPACES + 1) as i64
            ],
            |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(database_error)?;
    let workspaces = rows
        .map(|row| {
            let (name, encoded) = row.map_err(database_error)?;
            let profiles = serde_json::from_str(&encoded).map_err(|_| Error::Internal)?;
            SavedWorkspace::try_from(WorkspaceRecord { name, profiles })
                .map_err(|_| Error::Internal)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if workspaces.len() > MAX_WORKSPACES {
        return Err(Error::ResourceExhausted);
    }
    Ok(workspaces)
}

pub(crate) fn save_workspace(
    db: &Connection,
    owner: Owner,
    workspace: SavedWorkspace,
) -> Result<(), Error> {
    for &id in workspace.profiles() {
        if !connection_exists(db, owner, id)? {
            return Err(Error::NotFound);
        }
    }
    let workspace = WorkspaceRecord::from(workspace);
    let encoded = serde_json::to_string(&workspace.profiles).map_err(|_| Error::Internal)?;
    let changed = db
        .execute(
            "INSERT INTO workspaces (tenant, user, name, profiles)
             SELECT ?1, ?2, ?3, ?4
             WHERE (SELECT count(*) FROM workspaces WHERE tenant = ?1 AND user = ?2) < ?5
                OR EXISTS (SELECT 1 FROM workspaces WHERE tenant = ?1 AND user = ?2 AND name = ?3)
             ON CONFLICT (tenant, user, name) DO UPDATE SET profiles = excluded.profiles",
            params![
                owner.tenant_id.to_string(),
                owner.user_id.to_string(),
                workspace.name,
                encoded,
                MAX_WORKSPACES as i64
            ],
        )
        .map_err(database_error)?;
    if changed == 0 {
        return Err(Error::ResourceExhausted);
    }
    Ok(())
}
