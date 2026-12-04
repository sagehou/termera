# Slint native proof

[P04 / #3](https://github.com/sagehou/termera/issues/3) evaluates Slint 1.19.1 with the repository's Rust 1.100.1 toolchain. [Evaluation source](../../../../proofs/slint-native) · [Slint release](https://github.com/slint-ui/slint/releases/tag/v1.19.1) · [GPLv3 decision](../../../DECISIONS.md#adr-011-gpl-30-only-for-termera-and-slint-gplv3)

## Build and run

The proof has its own Cargo manifest and lockfile. Desktop uses Winit with X11/Wayland support on Linux, the software renderer and AccessKit. The `gpu` feature adds FemtoVG. Android uses NativeActivity, Slint's Skia renderer and an ARM64 `.so`.

On Debian or Ubuntu, install `pkg-config`, `libfontconfig1-dev` and the runtime dependencies for your X11 or Wayland session. Windows needs the Rust MSVC linker tools. macOS needs the Xcode command-line tools.

```sh
cd proofs/slint-native
cargo test --locked
cargo build --locked --release
cargo run --locked --release
```

Use `SLINT_BACKEND=winit-software cargo run --locked -- --smoke` to test the visible desktop window and close it automatically. In PowerShell, set `$env:SLINT_BACKEND = 'winit-software'` before running Cargo. The smoke exercises both dividers through Slint pointer events, compact layout and split restoration, committed CJK text, F6 tab switching, the 100,000-row table jump and the two grid sizes. It logs row requests and snapshot durations. A snapshot includes rendering and readback, so record input-to-first-present frame timing separately using the platform instrument.

Use `SLINT_BACKEND=winit-femtovg cargo run --locked --features gpu` to exercise the GPU path, then rerun with `SLINT_BACKEND=winit-software` on the same build. Document backend selection, driver, logical and physical resolution, and behavior on a real 100% and 200% scaling setup. On Wayland, let the compositor place the window.

## Manual desktop checks

| Interaction | Procedure |
|---|---|
| Layout and windows | Open Split view, drag both dividers and resize below 660 logical pixels. Navigate between Connections and Workspace, then expand and check that both dividers restore. Use Layout to nudge and reset the dividers with the keyboard. Open the inspector twice, check that it reuses the window, then close the main window and confirm clean exit. |
| Tree and table | Press Tab to focus a list, use Up/Down, Home/End and Enter. Collapse and expand a group and verify its leaves and the selection. Open Table and jump to row `99999`. Run the same scroll workload on 100k rows and record process memory and frame time. |
| Keyboard and IME | Toggle tabs with F6 with focus in both the input and the list. Type and compose `中文測試` with a platform IME, cancel a composition, then commit once and compare exact text. Open and close Layout, check focus restoration and repeat after switching windows. |
| Clipboard and drag | Copy and paste the fixture text via OS shortcuts. Select a resource in the tree, drag its label into the input and check the copied text. Inspect the right-click terminal context menu. Test cross-application drag with external synthetic text separately for each backend. |
| Accessibility and scaling | Inspect the tree and table, selected tab and input name with Narrator/UIA and VoiceOver/Accessibility Inspector. Navigate without a mouse. Check on X11 and Wayland with the desktop screen reader where available. Move between displays with different scale factors and switch between light and dark mode. |

## Android

Use Android SDK Platform 35 and Build Tools 36.0.0, NDK r29 (`29.0.14206865`) and `cargo-apk` 0.10.0. The proof sets min SDK 26 and targets SDK 35, the highest platform listed by the pinned NDK. Set `ANDROID_NDK_ROOT` and `ANDROID_NDK` to the pinned NDK directory. For an exact repeat, point `ANDROID_HOME` and `ANDROID_SDK_ROOT` at an SDK directory exposing those Platform and Build Tools versions. Include `platform-tools` there for device runs. CI verifies the downloads against the [Google SDK repository index](https://dl.google.com/android/repository/repository2-3.xml).

```sh
cd proofs/slint-native
rustup target add aarch64-linux-android
cargo install cargo-apk --version 0.10.0 --locked
cargo fetch --locked
CARGO_NET_OFFLINE=true cargo apk build --target aarch64-linux-android --lib
CARGO_NET_OFFLINE=true cargo apk run --target aarch64-linux-android --lib
```

On the emulator and the physical device, touch the Connections list and tabs, rotate while the input is focused, and exercise soft and hardware keyboards. Background and foreground the proof with an active composition. Record which UI state survives a configuration change or process recreation. The inspector action is desktop-only. Android accessibility, clipboard behavior, and activity restoration need device results.

On Debian 12 x64 with the pinned SDK, `cargo-apk` and OpenJDK 17, commit `995458a` produced a debug-signed `termera_slint_native.apk`. `apksigner` verified the signature. `aapt dump badging` reported `arm64-v8a`, `android.app.NativeActivity`, min SDK 26, and target SDK 35. The shared library exported `ANativeActivity_onCreate` and `android_main`.

## Platform evidence

All four platform jobs passed at `44acd22`: desktop window smoke on Windows x64, macOS ARM64 and Linux x64, and Android ARM64 APK build, signature, manifest and entry-point verification. [Platform CI](https://github.com/sagehou/termera/actions/runs/46814815531)

The first Windows x64 and Linux x64 CI window runs passed at `7d90e37`. Both logged 18 tree row reads and 32 table row reads during the 100,000-row fixtures and reached row `99999`. Each captured both cell grids and the table at 1080×700. [Windows smoke](https://github.com/sagehou/termera/actions/runs/46812474886/job/143225884764) · [Linux smoke](https://github.com/sagehou/termera/actions/runs/46812474886/job/143225884858)

The macOS ARM64 desktop window smoke passed at `a12ebfc` with the same row read counts. [macOS smoke](https://github.com/sagehou/termera/actions/runs/46813226764/job/143228390678)

Debian 12 x86_64 with Xvfb 21.1.7, Winit software and Rust 1.100.1 passed three local debug window smokes. Snapshot durations were 133.62–135.90 ms for 80×24, 165.90–195.68 ms for the table, and 130.04–137.44 ms for 200×60. The same smoke passed at the Winit X11 2× scale override, producing 2160×1400 snapshots. An X11 client exercised Unicode clipboard round-trip, in-window text drag-and-drop, light/dark mode, the terminal context menu, inspector window reuse and window resize. One process snapshot from that exercise reported 49,016 KiB RSS and 45,677 KiB PSS. Frame presentation, GPU use and comparable release-build baselines require the platform benchmark procedure.

The Linux `--features gpu` build passed the same smoke twice, once with FemtoVG on Mesa software OpenGL and once with `winit-software`. Physical GPU and compositor behavior remain device checks.

In the same Linux container, the debug window built at `a12ebfc` was sampled while jumping between the start and end of the table. After one warm-up pair, an XTest client sent 10 alternating End/Home pairs and measured from key injection to the first `XGetImage` readback whose table rows changed. The client sampled a 225×29 region at `(274, 160)` with 1 ms between checks. The 20 timings had a median of 39.97 ms, nearest-rank p95 of 43.82 ms, and range of 38.81–54.36 ms. These measurements include virtual X11 input and polling overhead. [Raw measurements](table-x11-debug.csv)

The isolated IBus session listed the libpinyin engine but could not activate it. System CJK composition and pre-edit cancellation still need a desktop IME session. The smoke verifies that committed Unicode text reaches the focused field exactly once.

| Target | Test boundary |
|---|---|
| Linux x64 | Run the Winit software smoke on X11 (Xvfb in CI). Repeat on native X11 and Wayland for IME, clipboard, scaled displays and compositor behavior. |
| Windows x64 | Run the software smoke in the Windows Actions job. Inspect Narrator/UIA, system IME, clipboard, and display scaling on a desktop session. |
| macOS ARM64 | Run the software smoke in the macOS Actions job. Inspect VoiceOver, system IME, clipboard and display scaling on a desktop session. |
| Android ARM64 | Build in the Android Actions job. Install and run on an ARM64 emulator and physical device for lifecycle and input checks. |
| Windows ARM64 and Linux ARM64 | Build when native runners are available. Record target architecture separately from the x64 results. |

P04 owns the manual native UI checks and any renderer or widget fallback. P03 owns reference-app comparison on physical hardware. **Conditional GO for further proof integration.** Keep production adoption open until the native input, accessibility and Android runtime checks pass. [Performance issue / #21](https://github.com/sagehou/termera/issues/21) · [Platform scope](../../../PLATFORM_CAPABILITIES.md)

## Evaluation dependencies

Slint and `slint-build` use the GPLv3 option. The proof's fixtures and cell glyphs were authored for this repository. Fonts use the platform. Fluent widgets retain the applicable upstream resource notices. The pinned Android packager is a build tool under `MIT OR Apache-2.0`. Record the actual link inputs and package contents before conveying any evaluation binaries. [Slint file-level notices](https://github.com/slint-ui/slint/blob/v1.19.1/REUSE.toml) · [Android packager](https://crates.io/crates/cargo-apk/0.10.0) · [P02 review](https://github.com/sagehou/termera/pull/28)

On 2026-12-02, `cargo metadata --offline --locked --format-version 1 --filter-platform` for `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `aarch64-apple-darwin` and `aarch64-linux-android` identified 497 unique registry package/version pairs across the proof graphs. The OSV query for those pairs returned seven maintenance notices for `bincode`, `chrono`, `pin-utils`, `ttf-parser`, `zbus_names`, `zvariant`, and `zvariant_derive`. P04 uses synthetic data and system fonts. Review those transitive dependencies with the chosen production backend and features in #7. [OSV](https://osv.dev/) · [Native application / #7](https://github.com/sagehou/termera/issues/7)
