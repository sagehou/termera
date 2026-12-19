-- SPDX-License-Identifier: GPL-3.0-only

ALTER TABLE terminal_preferences ADD COLUMN cursor_shape INTEGER NOT NULL
    DEFAULT 0 CHECK (cursor_shape BETWEEN 0 AND 2);
ALTER TABLE terminal_preferences ADD COLUMN cursor_blink INTEGER NOT NULL
    DEFAULT 0 CHECK (cursor_blink IN (0, 1));
