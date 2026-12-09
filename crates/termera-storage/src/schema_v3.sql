-- SPDX-License-Identifier: GPL-3.0-only

CREATE TABLE settings (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    document TEXT NOT NULL CHECK (length(CAST(document AS BLOB)) <= 65536),
    PRIMARY KEY (tenant, user)
) STRICT, WITHOUT ROWID;
