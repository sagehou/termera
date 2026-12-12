# Native shell

P10 implements the Connections, Workspace, Activity and Settings surfaces in Slint. The shell uses the scoped Rust application service and SQLite settings. Terminal sessions are real: a local target runs the shell the profile names — PowerShell or cmd through ConPTY on Windows, bash through a PTY on macOS and Linux — and an SSH target dials through `termera-protocols` with pinned host keys, the OS credential vault and a bounded connect timeout. A new SSH host shows the key it actually offered so the user can compare a real fingerprint before trusting it; the fingerprint is stored only after that confirmation. Smoke and screenshot runs substitute a deterministic in-process transport so captured pixels never depend on the build agent's login shell. [P10 / #7](https://github.com/sagehou/termera/issues/7) · [Interaction specification](https://github.com/sagehou/termera/blob/docs/p10b-workflows/docs/PRODUCT_UX.md)

## Run

```sh
cargo run --locked -p termera-native --features terminal
```

Set `GHOSTTY_VT_DIR` to the pinned library prefix for the terminal build. Linux also uses the Fontconfig and D-Bus development packages. The `shell`-only build exposes terminal fixtures in smoke mode. Termera opens its database under the platform's application data directory. Set `TERMERA_DATA_DIR` to use an alternate directory. The Android shell uses the application's internal directory and reads the ordered `LocaleList`. Set the interface language in Settings or select **System default**. About and legal shows the copyright, warranty and redistribution notice and the full GPLv3 license. [Pinned VT library](evidence/m0/ghostty/README.md)

Build the Android ARM64 debug APK with `bash scripts/android/build-debug-apk.sh` from the repository root. The build uses Cargo APK 0.10.0, JDK 17, Android API 35, NDK r30 and Build Tools 36.0.0. Slint's prebuilt Skia 0.157 binaries use the r30 C++ runtime. The script packages the NativeActivity subclass alongside the Slint library and signs the APK under Cargo's target directory. [Native shell workflow](../.github/workflows/native-shell.yml) · [Slint Android build requirements](https://github.com/slint-ui/slint/issues/14824)

## Components

- The desktop shell uses a persistent navigation rail, a 42px header on non-workspace pages and dense content regions. Connections use searchable 38px table rows with protocol, account, endpoint and live-session status; actions apply to the selected row and profile indices remain stable while filtering. Enter or double-click activates a terminal-capable row. The connection form is bounded and uses explicit protocol selection. Empty Workspace and Activity views offer one direct action.
- The active Workspace removes the duplicate page header and combines tabs, commands and session actions in one 32px strip. Single-pane sessions also omit the redundant pane title; split panes retain titled focus targets. Terminal content fills the remaining area, with a compact input/find/select bar and a status line for the active target. **Open files** targets the active tab's saved connection. The terminal, file and session implementations retain their existing application-service and lifecycle boundaries.
- Semantic light, dark and system themes cover standard widgets and Termera's buttons, navigation items, connection rows, protocol badges and empty states. The owner-scoped preference uses the existing versioned settings document. Terminal colours remain independent of interface themes. Spacing, radii and colors come from [the Slint theme](../crates/termera-native/ui/tokens.slint), with reusable controls and original line icons in `ui/controls.slint`. Interactive controls expose keyboard focus and accessible actions.
- Below 720 logical pixels the rail collapses to icons, connection rows reduce to their essential fields, and the workspace shows the active pane and a pane selector. The tab strip and workspace actions scroll horizontally.
- Compact Android workspaces have a full-width terminal layout with a return action, session picker and session actions menu. The terminal input view includes touch keys for navigation, modifiers and paste. Android SSH remains capability-gated pending its connector and installed-device tests. [UI standard](design/UI_STANDARD.md)
- The command palette opens with its button or `Ctrl+Shift+P` on Windows/Linux and `⌘⇧P` on macOS. Arrow keys select, Enter opens the result and Escape returns focus to Commands.
- Split right or below opens the connection list for the new pane. Closing a pane or tab detaches it. Activity can focus or reattach a session and confirms its target before ending it.
- Use the shared [catalog manifest](I18N.md) for controls and messages. The language selector lists every manifest language with its native label; incomplete catalogs fall back per message to the configured fallback locale. Profile names and addresses retain their saved text.

## Files

On Android, choose **Open folder** and approve a folder in the system picker. Tap a folder to select it, then choose **Open folder** to navigate into it. Use **Parent folder** to move up and **Preview** to read a selected text file. **Change folder** opens the system picker again. Cancelling keeps the current folder open. [Android scoped browsing](FILES.md#android-scoped-browsing)

On Linux, macOS and Windows, open **Files** and enter an absolute folder path. Browse and select entries within that folder. The desktop shows both panes and the compact layout switches between them. Use F6 to switch panes, the arrow keys to select a row and Enter to open a directory.

To transfer a single file with SCP, choose a local folder, open **Files** on a saved SSH connection and choose **Transfer with SCP**. Enter both file paths with `/` between folder names. The local path starts in the selected folder and the remote path starts in the SSH account's home folder. Choose **Upload file** or **Download file**. The shared queue shows progress and lets you cancel or retry from the beginning. [SCP transfer requirements](FILES.md#legacy-scp-transfers)

Each pane keeps its own selection. Ctrl-click or Cmd-click toggles a row, Shift-click selects a range, and Ctrl+A or Cmd+A selects the currently loaded entries. The compact layout also provides a touch multiselect control. Loading another page preserves the selection of retained rows. A new listing starts with a clear selection.

Select one or more regular files and choose **Copy to other pane** when the other pane shows a different folder. A batch fits entirely in the available queue or is declined. Up to 16 more copies can wait while you browse or switch workspaces. Copies show progress, run in order, retain their original source and destination, and publish completed files at vacant destinations. The queue continues after a failed file. **Clear queue** removes waiting copies.

Choose **Stop transfer** to stop an active transfer. When Files retains a partial, **Resume transfer** checks it against the source before continuing, and **Discard partial** releases it. **Retry copy** is available when the last retryable transfer has no checkpoint. [File providers](FILES.md#resuming-an-interrupted-transfer)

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

### Hosted visual validation

The [Native UI visual validation workflow](../.github/workflows/native-ui-visual.yml) builds the native shell, runs Clippy and the 38 native tests, then captures the real `ShellWindow` at 1× and 2× DPI in English and Simplified Chinese. It uploads ten PNGs per scale with a manifest recording the revision, renderer and in-memory transport. The passing run for the current branch is recorded in [the validation record](design/VALIDATION.md). Screenshots use Slint's software framebuffer with explicit window geometry, not a mock layout or a concept image.

The tests cover nested split placement, compact view, detachment and reattachment, owner scope, accessible navigation and keyboard focus, connection filtering and stable profile actions at wide and compact sizes, and the native theme-index contract. The smoke shows a native window, switches between Simplified Chinese and the system language, switches between light and system interface themes, and reads both saved preferences back from SQLite while checking that the terminal palette is unchanged. It opens a disposable file root, pages through a directory, fills and clears the copy queue, verifies that queued copies finish after switching pages, and exercises retry and overwrite conflicts. It checks filename validation, selection across pages, atomic admission to the copy queue, dual-pane refresh, rename conflicts, delete confirmation and partial batch deletion that preserves non-empty folders. It opens the SFTP form from a saved SSH profile and verifies that invalid or missing trust leaves the connection closed.

The preview smoke checks UTF-8, the byte limit, cancelling an active read, and saving a copy after a name conflict. It also checks successful original saves and verifies that a stale snapshot or hard-linked file keeps the draft available. The native-shell workflow runs the window on Windows, Intel macOS and Linux, checks compilation for Apple Silicon, and verifies the Android ARM64 APK and entry point.

The Android Files workflow runs an x86_64 emulator on GitHub Actions. The test opens the system picker, cancels a selection, then grants the app a disposable document tree. It exercises directory navigation, pagination, UTF-8 preview and rejection of access outside that tree. [Android Files workflow](../.github/workflows/android-files.yml)

The shell uses Slint 1.19.1 and the platform backends validated in P04. The `shell-tests` feature adds the matching Slint test backend for accessibility probes. Android uses `jni` 0.22.4, also used by the P04 Android backend. [Slint platform proof](https://github.com/sagehou/termera/pull/30) · [GPLv3 dependency review](https://github.com/sagehou/termera/pull/28)
