-- SPDX-License-Identifier: GPL-3.0-only

CREATE TABLE terminal_preferences (
    tenant TEXT NOT NULL,
    user TEXT NOT NULL,
    font_px INTEGER NOT NULL CHECK (font_px BETWEEN 11 AND 22),
    history_lines INTEGER NOT NULL CHECK (history_lines IN (300, 500, 1500, 5000)),
    PRIMARY KEY (tenant, user)
) STRICT, WITHOUT ROWID;
