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

/// Device-local native display choices. Never included in a portable archive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalPreferences {
    pub font_px: u8,
    pub history_lines: u16,
    /// 0 is underline, 1 is bar, 2 is block. Stable local schema values.
    pub cursor_shape: u8,
    pub cursor_blink: bool,
}

impl Default for TerminalPreferences {
    fn default() -> Self {
        Self {
            font_px: 14,
            history_lines: 500,
            cursor_shape: 0,
            cursor_blink: false,
        }
    }
}

impl TerminalPreferences {
    pub const HISTORY: [u16; 4] = [300, 500, 1500, 5000];
    pub const FONTS: std::ops::RangeInclusive<u8> = 11..=22;

    pub fn validate(self) -> Result<Self, Error> {
        if Self::FONTS.contains(&self.font_px)
            && Self::HISTORY.contains(&self.history_lines)
            && self.cursor_shape <= 2
        {
            Ok(self)
        } else {
            Err(Error::InvalidInput)
        }
    }
}

impl SqliteStore {
    pub async fn terminal_preferences(
        &self,
        request: RequestContext<'_>,
    ) -> Result<TerminalPreferences, Error> {
        self.read(request, |db, owner| {
            db.query_row(
                "SELECT font_px, history_lines, cursor_shape, cursor_blink FROM terminal_preferences
                 WHERE tenant = ?1 AND user = ?2",
                params![owner.tenant_id.to_string(), owner.user_id.to_string()],
                |row| {
                    Ok(TerminalPreferences {
                        font_px: row.get(0)?,
                        history_lines: row.get(1)?,
                        cursor_shape: row.get(2)?,
                        cursor_blink: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(database_error)?
            .unwrap_or_default()
            .validate()
        })
        .await
    }

    pub async fn save_terminal_preferences(
        &self,
        request: RequestContext<'_>,
        preferences: TerminalPreferences,
    ) -> Result<(), Error> {
        preferences.validate()?;
        self.write(request, move |db, owner| {
            db.execute(
                "INSERT INTO terminal_preferences (tenant, user, font_px, history_lines, cursor_shape, cursor_blink)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (tenant, user) DO UPDATE SET
                 font_px = excluded.font_px, history_lines = excluded.history_lines,
                 cursor_shape = excluded.cursor_shape, cursor_blink = excluded.cursor_blink",
                params![
                    owner.tenant_id.to_string(),
                    owner.user_id.to_string(),
                    preferences.font_px,
                    preferences.history_lines,
                    preferences.cursor_shape,
                    preferences.cursor_blink
                ],
            )
            .map(|_| ())
            .map_err(database_error)
        })
        .await
    }
}

/// Local desktop copy behaviour. Never persist paths, grants or a transfer queue.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransferPreferences {
    /// Choose an unused sibling when a pane already lists the destination.
    pub keep_both: bool,
    /// Drop a checkpoint only on explicit retry, instead of verifying and resuming.
    pub restart: bool,
}

impl SqliteStore {
    pub async fn transfer_preferences(
        &self,
        request: RequestContext<'_>,
    ) -> Result<TransferPreferences, Error> {
        self.read(request, |db, owner| {
            db.query_row(
                "SELECT keep_both, restart FROM transfer_preferences WHERE tenant = ?1 AND user = ?2",
                params![owner.tenant_id.to_string(), owner.user_id.to_string()],
                |row| Ok(TransferPreferences {
                    keep_both: row.get(0)?,
                    restart: row.get(1)?,
                }),
            ).optional().map(Option::unwrap_or_default).map_err(database_error)
        }).await
    }

    pub async fn save_transfer_preferences(
        &self,
        request: RequestContext<'_>,
        preferences: TransferPreferences,
    ) -> Result<(), Error> {
        self.write(request, move |db, owner| {
            db.execute(
                "INSERT INTO transfer_preferences (tenant, user, keep_both, restart)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT (tenant, user) DO UPDATE SET
                 keep_both = excluded.keep_both, restart = excluded.restart",
                params![
                    owner.tenant_id.to_string(),
                    owner.user_id.to_string(),
                    preferences.keep_both,
                    preferences.restart
                ],
            )
            .map(|_| ())
            .map_err(database_error)
        })
        .await
    }
}
