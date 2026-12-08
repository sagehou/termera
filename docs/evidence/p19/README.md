# P19 remote desktop evidence

This is the review summary for [#12](https://github.com/sagehou/termera/issues/12). The implementation contract and security boundaries are in [REMOTE_DESKTOP.md](../../REMOTE_DESKTOP.md); this file records what was exercised and what remains open.

## Provider status at `e0d38c6`

| Provider | Status | Implemented and tested | Open |
|---|---|---|---|
| VNC | Implemented | RFB 3.3/3.7/3.8, `None`/`VncAuth`, Raw/CopyRect/ZRLE/TRLE, Latin-1 clipboard, resize, pointer/keyboard, bounded reconnect. Loopback RFB fixtures and a real authenticated TigerVNC desktop passed. | VeNCrypt/TLS, Apple ARD, JPEG Tight, additional servers. |
| RDP | Implemented | TLS/NLA provider over `rdp-proto`, explicit certificate policy, bitmap frames, fast-path input, clipboard, Display Control resize, auto-reconnect, bounded failures. Hosted provider and failure-path tests passed. | A real xrdp session on hosted CI; GFX/H.264, UDP multitransport, RD Gateway. |
| SPICE | Blocked | Endpoint validation, capability record and `missing_requirements` evidence are in place. `Session::start` returns `unsupported`. | An approved provider, LGPL packaging, QEMU fixture, codec/clipboard acceptance. |
| X11 | Implemented | SSH `x11-req` with a fake MIT cookie, server-channel broker, local TCP/Unix display bridge, bounded concurrency. A loopback SSH server opened an `x11` channel and its payload was echoed through a local display socket. | Real XQuartz/VcXsrv sessions and Android/Web hosting. |

## Commands and hosted runs

The repository checks are:

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo clippy --locked -p termera-remote -p termera-protocols --all-targets -- -D warnings
cargo test --locked -p termera-remote
cargo test --locked -p termera-test-fixtures --test x11
cargo test --locked -p termera-native --features remote-desktop remote_desktop
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

The real VNC fixture is:

```sh
cargo build --locked -p termera-remote --example vnc-smoke
python3 crates/termera-remote/tests/tigervnc-smoke.py target/debug/examples/vnc-smoke
```

| Workflow | Run | Result |
|---|---|---|
| Remote desktop | [48080331694](https://github.com/sagehou/termera/actions/runs/48080331694) | Contracts, Clippy, provider tests, X11 bridge, native adapter, TigerVNC fixture, Windows and macOS compatibility passed. |
| Rust CI | [48080331766](https://github.com/sagehou/termera/actions/runs/48080331766) | Workspace suite passed on Linux, macOS and Windows. |
| Native shell | [48077541607](https://github.com/sagehou/termera/actions/runs/48077541607) | Desktop native shell and Android ARM64 checks passed with the new crate in the workspace. |

## Open items

1. A hosted xrdp session and additional VNC server/encoding combinations.
2. SPICE provider after the packaging/licensing and QEMU fixture review.
3. Native credential prompt, saved-profile editor and desktop pane; Web frame streaming.
4. Physical Windows/macOS/Android/GPU acceptance, owned by P23.
5. Frame/input latency, CPU, memory and GPU upload measurements on target hardware.
