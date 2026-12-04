// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};
use termera_domain::{Error, LocalePreference, RequestContext};
use termera_security::Passphrase;

use crate::{
    SavedWorkspace, SqliteStore,
    profiles::{self, MAX_PROFILES, ProfileMetadata},
    workspace::{self, MAX_WORKSPACES, WorkspaceRecord},
};

const FORMAT: &str = "termera-configuration";
const VERSION: u32 = 1;
const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    format: String,
    version: u32,
    connections: Vec<ProfileRecord>,
    locale: Option<String>,
    workspaces: Vec<WorkspaceRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileRecord {
    id: String,
    metadata: ProfileMetadata,
}

impl SqliteStore {
    /// Export portable metadata within the current owner scope.
    pub async fn export_configuration(
        &self,
        request: RequestContext<'_>,
    ) -> Result<Vec<u8>, Error> {
        self.read(request, |db, owner| {
            let archive = Archive {
                format: FORMAT.into(),
                version: VERSION,
                connections: profiles::connections(db, owner)?
                    .iter()
                    .map(|profile| ProfileRecord {
                        id: profile.id().to_string(),
                        metadata: ProfileMetadata::from_profile(profile),
                    })
                    .collect(),
                locale: profiles::locale(db, owner)?.tag().map(str::to_owned),
                workspaces: workspace::workspaces(db, owner)?
                    .into_iter()
                    .map(WorkspaceRecord::from)
                    .collect(),
            };
            let encoded = serde_json::to_vec(&archive).map_err(|_| Error::Internal)?;
            check_size(&encoded)?;
            Ok(encoded)
        })
        .await
    }

    /// Merge an archive atomically. A conflicting profile or workspace aborts the import.
    pub async fn import_configuration(
        &self,
        request: RequestContext<'_>,
        encoded: Vec<u8>,
    ) -> Result<(), Error> {
        check_size(&encoded)?;
        self.write(request, move |db, owner| {
            let archive = decode(&encoded)?;
            for record in archive.connections {
                let id = record.id.parse()?;
                if profiles::connection_exists(db, owner, id)? {
                    return Err(Error::Conflict);
                }
                let profile = record.metadata.into_profile(id, None)?;
                profiles::save_connection(db, owner, &profile)?;
            }

            let mut existing = workspace::workspaces(db, owner)?
                .into_iter()
                .map(|workspace| workspace.name().to_owned())
                .collect::<std::collections::BTreeSet<_>>();
            for record in archive.workspaces {
                let workspace = SavedWorkspace::try_from(record)?;
                if !existing.insert(workspace.name().to_owned()) {
                    return Err(Error::Conflict);
                }
                workspace::save_workspace(db, owner, workspace)?;
            }

            if let Some(tag) = archive.locale {
                let preference = LocalePreference::explicit(&tag)?;
                if profiles::locale(db, owner)?
                    .tag()
                    .is_some_and(|old| old != tag)
                {
                    return Err(Error::Conflict);
                }
                profiles::save_locale(db, owner, &preference)?;
            }
            Ok(())
        })
        .await
    }
}

/// Protect an exported metadata archive. Use an application-owned blocking worker.
pub fn encrypt_configuration(encoded: &[u8], passphrase: &Passphrase) -> Result<Vec<u8>, Error> {
    decode(encoded)?;
    passphrase.encrypt(encoded)
}

/// Authenticate and unwrap an archive before opening a database transaction.
pub fn decrypt_configuration(encrypted: &[u8], passphrase: &Passphrase) -> Result<Vec<u8>, Error> {
    let encoded = passphrase.decrypt(encrypted)?;
    decode(&encoded)?;
    Ok(encoded.to_vec())
}

fn decode(encoded: &[u8]) -> Result<Archive, Error> {
    check_size(encoded)?;
    let archive: Archive = serde_json::from_slice(encoded).map_err(|_| Error::InvalidInput)?;
    if archive.format != FORMAT {
        return Err(Error::InvalidInput);
    }
    if archive.version != VERSION {
        return Err(Error::Unsupported);
    }
    if archive.connections.len() > MAX_PROFILES || archive.workspaces.len() > MAX_WORKSPACES {
        return Err(Error::ResourceExhausted);
    }
    Ok(archive)
}

fn check_size(encoded: &[u8]) -> Result<(), Error> {
    if encoded.len() > MAX_ARCHIVE_BYTES {
        return Err(Error::ResourceExhausted);
    }
    Ok(())
}
