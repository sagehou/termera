# Terminal runtime and viewport

The `termera-terminal` crate owns the Ghostty VT adapter, styled viewport and session parser. P12 promotes the pinned P05 adapter into the workspace. The standalone P05 fixtures and the Slint proof import the same implementation. The default build of the Rust workspace keeps the native engine optional. [P12 / #10](https://github.com/sagehou/termera/issues/10) · [P05 protocol evidence](evidence/m0/ghostty/README.md)

`TerminalRuntime::connector` wraps a session connector. On a dedicated thread it parses incoming bytes in order, sends in-band replies to the transport and publishes a watch channel containing the latest immutable viewport. The session manager still owns admission, input and shutdown. Attachment is scoped by owner and session ID. A detached renderer can reattach to the latest frame while the original connection remains open. An 8 KiB pipe passes raw output to the session manager after parsing. The transport writer runs alongside the parser with two queued writes and one in flight. It reserves one queue slot for terminal replies and times out stalled writes.

The viewport publishes at most one frame every 16 ms per session. Idle sessions wake on data or a pending frame deadline. Synchronized output waits for release or one second. The renderer receives coalesced background spans and positioned graphemes, including width-two cells and their cursor coordinates. The runtime retains the most recent frame for each active session within the existing 32-session limit. The engine keeps the P05 history and image budgets. Tests feed 10 and 30 virtual terminals and check each engine's grid memory.

Run `cargo run --locked -p termera-native --features terminal` to preview the live viewport in the workspace. The shell feeds fixture bytes through the session manager. Only visible panes subscribe to viewport updates. Closing a pane or tab leaves the parser running. Activity reattaches the session or ends its transport.

The Slint renderer composites decoded Kitty RGB and RGBA placements in layer and z-index order. It copies the validated source rectangle to a viewport budget of 32 placements and 2 MiB of decoded pixels. The P05 engine policy keeps file and shared-memory media disabled.

**Capture input** focuses the terminal's native text input. The view forwards committed text, basic terminal keys and mouse button presses and releases through an owner-scoped queue. `Ctrl+Alt+Home` returns focus to the capture button. The desktop paste shortcut routes through Ghostty's paste policy and honors bracketed-paste mode. The SSH integration fixture exercises the same parser and input queue against the P11 connector.

**Select text** holds a copy of the visible rows in a read-only editor so they can be selected and copied with the platform shortcut. In **Find in terminal**, Enter jumps to each literal match in the screen and retained history, starting with the newest. Searches run on the terminal thread. Only the active pane receives its own result.

The grid fits the pane's available dimensions. Ghostty reflows text and emits in-band size reports for sessions using DEC mode 2048. The SSH adapter also sends a channel window-change request with rows, columns and logical pixel dimensions. Use the mouse wheel or Shift+Page Up/Down to scroll retained output. Ctrl+Shift+Page Up/Down jumps between OSC 133 prompt markers. The cursor is shown at its current viewport position when visible.

In a split workspace, enable **Broadcast input** on both the active terminal and the terminal panes that should receive its keystrokes and paste events. Broadcast is limited to opted-in visible panes in the active tab. Each session uses its own negotiated input modes and paste policy.

On desktop, release captured input and Ctrl-click an OSC 8 link to inspect its destination. **Open link** hands the displayed HTTP or HTTPS URL to the OS browser. Termera validates the destination with `url` 2.5.9 (MIT or Apache-2.0), which is also used by Slint's browser integration. The link action is capability-gated on Android.

The recording integration can request a same-version, in-memory checkpoint via `TerminalRuntime::snapshot` and subscribe to output through the session manager. The checkpoint is owner-scoped and capped at 4 MiB. The output stream signals lag or generation changes so a replay consumer can detect discontinuities. Native terminal content stays in memory by default.

## ZMODEM receive

`TerminalRuntime::arm_zmodem` allows one incoming file on the current transport for an owner and session. It takes a destination `ZmodemSink` and a cancellation token. The returned watch channel and `zmodem_status` expose idle, waiting, receiving with name, size and byte count, completed, failed or cancelled. `disarm_zmodem` signals cancellation of the active receive arm and returns `Error::NotFound` when no receive arm is active. Reconnecting starts unarmed.

The runtime detects the hex start header across PTY reads before forwarding output to Ghostty or the session manager. Transfer bytes stay out of both streams. Receiver replies use the terminal's ordered write queue. The receiver accepts CRC16 and CRC32 subpackets and uses the last component of the UTF-8 filename after stripping Unix and Windows paths. It rejects control characters and requires a declared decimal size. Limits are 255 bytes for the basename, 1 KiB for metadata, 256 wire bytes for a header and its framing, 8 KiB for decoded subpackets and 1 GiB for the file. Five consecutive CAN characters cancel a transfer.

The sink stages the file until a valid `ZEOF` confirms the size. `ZmodemTarget::commit` publishes atomically and returns `Error::Conflict` if the destination exists. Dropping a staged target discards it. The receive times out after 10 seconds waiting for a start or 10 seconds without transfer activity. After aborting an active transfer, the runtime suppresses in-flight bytes through the peer's cancel sequence or until the stream has been idle for 10 seconds. Completion follows the `ZFIN` and `OO` exchange. An interruption during that exchange leaves an already published file intact.

The native shell offers the capability from its command palette. With a terminal pane focused and a local folder open in Files, **Receive a file with ZMODEM** arms the focused session and saves the incoming file into that folder, so a second folder picker is not involved. The status line follows the transfer through waiting, receiving with byte progress, completion or failure, and the palette then offers **Cancel ZMODEM receive**. A published name is never replaced: an existing file is reported as a conflict and the partial staging file is discarded. Without a local folder the action is not offered.

This receive capability covers one file per arm. Batch transfers, a user-selected resume offset, and simultaneous transfers in several sessions are outside the current scope. The scripted tests cover filtering, framing, checksums, path handling, conflict, cancellation and timeout. The Linux interoperability workflow connects a real `sz` process to the runtime and verifies the published bytes. [ZMODEM interoperability workflow](../.github/workflows/zmodem.yml)

## ZMODEM send

`TerminalRuntime::arm_zmodem_send` allows one outgoing file on the current transport for an owner and session. It takes the file name, a `termera_domain::files::FileReader` source and a cancellation token. The runtime keeps the source's declared size and reads bounded ranges while streaming, so the whole file is never buffered. The returned watch channel and `zmodem_status` expose idle, waiting, sending with name, size and byte offset, completed, failed or cancelled. `disarm_zmodem_send` signals cancellation of the active send. The receive and send disarm methods only cancel the arm of their own direction and return `Error::NotFound` otherwise. Reconnecting starts unarmed.

The runtime detects the receiver's hex start header before forwarding output to Ghostty or the session manager and keeps the protocol bytes out of both streams. It reads the `CANFC32` capability from the `ZRINIT` flags to select CRC32 and otherwise falls back to CRC16. It sends `ZFILE` with the sanitized basename, declared byte count, mode and no modification time, then waits for the receiver's `ZRPOS`. Data is streamed as `ZDATA` subpackets of at most 8 KiB. The first subpacket after a `ZRPOS` ends with `ZCRCW` and waits for the receiver's `ZACK`; later subpackets use `ZCRCG`, and the last one uses `ZCRCE`, followed by `ZEOF`. A `ZRPOS` at any point restarts the data phase at the requested offset. The sender finishes with `ZFIN` after the receiver's post-`ZEOF` `ZRINIT`, sends `OO` after the receiver's `ZFIN`, and aborts with `ZABORT` and eight `CAN` characters on protocol errors, cancellation or shutdown.

Limits are 1 GiB for the declared file size, 255 bytes for the basename and 1 KiB for the `ZFILE` metadata. Each data subpacket is at most 8 KiB, a header and its framing are at most 256 wire bytes, and a frame is at most `2 * (8 KiB + 5) + 256` encoded bytes. Five consecutive `CAN` characters from the peer cancel the transfer, and at most 16 `ZRPOS`, `ZNAK` or restarted `ZRINIT` requests are honored before the sender fails with `Error::ResourceExhausted`. An armed send that sees no start, and an active send that sees no protocol activity, fail after 10 seconds. After an abort the runtime suppresses in-flight bytes until the peer's cancel sequence or until the stream has been idle for 10 seconds. File content is never logged, and a source whose reads disagree with the declared size fails with `Error::SourceChanged` instead of sending a truncated or padded file. Dropping a pending source read and retrying from the same offset must be safe because the runtime can abandon a read when other terminal I/O arrives.

The send capability covers one file per arm. Native shell wiring for choosing a source and starting `rz` on the remote side is not part of this change, so the public runtime API is the only entry point. The scripted tests cover the handshake, CRC32 and CRC16 framing, subpacket segmentation, `ZRPOS` restarts, cancellation, both timeout cases and ordinary output while armed. The Linux interoperability workflow runs a real `rz` against the runtime and compares the received file with the source.

## Checks

```sh
python3 proofs/ghostty-vt/install-pinned.py "$GHOSTTY_VT_DIR"
cargo test --locked --manifest-path proofs/ghostty-vt/Cargo.toml
cargo test --locked -p termera-terminal --features runtime
cargo test --locked -p termera-test-fixtures --features terminal-runtime --test ssh ssh_output_keeps_its_terminal_and_style_through_detachment
cargo test --locked -p termera-test-fixtures --features terminal-runtime --test zmodem -- --ignored
cargo test --locked -p termera-native --features shell-tests,terminal
SLINT_BACKEND=winit-software SLINT_SCALE_FACTOR=2 cargo run --locked -p termera-native --features shell-tests,terminal -- --terminal-smoke
SLINT_BACKEND=winit-software cargo run --locked -p termera-native --features terminal -- --smoke
```

Run the window checks under Xvfb on a headless Linux host. They exercise ANSI truecolor, wide Unicode cells, a Kitty RGB placement at 2× scale, clipboard transfer, workspace reattachment and broadcast to split panes. The workspace opens the command palette partway through 2 MiB of output and waits for the final viewport marker. Native input tests inject Slint composition events to verify cancellation and one-time CJK commit. The Rust tests verify terminal replies, user input, link destination validation, cross-owner rejection, in-memory checkpoints, resumed rendering after view detachment, scripted ZMODEM receive and send transfers, and an SSH server receiving PTY dimensions. The `--ignored` ZMODEM command runs both the `sz` receive and the `rz` send interoperability tests.

The native shell uses preview profiles. The SSH fixture injects the P11 provider through the same session and renderer interfaces. Integrating SSH profile and host trust settings into the shell, covering additional key and pointer modes, and adding persistent recording are follow-up work. P22 covers whole-application memory and P23 covers system IMEs and physical-device input.
