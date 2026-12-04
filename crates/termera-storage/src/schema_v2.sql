-- SPDX-License-Identifier: GPL-3.0-only

CREATE TABLE ssh_host_keys (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    host TEXT NOT NULL CHECK (length(CAST(host AS BLOB)) BETWEEN 1 AND 253),
    port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
    PRIMARY KEY (tenant, user, host, port)
) STRICT, WITHOUT ROWID;
