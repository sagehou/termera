# UI validation record

The UI visual workflow captures matched desktop dark, desktop light and compact touch layouts from Slint's framebuffer and Chromium. The comparison artifact contains side-by-side PNGs and manifests with the commit and renderer. Native checks the rendered terminal grid. Web checks visible text capacity and session controls. [UI visual workflow](../../.github/workflows/native-ui-visual.yml)

The Web service workflow exercises the production container and a disposable SSH service, including reattachment after a page reload. [Web service workflow](../../.github/workflows/web-service.yml)

## SSH workspace redesign on 2026-12-12

The visual run passed at revision `9e28b7d`. Slint and Chromium use matching connection names and terminal output in the capture fixture. Four paired PNGs show Connections, the dark and light desktop terminal, and the light phone terminal. The raw artifacts include 36 Slint PNGs across 1× and 2× and four Chromium PNGs. [Paired screenshots](https://github.com/sagehou/termera/actions/runs/48925981453/artifacts/16595912673) · [Native PNGs](https://github.com/sagehou/termera/actions/runs/48925981453/artifacts/16594914699) · [Web PNGs](https://github.com/sagehou/termera/actions/runs/48925981453/artifacts/16595558946)

| Check | Coverage | Evidence |
| --- | --- | --- |
| Native visual and terminal suite | Clippy, policy checks, 45 native tests, 27 terminal runtime tests and one SSH integration test pass. The SSH fixture checks styled output, detachment and PTY resize. The visual test waits for the active pane's connection notice to clear. | [Linux native job](https://github.com/sagehou/termera/actions/runs/48925981453/job/150476451710) |
| Browser workspace | Seven Chromium tests cover opening and switching sessions, activity and reattachment, connection errors, narrow screens and the matched capture. The touch layout leaves input unfocused, uses the session name in the picker and wraps long lines inside the terminal. | [Chromium job](https://github.com/sagehou/termera/actions/runs/48925981453/job/150476451350) · [Web PNGs](https://github.com/sagehou/termera/actions/runs/48925981453/artifacts/16595558946) |
| Native platform matrix | Windows x64, Linux x64 and Intel macOS pass the native window smoke and terminal suite at `b79e540`, with an Apple Silicon target check. The Android job builds and verifies the ARM64 APK. Native production code is identical at `9e28b7d`. | [Native shell run](https://github.com/sagehou/termera/actions/runs/48924962790) |
| Web deployment | The service container and Chromium pass two end-to-end tests against a real loopback SSH target, including command I/O and reattachment after reload and authentication. | [Web service run](https://github.com/sagehou/termera/actions/runs/48925981457) |

The paired desktop layout is 1280×800. The native visual test checks for at least 80×24 cells, and the dark and light Web terminal each fit 127×34 characters of bounded text. The touch layout is 390×844. Its Slint screenshot uses the native touch layout in the Linux framebuffer, and Chromium uses touch emulation. Keyboard insets, IME and assistive technology on devices remain open. [Shared workflow and capability differences](../UI_ALIGNMENT.md)

Contrast from the colors used by the Web workbench measures 16.71:1 for terminal text, 5.03:1 in light and 7.18:1 in dark for the selected tab label, and at least 4.41:1 for the control border against its panel. The corresponding Slint tokens use the same values. The grayscale review checks the active tab, terminal text and input action. [Slint tokens](../../crates/termera-native/ui/tokens.slint) · [Web styles](../../proofs/i18n-web/src/WorkspaceApp.svelte)

## Hosted verification on 2026-12-09

Workflow: [Native UI visual validation](https://github.com/sagehou/termera/actions/runs/48732490532) on `ubuntu-24.04`. Result: **success**. Revision `a6d358377910fc7c3bd011024675add549b67e67`.

| Step | Result |
|---|---|
| Prepare the pinned Ghostty VT library | Passed (`proofs/ghostty-vt/install-pinned.py`) |
| `cargo clippy --locked -p termera-native --features shell-tests,terminal --all-targets -- -D warnings` | Passed |
| `cargo test --locked -p termera-native --features shell-tests,terminal` (single-threaded) | Passed; 44 tests |
| `tools/check_workspace.py`, `check_locales.py`, `check_notices.py` | Passed; 332/332 in en, zh-Hans, zh-Hant, ja; notices match 799 packages |
| Capture real application windows at 1× DPI | Passed; 15 PNGs, 1280×800 and 390×844 |
| Capture real application windows at 2× DPI | Passed; 15 PNGs, 2560×1600 and 780×1688 |
| Verify screenshot inventory and `Cargo.lock` | Passed |
| Upload artifact | Passed; artifact `termera-native-ui-32bafe4...`, 30 PNGs |

Screenshots are produced from the real `ShellWindow`, real Rust `Application`, `Workspace` and terminal viewport. Screenshot runs use a deterministic in-process terminal transport: no network connection or login shell is involved, so captured pixels are reproducible. The production connector is covered separately by the PTY and SSH tests below. The capture uses Slint's testing backend with the software framebuffer and explicit physical/logical window sizes; this replaced Xvfb/Winit snapshots after that path proved unable to keep its native buffer in step with resize (Slint software-renderer panic). All three captures run only after the application's own Rust tests pass.

## Screenshot inventory

Each set contains: `01-connections-en-dark`, `01a-connections-menu-en-dark`, `01b-connections-ssh-login-en-dark`, `04b-connections-recent-en-dark`, `02-connection-form-local-en-dark`, `02a-connection-form-ssh-en-dark`, `03-workspace-single-en-dark`, `04-workspace-tabs-split-en-dark`, `04a-workspace-files-dock-en-dark`, `05-workspace-en-light`, `06-workspace-zh-light-compact`, `07-settings-zh-light-compact`, `08-settings-legal-zh-light-compact`, `09-connections-zh-light-compact`, `10-workspace-zh-dark`. The manifest records revision, scale and renderer. Smoke and screenshot runs use a deterministic in-process terminal transport; normal runs use the real PTY/SSH connector, which is covered by unit and integration tests rather than screenshots.

These have been reviewed at 1×. Findings and fixes made during review:

- Terminal cells were initially absent; the viewport was given a zero-size parent geometry. Fixed with explicit viewport dimensions.
- The input panel and terminal area initially split the remaining height evenly. Fixed with a content-sized input panel; terminal now fills the workspace.
- Compact settings stacked without content sizing, hiding General/Language; the legal notice was drawn over the license. Both fixed by content-sized rows and moving the notice into the legal group.
- Compact connection rows overflowed; the title now uses a dedicated compact cell with elision.
- The status line named the tab rather than the focused pane in split view; it now names the active pane target.
- Light theme left terminal-control text on a dark terminal background; the input bar now has its own panel background.
- Motty-style connection filters initially stretched the search panel and left a large blank area; the panel is now content-sized.
- The session files dock rendered the local pane, then exposed empty toolbar labels; it now renders the remote pane and receives the shared file strings. Dock chrome (pane label, selection bar, entry actions) is hidden at narrow width, leaving path, icon actions and the list.

The desktop matrix ([Native shell](https://github.com/sagehou/termera/actions/runs/48749550076)) compiled and tested the terminal adapter on `ubuntu-24.04`, `windows-2025` and `macos-15-intel`, plus the Android ARM64 APK: ConPTY starts PowerShell and cmd on Windows, the PTY adapter starts bash on macOS and Linux, and every platform runs the same unit and integration tests, including one that drives a real shell and asserts its output. macOS needs a 40-minute cap and the workspace Cargo cache; the cold build otherwise exceeds a 25-minute budget.

## Still open

- The dock currently opens for a mounted file target and falls back to the full Files page for credentials; there is no session-authenticated SFTP yet.
- Groups and tags are now part of the persisted profile metadata (backward-compatible JSON), surfaced as grouped rows, group chips, tag labels and create-form fields. Import/export and sync carry them through the existing profile archive.
- Groups cannot yet be renamed, reordered, coloured or deleted as a unit. Profile editing, favourites, copy-address and deletion are implemented through the host context menu; batch moves remain a follow-up.
- Screenshot coverage has no Activity, remote-endpoint form, command palette, error/empty variants, 720-pixel breakpoint, pseudo-localization or IME capture. The Files/Activity suites pass in Rust, but their visual states are not in this image set.
- Windows, macOS and Android captures are not produced by this workflow. Android APK verification remains in the existing native-shell workflow; no physical-device or screen-reader run is recorded here.
- This is not a performance comparison. Startup, idle RSS/CPU and high-volume terminal behaviour need the P22 procedure on reference hardware.
- The concept image `termera-workspace-v1.png` remains a concept, not evidence. Use the artifact from the run above.
