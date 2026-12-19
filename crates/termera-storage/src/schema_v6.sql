-- SPDX-License-Identifier: GPL-3.0-only

CREATE TABLE transfer_preferences (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    keep_both INTEGER NOT NULL CHECK (keep_both IN (0, 1)),
    restart INTEGER NOT NULL CHECK (restart IN (0, 1)),
    PRIMARY KEY (tenant, user)
) STRICT, WITHOUT ROWID;
