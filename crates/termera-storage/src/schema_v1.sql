-- SPDX-License-Identifier: GPL-3.0-only

CREATE TABLE connection_profiles (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    id TEXT NOT NULL,
    metadata TEXT NOT NULL CHECK (length(CAST(metadata AS BLOB)) <= 4096),
    credential_ref TEXT,
    PRIMARY KEY (tenant, user, id)
) STRICT, WITHOUT ROWID;

CREATE TABLE preferences (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    locale TEXT NOT NULL CHECK (length(locale) <= 255),
    PRIMARY KEY (tenant, user)
) STRICT, WITHOUT ROWID;

CREATE TABLE workspaces (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) <= 256),
    profiles TEXT NOT NULL CHECK (length(profiles) <= 2304),
    PRIMARY KEY (tenant, user, name)
) STRICT, WITHOUT ROWID;

CREATE TABLE recent_connections (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    profile TEXT NOT NULL,
    opened_at INTEGER NOT NULL CHECK (opened_at >= 0),
    PRIMARY KEY (tenant, user, profile),
    FOREIGN KEY (tenant, user, profile) REFERENCES connection_profiles (tenant, user, id)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
