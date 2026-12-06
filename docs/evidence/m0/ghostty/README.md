# Ghostty VT proof

**Conditional GO for terminal integration.** The pinned adapter exercises VT parsing, terminal metadata, replay, input encoding and the Slint cell viewport. #10 owns production rendering, input routing, recording and clipboard policy. #13 owns ZMODEM demultiplexing. [P05 / #4](https://github.com/sagehou/termera/issues/4) · [PR #31](https://github.com/sagehou/termera/pull/31)

## Build and reproduce

Ghostty VT `1.0.2` is pinned to tag `vt-1.0.2` at `573c4a21e02311ae87844af26b6a7a179f82858e`. The installer checks archive SHA-256 digests against the upstream minisign-verified manifest. The Linux and Android source builds use Zig `0.17.0`, the matching dependency archive, `ReleaseFast` and the baseline CPU target. Windows x64 uses the official DLL with its MSVC import library. macOS verifies that the XCFramework static library contains both slices. [Release signatures](https://lib.ghostty.org/vt/installing.html) · [Pinned installer](../../../../proofs/ghostty-vt/install-pinned.py) · [P02 dependency review](https://github.com/sagehou/termera/pull/28)

Run from the repository root with Python 3.11+, Cargo from the pinned Rust toolchain and a native linker. Linux needs the Slint X11 and fontconfig prerequisites. On Windows, use the MSVC Rust toolchain, set `GHOSTTY_VT_DIR` to the installation directory and add its `bin` directory to `PATH` before running Cargo.

```sh
export GHOSTTY_VT_DIR="$(mktemp -d)/ghostty-vt"
python3 proofs/ghostty-vt/install-pinned.py "$GHOSTTY_VT_DIR"
cargo test --locked --manifest-path proofs/ghostty-vt/Cargo.toml
cargo test --locked --manifest-path proofs/slint-native/Cargo.toml --features ghostty-vt
SLINT_BACKEND=winit-software cargo run --locked --manifest-path proofs/slint-native/Cargo.toml --features ghostty-vt -- --smoke
```

The optional `ghostty-vt` feature loads the parsed viewport into the P04 Slint grids. The unit test checks foreground, background, cursor and size. The window smoke checks that the styled glyphs reach both native snapshots at 80×24 and 200×60. The proof uses four original bitmap glyphs. #10 owns general glyph shaping, color styles, image composition and a session-driven render loop. [P04 Slint proof](../slint/README.md)

For Android ARM64, provision the P04 SDK, NDK r29 and `cargo-apk` 0.10.0. Install `patchelf` on the Linux build host and use a separate Android prefix. Ghostty and Skia link as separate libraries because their Wuffs versions export symbols with the same names. The installer sets the Ghostty ELF SONAME to the APK basename and preserves its 16 KiB segment alignment. Stage the named library in the debug deps directory, which `cargo-apk` checks for native dependencies with Cargo 1.100.1. [Android toolchain setup](../slint/README.md#android)

```sh
export GHOSTTY_VT_DIR="$(mktemp -d)/ghostty-vt-android"
python3 proofs/ghostty-vt/install-pinned.py "$GHOSTTY_VT_DIR" --android-ndk "$ANDROID_NDK_ROOT"
cd proofs/slint-native
cargo fetch --locked
install -Dm644 "$GHOSTTY_VT_DIR/lib/libghostty-vt.so" target/aarch64-linux-android/debug/deps/libghostty-vt.so
CARGO_NET_OFFLINE=true cargo apk build --target aarch64-linux-android --lib --features ghostty-vt
```

Ghostty and its linked dependencies retain their upstream licenses. The adapter uses `GPL-3.0-only`. The only additional direct Rust build dependency is `cc` 1.12.0, already used by the native proof, under `MIT OR Apache-2.0`. The Android host uses `patchelf` as a standalone tool under `GPL-3.0-or-later` with its file-level notices. Preserve the native dependency notices and the Corresponding Source for any conveyed build. [Dependency inventory](https://github.com/sagehou/termera/pull/28) · [License strategy](../../../LICENSE_STRATEGY.md)

## Protocol results

| Family | Fixture result | Follow-up |
|---|---|---|
| ANSI/VT and screen modes | Cursor addressing and visibility, erase, SGR truecolor/inverse, DSR, alternate screen, margins and origin mode pass. | Extend the corpus with #10 applications. |
| Scrollback, resize and synchronized output | Bounded history drops old rows. Primary-screen resize reflows text and returns size reports in mode 2048. Mode 2026 keeps the previous frame until release. | #10 owns session pacing and the timeout for an unfinished synchronized update. |
| Unicode | Combining marks, wide CJK and a ZWJ emoji reach the owned cells. The joined emoji fixture enables DEC mode 2027. | #10 owns the default mode policy, font shaping and display validation. |
| Input encoding | Normal and application cursor keys, Kitty keyboard mode, SGR mouse click, focus gains/losses and safe bracketed paste pass. | #10 owns full key/mouse event coverage, IME and confirmation UI. |
| OSC 7, 8, 52 and 133 | Working-directory URI, hyperlink, and prompt state pass. OSC 52 read/write fixtures verify that clipboard requests have no OS side effects in the proof. | #10 owns explicit clipboard policy, URL handling and prompt navigation. |
| Search, extraction, selection and replay | Select-all text formatting unwraps soft wraps. Literal search, byte replay and a same-version snapshot restore match the expected content and modes. | #10 owns selection UI, AI context scope, redaction and recording format. |
| Kitty Graphics | Supported in the engine for the inline RGB fixture. Placement and deletion are observable. The proof disables file and shared-memory media. | Defer Slint image composition and PNG decoding policy to #10. |
| Sixel and iTerm2 inline images | Deferred. Each fixture yields zero image placements and preserves subsequent text. | Keep capability disabled until an implementation passes #10 acceptance. |
| ZMODEM | Deferred. The boundary fixture routes only the text spans to Ghostty and leaves the transfer bytes with the simulated transfer layer. | #13 owns detection and end-to-end transfers. |

The C bridge builds against the pinned headers and checks the loaded version and bridge layout sizes on construction. Each terminal and its buffers stay on the creating thread. It releases native handles on construction failure and drop. The feed and resize calls return PTY replies synchronously. An overflow after feed consumes input and drops the reply batch. The caller can handle the error without replaying the consumed bytes. Snapshots are opaque, in-memory values produced by the pinned adapter. [Bridge](../../../../crates/termera-terminal/src/ghostty/bridge.c) · [Rust adapter](../../../../crates/termera-terminal/src/ghostty/mod.rs) · [Protocol fixtures](../../../../proofs/ghostty-vt/tests/protocols.rs)

The default native scrollback is 1 MiB and 500 lines, pruned at Ghostty page boundaries. Each VT feed accepts up to 64 KiB and returns up to 64 KiB of replies. Frames allow up to 400×200 cells and 16 code points per cell, with a truncation flag on cells with longer clusters. The proof caps text extraction at 256 KiB, snapshots at 4 MiB, and Kitty image storage at 2 MiB.

## Platform evidence

| Target | Verified scope |
|---|---|
| Linux x64 and ARM64 | Source build and static link passed the 14 protocol fixtures, four Slint tests and Xvfb window snapshots. |
| Windows x64 | Official ZIP verified against the signed manifest. MSVC import link, DLL runtime, protocol fixtures and Slint window snapshots passed. |
| macOS ARM64 and Intel | The verified XCFramework passed static linking, protocol fixtures and Slint window snapshots on both architectures. |
| Android ARM64 | Source build, debug APK link and signature passed locally and in CI. The APK contains both ARM64 libraries and reports min SDK 26 and target SDK 35. Installed-app runtime and lifecycle are tracked in #20. |
| Windows ARM64 | Runtime unverified. #20 tracks the release artifact and target smoke. |

The native matrix ran against `947ccd6`. [Desktop and Android jobs](https://github.com/sagehou/termera/actions/runs/46860284322)

On Debian 12 x64, Bash 5.2.15, tmux 3.3a, Vim 9.0 (vim-tiny) and htop 3.2.2 produced output in isolated 80×24 PTYs. The replay checks the primary Bash screen, alternate screens for tmux, Vim and htop, expected visible text, and clean exits. The harness retains the synthetic transcripts in memory. #10 owns live PTY reply routing and Windows PowerShell via ConPTY. Install the four applications to reproduce the Linux replay.

```sh
cargo build --locked --example replay --manifest-path proofs/ghostty-vt/Cargo.toml
python3 proofs/ghostty-vt/pty-smoke.py proofs/ghostty-vt/target/debug/examples/replay
```

## Synthetic throughput and memory

The 2026-12-02 Linux x64 run used a Debian 12 container with two visible AMD EPYC 7K62 logical CPUs, Rust `1.100.1`, and the Zig `0.17.0` ReleaseFast library. Each of three samples fed 16,773,120 bytes through an 80×24 viewport with default scrollback, then alternated 80×24 and 200×60 over 40 resizes. At `f62c4d7`, median feed throughput was 260.56 MiB/s (260.02–261.71), median mean resize time was 0.3245 ms (0.3220–0.3258), and median mean frame-copy time was 0.2221 ms (0.2129–0.2507). The final grid reported 397,312 native bytes and 391 historical rows. The standalone child process peaked at 10,684 KiB RSS. P22 owns whole-app, GPU and matched uniTerm measurements. [Samples](linux-x64-release.csv) · [P22 / #19](https://github.com/sagehou/termera/issues/19)

```sh
cargo run --locked --release --example benchmark --manifest-path proofs/ghostty-vt/Cargo.toml
```
