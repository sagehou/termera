// SPDX-License-Identifier: GPL-3.0-only

use rusqlite::{Connection, OptionalExtension, params};
use termera_domain::{Error, Owner, RequestContext};
use termera_settings::SettingsDocument;

use crate::{SqliteStore, database::database_error};

impl SqliteStore {
    /// Read the stored appearance and keybinding document, or safe defaults.
    pub async fn settings(&self, request: RequestContext<'_>) -> Result<SettingsDocument, Error> {
        self.settings_or(request, SettingsDocument::default()).await
    }

    /// Read the owner’s document. A client-specific default applies only when no
    /// document exists; it does not perform a write or change a saved theme.
    pub async fn settings_or(
        &self,
        request: RequestContext<'_>,
        default: SettingsDocument,
    ) -> Result<SettingsDocument, Error> {
        self.read(request, move |db, owner| {
            stored_settings(db, owner).map(|settings| settings.unwrap_or(default))
        })
        .await
    }

    /// Replace the owner's settings document in one transaction.
    pub async fn save_settings(
        &self,
        request: RequestContext<'_>,
        settings: &SettingsDocument,
    ) -> Result<(), Error> {
        let encoded = String::from_utf8(settings.encode()?).map_err(|_| Error::Internal)?;
        self.write(request, move |db, owner| {
            write_settings(db, owner, &encoded)
        })
        .await
    }
}

pub(crate) fn stored_settings(
    db: &Connection,
    owner: Owner,
) -> Result<Option<SettingsDocument>, Error> {
    let stored: Option<String> = db
        .query_row(
            "SELECT document FROM settings WHERE tenant = ?1 AND user = ?2",
            params![owner.tenant_id.to_string(), owner.user_id.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(database_error)?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let decoded = SettingsDocument::decode(stored.as_bytes()).map_err(|error| match error {
        Error::Unsupported => Error::Unsupported,
        _ => Error::Internal,
    })?;
    Ok(Some(decoded.document))
}

pub(crate) fn write_settings(db: &Connection, owner: Owner, encoded: &str) -> Result<(), Error> {
    db.execute(
        "INSERT INTO settings (tenant, user, document) VALUES (?1, ?2, ?3)
         ON CONFLICT (tenant, user) DO UPDATE SET document = excluded.document",
        params![
            owner.tenant_id.to_string(),
            owner.user_id.to_string(),
            encoded
        ],
    )
    .map(|_| ())
    .map_err(database_error)
}

pub(crate) fn remove_settings(db: &Connection, owner: Owner) -> Result<(), Error> {
    db.execute(
        "DELETE FROM settings WHERE tenant = ?1 AND user = ?2",
        params![owner.tenant_id.to_string(), owner.user_id.to_string()],
    )
    .map(|_| ())
    .map_err(database_error)
}
