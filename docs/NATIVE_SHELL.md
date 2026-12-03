# Native shell

P10 implements the Connections, Workspace, Activity and Settings surfaces in Slint. The shell uses the scoped Rust application service and SQLite settings. The first shell opens preview sessions so the workspace can be exercised before SSH and terminal integration. [P10 / #7](https://github.com/sagehou/termera/issues/7) · [Interaction specification](https://github.com/sagehou/termera/blob/docs/p10b-workflows/docs/PRODUCT_UX.md)

## Run

```sh
cargo run --locked -p termera-native --features shell
```

On Linux install the Fontconfig and D-Bus development packages. Termera opens its database under the platform's application data directory. Set `TERMERA_DATA_DIR` to use an alternate directory. The Android shell uses the application's internal directory and reads the ordered `LocaleList`. Set the interface language in Settings or select **System default**. About and legal shows the copyright, warranty and redistribution notice and the full GPLv3 license.

## Components

- Use the canvas behind the panels, subtle borders for inactive panes and the mint accent for active panes and focus. Spacing and radius come from [the Slint theme](../crates/termera-native/ui/tokens.slint). Labels and headings wrap. Surface controls use the built-in Slint semantics and platform focus behavior.
- The navigation bar and tab strip scroll horizontally. At widths below 720 logical pixels the workspace shows the active pane and a pane selector.
- The command palette opens with its button or `Ctrl+Shift+P` on Windows/Linux and `⌘⇧P` on macOS. Arrow keys select, Enter opens the result and Escape returns focus to Commands.
- Split right or below opens the connection list for the new pane. Closing a pane or tab detaches it. Activity can focus or reattach a session and confirms its target before ending it.
- Use the shared [English and Simplified Chinese catalog](I18N.md) for controls and messages. Profile names and addresses retain their saved text.

## Files

On Linux, macOS and Windows, open **Files** and enter an absolute folder path. Browse and select entries within that folder. The desktop shows both panes and the compact layout switches between them. Use F6 to switch panes, the arrow keys to select a row and Enter to open a directory.

Select a regular file and choose **Copy to other pane** when the other pane shows a different folder. Copies run in the order submitted and publish completed files. The current copy shows progress and can be cancelled. Up to 16 more copies can wait while you browse or switch workspaces. Each queued copy retains its original folder and destination. **Clear queue** removes waiting copies. **Retry copy** starts the last retryable copy from the beginning. [File providers](FILES.md)

On a saved SSH connection, choose **Open files** to open an SFTP session in the right pane. Files uses the profile's host and port. To create a profile on a nondefault port, enter `host:2222` or `[2001:db8::1]:2222` in the Host field. Enter the SSH username and a password, or leave the password blank to use a password reference already backed by the desktop credential store. A password entered in Files remains in memory for that SFTP session. On first use, enter the SHA256 host fingerprint obtained through a trusted channel. Files saves the fingerprint after verifying the offered key and reuses existing trust for that endpoint. Host-key changes require separate verification. [SSH host trust](SSH.md#host-trust-and-authentication)

Browse the right pane with or without a local folder. With a local folder open on the left, **Upload** and **Download** use the same bounded transfer queue as local copies. **Disconnect SFTP** cancels the active copy to or from that connection and removes its waiting copies. [SFTP file provider](FILES.md#sftp-browsing-transfers-and-changes)

In either pane, choose **New folder**, or select an entry and choose **Rename** or **Delete**. With the file list focused, Ctrl+Shift+N or Cmd+Shift+N opens the new folder form, F2 opens rename for the selected entry, and Delete opens the confirmation. Deleting an entry asks for confirmation. A folder must be empty before it can be deleted. Rename requires an unused name. Local rename is available on Linux and macOS, and SFTP rename is available wherever the desktop Files page runs. A file change refreshes any pane showing that directory. Finish or cancel an active transfer before making a change.

## Checks

```sh
cargo test --locked -p termera-native --features shell-tests
cargo run --locked -p termera-native --features shell-tests -- --smoke
```

The tests cover nested split placement, compact view, detachment and reattachment, owner scope, accessible navigation and keyboard focus. The smoke shows a native window, switches between Simplified Chinese and the system language, and reads the saved preference back from SQLite. It opens a disposable file root, pages through a directory, fills and clears the copy queue, verifies that queued copies finish after switching pages, and exercises retry and overwrite conflicts. It checks filename validation, refresh in both panes, rename conflicts, delete confirmation and protection for non-empty folders. It also opens the SFTP form from a saved SSH profile and verifies that invalid or missing trust leaves the connection closed. The native-shell workflow runs the window on Windows, Intel macOS and Linux, checks compilation for Apple Silicon, and verifies the Android ARM64 APK and entry point.

The shell uses Slint 1.19.1 and the platform backends validated in P04. The `shell-tests` feature adds the matching Slint test backend for accessibility probes. Android uses `jni` 0.22.4, also used by the P04 Android backend. [Slint platform proof](https://github.com/sagehou/termera/pull/30) · [GPLv3 dependency review](https://github.com/sagehou/termera/pull/28)
