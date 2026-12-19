# Native shell

P10 implements the Connections, Workspace, Activity and Settings surfaces in Slint. The shell uses the scoped Rust application service and SQLite settings. The desktop terminal build connects real sessions. The shell-only build disables live terminal actions. The Android terminal build uses password SSH and the shared Ghostty renderer. [P10 / #7](https://github.com/sagehou/termera/issues/7) · [Interaction specification](PRODUCT_UX.md)

## Run

```sh
cargo run --locked -p termera-native --features terminal
```

Set up the [pinned Ghostty library](TERMINAL.md) first. On Windows add its bin directory to PATH. Save an SSH endpoint or choose PowerShell or CMD. Edit a saved endpoint to change the next connection. End all sessions for the profile in Activity before deleting it. On narrow screens the login form scrolls above the fixed action buttons. Compare the SSH fingerprint with an independent source before trusting it. Reopening a disconnected terminal keeps its tab, split position and host number. A fresh session starts with broadcast off. Cancelling login or rejecting a changed key leaves the disconnected pane available. Files opens a separate provider for the selected endpoint.

Each pane attaches by owner and session ID. Closing a view detaches it. Use Activity to return to a running session or end it. Reopening a lost connection starts a new shell without resending commands. [P24B evidence](evidence/p24/README.md#p24b-windows-workstation)

On Linux install the Fontconfig and D-Bus development packages. Termera opens its database under the platform's application data directory. Set `TERMERA_DATA_DIR` to use an alternate directory. The Android shell uses the application's internal directory and reads the ordered `LocaleList`. Set the interface language in Settings or select **System default**. About and legal shows the copyright, warranty and redistribution notice and the full GPLv3 license.

Build the Android ARM64 debug APK with `bash scripts/android/build-debug-apk.sh` from the repository root. The build uses Cargo APK 0.10.0, JDK 17, Android API 35, NDK r30 and Build Tools 36.0.0. Slint's prebuilt Skia 0.157 binaries use the r30 C++ runtime. The Linux build also needs patchelf. The default `terminal` build installs the pinned Ghostty library under Cargo's target directory, checks the Internet permission, shared library dependency and SONAME, includes the Ghostty license in assets and signs the APK. Set `TERMERA_ANDROID_FEATURES=shell` for a UI-only build. [Native shell workflow](../.github/workflows/native-shell.yml) · [Slint Android build requirements](https://github.com/slint-ui/slint/issues/14824)

## Components

- Use the canvas behind the panels, subtle borders for inactive panes and the mint accent for active panes and focus. Spacing and radius come from [the Slint theme](../crates/termera-native/ui/tokens.slint). Labels and headings wrap. Surface controls use the built-in Slint semantics and platform focus behavior.
- On desktop, the navigation bar and tab strip scroll horizontally. Below 720 logical pixels the workspace shows the active pane and a pane selector.
- In compact touch mode, tap the active title to switch tabs or panes. Back returns to Connections without ending the session. The single 48 dp header keeps state beside the title. The overflow menu opens Commands, Settings and, when available, Files. It scrolls in short viewports.
- During touch input the key row replaces the capture toolbar. **More terminal keys** switches banks in place; swipe horizontally for overflow keys. Release input to select text or search. The compact shell tests use synthetic terminal frames. Android SSH, IME behavior on a device, and SFTP still require separate [P24D acceptance](https://github.com/sagehou/termera/issues/83).
- The command palette opens with its button or `Ctrl+Shift+P` on Windows/Linux and `⌘⇧P` on macOS. Arrow keys select, Enter opens the result and Escape returns focus to Commands.
- Split right or below opens the connection list for the new pane. Closing a pane or tab detaches it. Activity can focus or reattach a session and confirms its target before ending it.
- Use the shared [catalog manifest](I18N.md) for controls and messages. The language selector lists every manifest language with its native label; incomplete catalogs fall back per message to the configured fallback locale. Profile names and addresses retain their saved text.

## Files

On Android, choose **Open folder** and approve a folder in the system picker. Tap a folder to select it, then choose **Open folder** to navigate into it. Use **Parent folder** to move up and **Preview** to read a selected text file. Choose **Files** on a saved SSH profile to sign in to SFTP. With both directories open, select a file and choose **Upload** or **Download**. **Change folder** opens the system picker again. Cancelling keeps the current folder open. [Android scoped browsing](FILES.md#android-scoped-browsing)

On Linux, macOS and Windows, open **Files** and enter an absolute folder path. Browse and select entries within that folder. The desktop shows both panes and the compact layout switches between them. Use F6 to switch panes, the arrow keys to select a row and Enter to open a directory.

The desktop Files dock beside a terminal uses a single pane with a side switcher and 34 logical pixel rows. Compact touch layouts retain 48 logical pixel rows. Page Up and Page Down use the visible list height and the current row size.

Filter loaded names in either desktop pane and use the sort button for ascending or descending order. Enter returns focus to the list. Each pane keeps its own query while switching tools. Changing the query or sort clears the selection. Select all acts on matching entries only. The Files dock keeps conflict actions below the list while the terminal remains open.

To transfer a single file with SCP, choose a local folder, open **Files** on a saved SSH connection and choose **Transfer with SCP**. Enter both file paths with `/` between folder names. The local path starts in the selected folder and the remote path starts in the SSH account's home folder. Choose **Upload file** or **Download file**. The shared queue shows progress and lets you cancel or retry from the beginning. [SCP transfer requirements](FILES.md#legacy-scp-transfers)

Each pane keeps its own selection. Ctrl-click or Cmd-click toggles a row, Shift-click selects a range, and Ctrl+A or Cmd+A selects the currently loaded entries. The compact layout also provides a touch multiselect control. Loading another page preserves the selection of retained rows. A new listing starts with a clear selection.

Select one or more regular files and choose **Copy to other pane** when the other pane shows a different folder. A batch fits entirely in the available queue or is declined. Up to 16 more copies can wait while you browse or switch workspaces. Copies show progress, run in order, retain their original source and destination, and publish completed files at vacant destinations. The queue continues after a failed file. Active, waiting and interrupted jobs share 17 slots. In the Transfers dock, **Remove** drops one waiting job and **Clear queue** removes all waiting copies. **Review** selects a specific interruption without starting a transfer. Each interruption reserves its slot for retry even when the queue is full.

When a pane copy encounters an existing destination, Files and Transfers show a numbered sibling name. Choose **Keep both** to restart the copy at that name with the original providers and parent folder, or **Cancel** to dismiss it. A competing creator causes another conflict and never an overwrite. Other interrupted operations remain available until reviewed, discarded, disconnected or the local root changes. The offer is unavailable for SCP, names without a representable UTF-8 alternative or disconnected mounts.

Choose **Stop transfer** to stop an active transfer. When Files retains a partial, **Resume transfer** checks it against the source before continuing, and **Discard partial** releases it. **Retry copy** is available when the selected transfer has no checkpoint. [File providers](FILES.md#resuming-an-interrupted-transfer)

On a saved SSH connection, choose **Open files** to open an SFTP session in the right pane. Files uses the profile's host and port. To create a profile on a nondefault port, enter `host:2222` or `[2001:db8::1]:2222` in the Host field. Enter the SSH username and a password, or leave the password blank to use a password reference already backed by the desktop credential store. A password entered in Files remains in memory for that SFTP session. On first use, enter the SHA256 host fingerprint obtained through a trusted channel. Files saves the fingerprint after verifying the offered key and reuses existing trust for that endpoint. Host-key changes require separate verification. [SSH host trust](SSH.md#host-trust-and-authentication)

Browse the right pane with or without a local folder. With a local folder open on the left, **Upload** and **Download** use the same bounded transfer queue as local copies. **Disconnect SFTP** cancels the active copy to or from that connection and removes its waiting copies. [SFTP file provider](FILES.md#sftp-browsing-transfers-and-changes)

Choose **New folder**, **Rename** for one selected entry, or **Delete** for one or more entries. From the file list, Ctrl+Shift+N or Cmd+Shift+N opens the new folder form, F2 opens rename, and Delete opens confirmation. Confirming a batch deletes the entries captured for that pane. A folder must be empty before it can be deleted. The operation reports how many entries it deleted and attempts to refresh panes showing that directory. Rename requires an unused name. Desktop SFTP and the Linux and macOS local adapters support rename. Finish or cancel an active transfer before making a change.

Select one regular file and choose **Preview** to read and copy plain UTF-8 text up to 64 KiB. **Edit a copy** opens a draft in memory that stays available when switching workspaces. Enter an unused filename and choose **Save copy** to publish it in the same directory. **Discard draft** returns to the preview. SFTP copy publication requires the server's OpenSSH hard-link extension. [File providers](FILES.md#sftp-browsing-transfers-and-changes)

Create an FTP, WebDAV or S3-compatible entry under **Connections** by choosing the protocol and filling in its endpoint fields. The endpoint metadata is saved with the connection; the password, WebDAV credential or S3 secret access key is typed when the endpoint opens and is kept only for that mount. FTP defaults to explicit TLS with certificate and hostname checks, and clear-text FTP is a separate choice with a warning. WebDAV accepts credentials only over HTTPS; a plain HTTP collection is browsed anonymously. S3 stores the access key id, region, bucket and prefix with the connection and requires the secret access key at connect time. [File providers](FILES.md#remote-endpoints-in-native-files)

On any saved FTP, WebDAV or S3 connection, choose **Open files** to mount it in the right pane. Browsing, pagination, preview and downloads use the same local queue, cancellation and retry paths as SFTP. A WebDAV mount also offers **New folder**, **Rename**, **Delete**, **Upload** and **Save copy**, and an S3 mount offers the same actions except rename. An S3 bucket prefix has no atomic no-overwrite move and no empty-collection delete, so those two actions stay unavailable there. An FTP mount reports its pane read-only. Neither a WebDAV nor an S3 upload can resume: after a failure, start it again from the beginning. [File providers](FILES.md#remote-endpoints-in-native-files)

On Linux, macOS and Windows, choose **Edit**, then **Save original** for a supported local file. The same action is available in the SFTP pane when the server supports atomic replacement, and in a WebDAV pane when the server reports a strong entity tag. A conflict keeps the draft open. If the provider cannot replace the original or cannot confirm the save, you can save a copy or reopen the original to check it. [File providers](FILES.md#text-preview-and-copies)

## Checks

```sh
cargo test --locked -p termera-native --features shell-tests
cargo run --locked -p termera-native --features shell-tests -- --smoke
```

The tests cover nested split placement, compact view, detachment and reattachment, owner scope, accessible navigation and keyboard focus. The smoke shows a native window, switches between Simplified Chinese and the system language, and reads the saved preference back from SQLite. It opens a disposable file root, pages through a directory, fills and clears the copy queue, verifies that queued copies finish after switching pages, and exercises retry and overwrite conflicts. It checks filename validation, selection across pages, atomic admission to the copy queue, dual-pane refresh, rename conflicts, delete confirmation and partial batch deletion that preserves non-empty folders. It opens the SFTP form from a saved SSH profile and verifies that invalid or missing trust leaves the connection closed.

The preview smoke checks UTF-8, the byte limit, cancelling an active read, and saving a copy after a name conflict. It also checks successful original saves and verifies that a stale snapshot or hard-linked file keeps the draft available. The native-shell workflow runs the window on Windows, Intel macOS and Linux, checks compilation for Apple Silicon, and verifies the Android ARM64 APK and entry point.

The Android Files workflow runs an x86_64 emulator on GitHub Actions. The test uses two disposable SSH servers behind adb reverse to exercise cancellation, a checked first login, Unicode echo, transport loss, a new login with no replay, and rejection of a changed host key. It then opens the system picker, cancels a selection, then grants the app a disposable document tree. It exercises directory navigation, pagination, UTF-8 preview and rejection of access outside that tree. The transfer check uses an OpenSSH subsystem and verifies both directions byte for byte, cancellation before download, retry and duplicate upload refusal. [Android Files workflow](../.github/workflows/android-files.yml)

The shell uses Slint 1.19.1 and the platform backends validated in P04. The `shell-tests` feature adds the matching Slint test backend for accessibility probes. Android uses `jni` 0.22.4, also used by the P04 Android backend. [Slint platform proof](https://github.com/sagehou/termera/pull/30) · [GPLv3 dependency review](https://github.com/sagehou/termera/pull/28)

### P24 approved settings and compact workspace

The approved [design baseline](https://github.com/sagehou/termera/issues/94) keeps the desktop Settings entry at the lower left and returns to the prior page when leaving Settings. Language, fallback language, high-contrast appearance and legal/license are grouped in a dedicated page. The phone workspace keeps one compact header, an explicit tab/pane chooser and one terminal key bank rather than a permanently visible set of desktop controls. Narrow-view and software-rendered integration evidence is distinct from an Android ARM64 physical-device run. Physical Android SSH acceptance and a production model configuration UI remain pending.

### Desktop AI chat

The desktop terminal build exposes the AI panel in the right tool rail at widths of 1000 logical pixels and above. Select a live SSH session, then open AI. Use **+** to start another chat bound to the terminal currently in focus. The target chip returns to that exact session. Switching terminal tabs never changes the binding. A new connection does not inherit an old chat. History lists open conversations, not an on-disk archive. Closing a chat discards its draft and cancels an outstanding turn; hiding the panel does neither.

For local testing, start a trusted OpenAI-compatible server that accepts unauthenticated requests on IPv4 loopback. Open **Settings → Gateway and models**. Enter a base URL such as `http://127.0.0.1:11434/v1` and one to sixteen distinct comma-separated model IDs. **Apply until exit** changes the in-memory configuration without contacting the gateway. Existing messages, drafts or pending turns block changes. Closing a chat permanently discards its history.

For a remote gateway select **OpenAI · HTTPS** or **Anthropic · HTTPS**. Enter the trusted base URL, model IDs and API key in that order. Changing the URL, protocol or models clears the key field. Keys must contain 8–2,048 printable ASCII bytes without spaces. Use **Apply until exit** for temporary access. **Save and replace gateway** applies the settings after writing one record to the system credential store. The service can impose a smaller size limit. A failed write leaves the active configuration unchanged.

**Load saved gateway** retrieves the protocol, address, models and key together. The password field stays empty. Loading is explicit on each launch. **Forget saved gateway** requires confirmation, removes the saved entry and clears any active HTTPS configuration. Closing the application drops temporary access. Configuration actions never send a chat request.

To supply startup defaults, set `TERMERA_AI_ENDPOINT` in the application's environment to its base URL (for example, `http://127.0.0.1:8080/v1`) and `TERMERA_AI_MODELS` to a comma-separated list of model IDs before starting Termera. Do not put secrets in these variables. The provider appends `/chat/completions`, sends a non-secret placeholder bearer value of `local`, and expects an SSE stream ending with a stop reason. These startup settings only support unauthenticated IPv4 loopback. There is no default external endpoint or automatic send. A local gateway can forward requests to another service; check its routing before sending sensitive material.

Use **Insert into terminal draft** on a completed reply containing exactly one single-line shell block. It must use a sh, bash, zsh, shell, powershell or pwsh fence. Return to the bound SSH session first. Existing drafts block insertion until discarded. The draft accepts printable ASCII and alphanumeric text up to 4,095 UTF-8 bytes. Edit the text and choose **Copy draft** for the clipboard. Neither insertion nor pressing Enter in the editor sends terminal input. Drafts follow their live session across tab and dock changes, remain separate from the AI prompt and expire on disconnect.

Only the typed question and that chat's prior exchanges go to the selected model on explicit Send. Session IDs, host labels and terminal output are not attached. No tool is offered or executed. Drafts and history remain in memory; a failed or stopped turn retains its draft. The dock allows up to 12 chats and 16 configured model IDs; a turn has a 120-second deadline. Common credential patterns are rejected, not a guarantee that every secret will be detected.

## Windows Activity

Choose **Activity → Monitor this PC** in a Windows terminal build. CPU and network rates appear after two measurements. A gap means the counter cannot be compared with the last sample. Stop monitoring to return to the sessions list. Leaving Activity also stops sampling. [Counter definitions](OPERATIONS.md#windows-overview)
