# SPDX-License-Identifier: GPL-3.0-only

# The settings page selects the language for application controls and messages.

settings-title = Settings
language-label = Language
language-system-default = System default
language-fallback = Fallback language for missing translations
shell-theme-high-contrast = High contrast
language-english = English
language-simplified-chinese = 简体中文

native-ai-title = AI chats
native-ai-hide = Hide AI panel
native-ai-jump = Go to bound terminal
native-ai-history = History
native-ai-model = AI model
native-ai-configure = Choose a gateway to start chatting.
native-ai-gateway = Gateway and models
native-ai-address = Gateway URL
native-ai-names = Model IDs, separated by commas
native-ai-apply = Apply until exit
native-ai-applied = Applied for this run.
native-ai-invalid = Check the URL, key and 1–16 distinct model IDs.
native-ai-protocol = Protocol
native-ai-local = Local OpenAI · HTTP
native-ai-key = API key
native-ai-save = Save and replace gateway
native-ai-load = Load saved gateway
native-ai-forget = Forget saved gateway
native-ai-remove = Confirm removal
native-ai-using-vault = Using the gateway from the system credential store.
native-ai-removed = Saved gateway removed.
native-ai-unavailable = Could not access the system credential store.
native-ai-missing = No saved gateway found.
native-ai-working = Accessing the system credential store…
native-ai-locked = Close chats with messages or drafts before changing the gateway.
native-ai-sensitive = Remove sensitive information before sending.
web-ai-title = AI workspace
web-ai-new = New chat
web-ai-close = Close chat
web-ai-confirm = Close this chat and discard its history and draft?
web-ai-target = Bind to SSH session
web-ai-empty = Connect to an SSH host first.
web-ai-unavailable = This SSH session is no longer active. Start a new chat after reconnecting.
web-ai-privacy = Only your messages go to the model. No terminal output is shared or commands executed.
web-ai-disabled = No model configured on this server.
web-ai-prompt = Ask a question. Omit secrets.
web-ai-failed = No complete response. Check the model service before sending again.
web-ai-waiting = Waiting for a reply…
web-ai-stopped = Reply stopped.
web-ai-stop = Stop reply
web-ai-you = You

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
shell-hosts = Hosts
shell-find-hosts = Find hosts
shell-operations-workspace = Operations workspace
shell-local-workspace = Local workspace
shell-connections = Connections
shell-workspace = Workspace
shell-activity = Activity
shell-saved-connections = Saved connections
shell-search-connections = Search connections
shell-protocol = Protocol
shell-general = General
shell-appearance = Appearance
shell-theme = Interface theme
shell-theme-system = System default
shell-theme-light = Light
shell-theme-dark = Dark
shell-theme-save-error = Theme preference could not be saved.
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
shell-host = Host or host:port (optional for a local shell)
shell-port = Port (optional)
shell-username = Account or access key id
shell-server-url = Collection URL, for example https://dav.example/files/
shell-endpoint = HTTPS endpoint, for example https://s3.example
shell-region = Region
shell-bucket = Bucket
shell-prefix = Path prefix inside the bucket (optional)
shell-access-key = Access key id
shell-insecure-ftp = Clear-text FTP sends the password without encryption.
shell-legal = About and legal
shell-license-text = GNU General Public License, version 3
shell-copyright = Copyright © 2026 the Termera contributors.
shell-warranty = Termera comes with no warranty. You may redistribute and modify it under GPL version 3.
shell-local-shell = Local shell
shell-address-column = Address
shell-shell-default = Default shell
shell-detached = Detached
shell-active = Active
shell-inactive = Inactive
shell-all-connections = All
shell-recent-connections = Recent
shell-new-tab = Open a connection
shell-files-open-full = Open full Files view
shell-favorite = Favorite
shell-unfavorite = Remove from favorites
shell-copy-address = Copy address
shell-edit-connection = Edit connection
shell-delete-connection = Delete connection
shell-connection-menu-unavailable = Unavailable for this connection
shell-required-field = Required
shell-connection-saved = Connection saved.
shell-connection-deleted = Connection deleted.
shell-favorite-saved = Favorite updated.
shell-address-copied = Address copied.
shell-group = Group
shell-all-groups = All groups
shell-tags = Tags
shell-ungrouped = Ungrouped
shell-group-placeholder = Optional group
shell-tags-hint = Comma-separated tags
shell-preview-session = Preview session
shell-working = Working…
shell-failed = The action could not be completed.
shell-invalid-connection = Check the connection name and the endpoint details.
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

shell-ssh-account = SSH account
shell-ssh-login-unknown-title = New host key
shell-ssh-login = SSH sign-in
shell-ssh-password = Password
shell-ssh-trust-connect = Trust key and connect
shell-ssh-connect = Connect
shell-ssh-fingerprint = Verified SHA256 host key
shell-ssh-fingerprint-info = Compare this value with the host through a trusted channel before trusting a new key.
shell-ssh-fingerprint-observed = Offered host key
shell-ssh-fingerprint-changed = The host presented a different key than the one you saved.
shell-ssh-host-unknown = This host has no saved key yet. Enter the SHA256 fingerprint you verified out of band.
shell-ssh-auth-failed = Sign-in was refused. Check the account and password.
shell-ssh-connect-failed = The SSH connection could not be opened.
shell-ssh-connect-cancelled = Connection cancelled.

# Web terminal workspace controls and status messages.
workspace-page-title = Terminal workspace · Termera
workspace-skip-main = Skip to workspace
workspace-heading = Termera
workspace-notes-toggle = Workspace notes
workspace-note-token = Enter a 64-character hexadecimal access token. The token stays in memory only and is never written to browser storage, URLs, or logs.
workspace-note-session = Disconnected sessions remain available on the server for 10 seconds for manual reconnect without resending input. Output is capped at 64 Ki characters per session.
workspace-destinations = Workspace navigation
workspace-no-matches = No matching connections
workspace-clear-search = Clear search
workspace-back-connections = Back to connections
workspace-cancel-connection = Cancel connection
workspace-session-actions = Session actions
workspace-copy-output = Copy terminal output
workspace-output-copied = Terminal output copied
workspace-copy-unavailable = Use the system copy action to copy selected output
workspace-output-latest = Return to latest output
workspace-reopen-host = Reconnect to host
workspace-host-trust-error = Ask the deployment administrator to verify the host key
terminal-more-keys = More terminal keys
terminal-paste = Paste

access-heading = Access
access-token-label = Access token
access-submit = Authenticate
access-authenticated = Authenticated
access-clear = Clear token
access-token-invalid = Enter a 64-character hexadecimal token.

connections-heading = Connections
connections-refresh = Refresh connections
connections-empty-unauthenticated = Authenticate to load available connections.
connections-focus-token = Enter access token
connections-empty = No connections available.
protocol-local-shell = Local shell
protocol-ssh = SSH
protocol-vnc = VNC
capability-terminal-unavailable = Terminal unsupported

terminal-heading = Terminal
sessions-list-label = Open sessions
terminal-empty = No active terminal session.
terminal-open-action = Open terminal
session-reconnect = Reconnect
session-end = End session

session-state-created = Created
session-state-connecting = Connecting
session-state-active = Active
session-state-reconnecting = Reconnecting
session-state-closing = Closing
session-state-closed = Closed
session-state-failed = Failed

stream-state-connecting = Stream connecting
stream-state-connected = Stream connected
stream-state-disconnected = Stream disconnected
stream-state-closed = Stream closed

# The profile name is user-provided. Preserve it as supplied in every language.
terminal-output-label = Terminal output for { $profile }
terminal-missed-output = Stream was interrupted; output during disconnection may be missing.
# Count of skipped output chunks reported by the server as a decimal string.
terminal-gap-skipped = Stream skipped { $skipped } output chunks.
# Formatted character limit for the per-session terminal buffer.
terminal-output-truncated = Retaining the latest { $limit } characters.

terminal-input-label = Terminal input
terminal-send = Send
terminal-input-too-long = Input exceeds the 4,096-byte UTF-8 frame limit.
terminal-input-busy = Send queue is busy; input was not resent.
terminal-input-disconnected = Reconnect the stream before sending input.
terminal-zmodem-receive = Receive a file with ZMODEM
terminal-zmodem-send = Send { $name } with ZMODEM
terminal-zmodem-send-many = Send { $count } files with ZMODEM
terminal-zmodem-sent = Sent { $name }
terminal-zmodem-sent-many = Sent { $count } files
terminal-zmodem-cancel = Cancel ZMODEM transfer
terminal-zmodem-waiting = Waiting for the ZMODEM sender…
terminal-zmodem-receiving = Receiving { $name } ({ $bytes } bytes)
terminal-zmodem-sending = Sending { $name } ({ $bytes } bytes)
terminal-zmodem-completed = Received { $name }
terminal-zmodem-conflict = A file with that name already exists.
terminal-zmodem-failed = The ZMODEM transfer failed.
terminal-zmodem-cancelled = The ZMODEM transfer was cancelled.
terminal-zmodem-no-folder = Open a local folder in Files before receiving a file.

status-authenticated = Access token verified.
status-token-cleared = Access token cleared from memory.
# The profile name is user-provided. Preserve it as supplied in every language.
status-session-opened = Opened terminal session for { $profile }.
status-session-disconnected = Stream disconnected for { $profile }. Reconnect within 10 seconds to resume.
status-session-reconnected = Reconnected stream for { $profile }.
status-session-ended = Ended terminal session for { $profile }.

error-unauthorized = Access token was rejected or expired.
error-not-found = Connection or session was not found. Disconnected sessions expire after 10 seconds.
error-resource-exhausted = Resource limit reached; wait before retrying.
error-conflict = Session stream is already attached elsewhere.
error-invalid-input = Request was rejected due to invalid input.
error-unsupported = Requested capability is not supported.
error-deadline-exceeded = Request timed out.
error-unavailable = Service or session transport is currently unavailable.
error-network = Network request failed.
# Stable machine-readable error code returned by the server.
error-unexpected = Operation failed ({ $code }).

# Appropriate Legal Notices for the Web workspace (GPLv3 section 5(d)). The locale adapter formats $date.
workspace-footer = Copyright © 2026 Termera contributors · Provided without warranty. You may redistribute it under GNU GPLv3 (GPL-3.0-only) · { $date }
workspace-license-link = Full GNU GPLv3 license

files-title = Files
files-unmounted = No local folder is open.
files-selected-folder = Selected folder
files-open-folder = Open folder
files-change-folder = Change folder
files-folder-path = Absolute folder path
files-directory = Folder
files-link = Symbolic link
files-other = Special file
files-size = { $bytes } bytes
files-invalid-path = Enter an absolute folder path.
files-not-found = The file or folder is unavailable.
files-destination-exists = A file with this name already exists in the destination.
files-copy-cancelled = Copy cancelled.
files-copy-complete = Transfers complete.
files-copy-queue-capacity =
    { $count ->
        [0] The transfer queue is full.
        [one] The transfer queue can accept one more file.
       *[other] The transfer queue can accept { $count } more files.
    }
files-timed-out = The file operation timed out.
files-remote-host-unknown = Enter the verified SSH host fingerprint.
files-remote-host-mismatch = The SSH host fingerprint does not match.
files-remote-auth-failed = Authentication failed. Check the account and the secret.
files-remote-invalid-login = Check the account details and, for SSH, the verified fingerprint.
files-remote-connect-cancelled = Connection cancelled.
files-operation-unsupported = This file operation is unavailable on the selected filesystem or server.
files-entry-delete-file = Delete { $name }?
files-entry-delete-folder = Delete empty folder { $name }?
files-entry-invalid-name = Enter a single file or folder name.
files-entry-name-taken = That name is already in use.
files-entry-created = Folder created.
files-entry-renamed = Entry renamed.
files-entry-deleted = Entry deleted.
files-entry-refresh = Change saved. Refresh the folder to update the list.
files-entry-delete-batch = Delete { $count } items? Only empty folders can be deleted.
files-entry-batch-deleted = Deleted { $deleted } items.
files-entry-batch-refresh = Deleted { $deleted } items. Refresh the folder to update the list.
files-entry-batch-partial = Deleted { $deleted } of { $total } items. { $reason }
files-entry-batch-partial-refresh = Deleted { $deleted } of { $total } items. { $reason } Refresh the folder to check the result.
files-left = Left pane
files-right = Right pane
files-filter-loaded = Filter loaded names
files-entries = Folder entries
files-file = File
files-empty = This folder is empty.
files-go-up = Parent folder
files-refresh = Refresh
files-load-more = Load more
files-copy-to-other = Copy to other pane
files-cancel-copy = Stop transfer
files-loading = Loading files…
files-copy-in-progress = Copying { $name }…
files-transfer-paused = Transfer paused.
files-transfer-source-changed = The source and partial file no longer match. Start a new transfer.
native-diagnostics = Diagnostics
native-copy-diagnostics = Copy diagnostics
native-transfer-settings = Files and transfers
native-transfer-conflict = Listed name conflicts
native-transfer-ask = Ask every time
native-transfer-number = Add a number
native-transfer-retry = Retry interrupted copy
native-transfer-resume = Verify and resume
native-transfer-restart = Restart from zero
native-transfer-save-error = Could not save transfer settings.
native-transfer-review = Review
native-transfer-remove = Remove
files-queued = { $count } queued
files-clear-queue = Clear queue
files-retry-copy = Retry copy
files-resume-transfer = Resume transfer
files-discard-partial = Discard partial
files-choose-ssh = Choose SSH connection
files-remote-choose = Choose a saved connection
files-remote-connect = Connect
files-remote-connecting = Connecting…
files-scp-open = Transfer with SCP
files-sftp-browse = Browse with SFTP
files-scp-local-path = File path in the selected folder
files-scp-remote-path = File path in the remote home folder
files-scp-upload = Upload file
files-scp-download = Download file
files-scp-invalid-path = Enter two relative file paths using / between folders.
files-remote-disconnect = Disconnect
files-remote-username = Account
files-remote-password = Password
files-remote-secret-key = Secret access key
files-remote-fingerprint = Verified SHA256 host fingerprint (optional if trusted)
files-remote-fingerprint-info = Get the SHA256 fingerprint through a trusted channel. Leave this field blank to reuse a saved fingerprint.
files-remote-upload = Upload
files-remote-download = Download
files-entry-create = New folder
files-entry-rename = Rename
files-entry-delete = Delete
files-entry-name = Name
files-preview-action = Preview
files-preview-close = Close preview
files-preview-edit = Edit a copy
files-preview-edit-original = Edit
files-preview-save = Save copy
files-preview-save-original = Save original
files-preview-discard = Discard draft
files-preview-name = New file name
files-preview-content = File content
files-preview-too-large = The text exceeds 64 KiB.
files-preview-not-text = Use plain UTF-8 text.
files-preview-saved = Copy saved.
files-preview-saved-refresh = Copy saved. Refresh the folder to update the list.
files-preview-original-saved = File saved.
files-preview-original-saved-refresh = File saved. Refresh the folder to update the list.
files-preview-original-conflict = The original changed or is in use. Save a copy to keep your edits.
files-preview-original-unsupported = Save original is unavailable for this file or server. Use Save copy.
files-preview-original-unconfirmed = Could not confirm whether the save completed. Save a copy or reopen the file to check.
files-multi-select = Multi-select
files-select-all = Select all
files-clear-selection = Clear selection
files-selected = { $count } selected

# Language names in their own script for the settings selector.
language-traditional-chinese = Traditional Chinese
language-japanese = Japanese
language-korean = Korean
language-german = German
language-french = French
language-spanish = Spanish
language-portuguese-brazil = Portuguese (Brazil)
language-russian = Russian

# Appearance and keyboard settings.
settings-appearance = Appearance
settings-theme = Interface theme
theme-system = Follow system
theme-light = Light
theme-dark = Dark
theme-high-contrast = High contrast
settings-terminal-theme = Terminal theme
settings-terminal-theme-custom = { $name } (custom)
settings-background = Background
background-default = Default
background-color = Solid color
background-image = Image
settings-keybindings = Keyboard shortcuts
settings-keybinding-conflict = That shortcut is already assigned.
settings-fallback-language = Fallback language
settings-migrated = Some older settings were reset to safe defaults.

# Encrypted configuration sync.
sync-title = Sync
sync-status = Sync status
sync-status-unchanged = Everything is up to date.
sync-status-adopted = Received changes from another device.
sync-status-published = Published changes from this device.
sync-status-failed = Sync failed. Try again.
# Count of conflicting items that kept this device's version.
sync-conflict-count =
    { $count ->
        [one] { $count } conflicting item kept this device's version.
       *[other] { $count } conflicting items kept this device's version.
    }
sync-encrypted = Configuration is encrypted before it leaves this device.
sync-transport-unsupported = This transport is not available yet.
sync-transport-git = Git
sync-transport-webdav = WebDAV
sync-transport-sftp = SFTP
sync-transport-s3 = S3
sync-transport-smb = SMB
sync-smb-unavailable = SMB sync is unavailable until the upstream dependency is released.

web-approved = Approved SSH destination
web-users = User permissions
web-manage = Use and manage profiles
web-use = Use existing profiles
web-disabled = Revoke access
web-limit = Choose a file of at most 4 MiB.
web-ended = Session ended after service restart.
web-delete = Delete this connection?
web-vt = Interactive terminal
web-transcript = Text history
web-check = SHA-256 verification failed.
web-refresh = Refresh before retrying a cancelled change.

web-page-prev = Previous page
web-page-next = Next page
web-dock-width = Tool panel width
web-file-confirm = Replace { $name } with this draft?
web-file-discard = Discard unsaved edits?
web-file-changed = The file or connection changed. Reopen it before saving.
web-file-mixed = Mixed line endings. Save a copy with LF line endings.
web-file-filter = Filter this directory
web-file-both = Keep both
web-file-none = No matching files
web-name-desc = Name descending
web-name-asc = Name ascending
native-monitor-start = Monitor this PC
native-monitor-stop = Stop monitoring
native-monitor-memory = Physical memory
native-monitor-network = Network
native-monitor-unavailable = Host counters are unavailable.
native-trust-title = SSH host keys
native-trust-empty = No trusted SSH hosts.
native-trust-remove = Forget key
native-trust-review = Forget this key for future connections? Existing sessions stay connected.
native-trust-conflict = The saved key changed. Review the new fingerprint.
native-command-draft = Terminal draft
native-command-copy = Copy draft
web-ai-draft = Insert into terminal draft
web-ai-draft-help = Select the bound terminal and clear its input first.
web-ai-jump = Open bound terminal
web-dock-tools = Workspace tools
web-dock-close = Close panel
web-transfer-title = Transfers
web-transfer-empty = No active or interrupted transfers.
web-download-handed-off = The download was handed off to the browser.
web-settings-appearance = Appearance and language
web-settings-terminal = Terminal
native-history-new = Scrollback lines for new sessions
native-display-error = Could not save terminal settings.
web-terminal-palette = Terminal palette
web-palette-graphite = Graphite
web-palette-midnight = Midnight
web-palette-paper = Paper
web-terminal-cursor-style = Cursor shape
web-cursor-block = Block
web-cursor-bar = Bar
web-cursor-underline = Underline
web-terminal-font = Terminal font size
web-terminal-scrollback = Scrollback lines
web-terminal-cursor-blink = Blink terminal cursor
native-display-reset = Reset font size, history and cursor
web-terminal-reset = Reset terminal settings
web-settings-files-note = Files transfer one at a time per operator, up to 4 MiB per file. Downloads use your browser's settings.
web-settings-session = Account and session
