# SPDX-License-Identifier: GPL-3.0-only

# The settings page selects the language for application controls and messages.
settings-title = Settings
language-label = Language
language-system-default = System default
language-english = English
language-simplified-chinese = 简体中文

# The profile name is user-provided. Preserve it as supplied in every language.
connection-open = Connect to { $profile }
connection-count =
    { $count ->
        [one] { $number } connection
       *[other] { $number } connections
    }
# A calendar date that the application already formatted for the current language.
recent-activity = Last activity { $date }
locale-save-error = Language preference could not be saved.

# The native shell chrome.
shell-commands = Commands
shell-search-commands = Search commands
shell-no-commands = No commands match.
shell-connections = Connections
shell-workspace = Workspace
shell-activity = Activity
shell-no-connections = No saved connections.
shell-no-panes = No open panes.
shell-no-activity = No active sessions.
shell-create-connection = Create connection
shell-open-connection = Open connection
shell-open-terminal = Open terminal
shell-open-files = Open files
shell-open-desktop = Open remote desktop
shell-split-right = Split right
shell-split-below = Split below
shell-close-pane = Close pane
shell-close-tab = Close tab
shell-reattach = Reattach
shell-end-session = End session
shell-cancel = Cancel
shell-save = Save
shell-name = Connection name
shell-host = Host (optional for a local shell)
shell-legal = About and legal
shell-license-text = GNU General Public License, version 3
shell-copyright = Copyright © 2026 the Termera contributors.
shell-warranty = Termera comes with no warranty. You may redistribute and modify it under GPL version 3.
shell-local-shell = Local shell
shell-detached = Detached
shell-active = Active
shell-preview-session = Preview session
shell-working = Working…
shell-failed = The action could not be completed.
shell-invalid-connection = Enter a connection name and a bare hostname or IP address.
shell-permission-denied = Permission denied.
shell-resource-limit = The workspace has reached its session or pane limit.
shell-end-confirmation = End the session for { $profile }?
shell-open-command = Open { $profile }
shell-terminal-capture = Capture input
shell-terminal-release = Release input
shell-terminal-input = Terminal input
shell-terminal-select = Select text
shell-terminal-find = Find in terminal
shell-terminal-match-position = Match { $index } of { $count }
shell-terminal-no-matches = No matches
shell-terminal-broadcast = Broadcast input
shell-terminal-open-link = Open link
shell-terminal-link-open-error = Could not open the link.
