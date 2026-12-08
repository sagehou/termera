# Remote desktop proof

**Conditional GO for native frame and input integration.** A Slint window presents continuous synthetic frames and a real TigerVNC stream. P19 implements the production provider boundary, VNC/RDP adapters, and SSH X11 forwarding; SPICE remains blocked with its provider gap recorded. [P06 / #22](https://github.com/sagehou/termera/issues/22) · [PR #32](https://github.com/sagehou/termera/pull/32) · [P19 / #12](https://github.com/sagehou/termera/issues/12) · [Remote desktop](../../../REMOTE_DESKTOP.md) · [ADR-013](../../../DECISIONS.md#adr-013-native-remote-desktop-frames-in-slint)

## Run the proof

Use the repository's Rust toolchain and the P04 Slint build prerequisites. The `remote-desktop` Cargo feature enables a separate native proof window and can be built independently of the terminal engine. [Slint build prerequisites](../slint/README.md#build-and-run)

```sh
cargo test --locked --manifest-path proofs/remote-desktop/Cargo.toml
cargo test --locked --manifest-path proofs/slint-native/Cargo.toml --features remote-desktop
cargo run --locked --manifest-path proofs/slint-native/Cargo.toml --features remote-desktop -- --remote-desktop
```

On Linux, install Xvfb, Xauth, TigerVNC standalone server and Python Tk. The integration fixture starts its own X desktop and RFB listener on loopback. It uses synthetic colors and text and exits with the server and its helper processes. The `--vnc PORT` mode accepts an IPv4 loopback port for the same proof. [TigerVNC fixture](../../../../proofs/remote-desktop/tigervnc-smoke.py)

```sh
cd proofs/slint-native
cargo build --locked --features remote-desktop
SLINT_BACKEND=winit-software xvfb-run -a -s '-screen 0 1280x800x24' \
  target/debug/termera-slint-proof --remote-desktop-smoke
SLINT_BACKEND=winit-software xvfb-run -a -s '-screen 0 1280x800x24' \
  /usr/bin/python3 ../remote-desktop/tigervnc-smoke.py target/debug/termera-slint-proof
```

## What the tests exercise

| Area | Evidence |
|---|---|
| Continuous presentation | The synthetic source changes its frame every 16 ms and the smoke installs at least 90 images while exercising input. The window screenshots contain the expected colors. |
| Real frames | TigerVNC 1.12 on Debian 12 negotiates RFB and Raw RGBX. Slint displays the actual Tk fixture pixels. The client uses an incremental request after TigerVNC answers the initial full request with layout information. |
| Pointer, keyboard and focus | A click at a scaled viewport coordinate arrives within two remote pixels of `(160, 240)`. The remote fixture displays a different color on F8 and another when Slint releases the held key on focus loss. Tab stays available for local focus traversal. |
| Clipboard | An explicit send forwards an ASCII fixture from the local X11 clipboard. The remote fixture replies with different text. The smoke confirms the local clipboard retains its original contents until the user copies the received text. |
| Resize | The local viewport preserves aspect ratio after resizing. The VNC server accepts an ExtendedDesktopSize request for 800×600 and sends frames at the new size. |
| Reconnect | The proof discards queued input from the previous connection and obtains fresh server geometry and pixels from a new handshake. |
| Queue and ownership | Unit tests verify rectangle bounds, RGBX conversion, preservation of pixels outside a damage rectangle, invalid clipboard rejection and input overflow cancellation. Slint tests verify coordinate mapping, key mapping and replacement of an unpresented frame without a second wake. |

The worker applies damage rectangles to an owned RGB buffer before publishing a complete image. Incomplete rectangle bytes or invalid bounds leave the buffer unchanged. The renderer consumes an owned Slint image. One complete image can wait for the UI, with one scheduled wake. A newer image replaces the pending one while the displayed image stays available. The viewport allows up to 2,073,600 pixels and retains up to 4 KiB of ASCII clipboard text. The 32-slot input queue shuts down the worker on overflow to avoid dropping a release while keeping the connection active.

The worker has a three-second connection and handshake deadline and a two-second input dispatch deadline. The pinned provider bounds resize dispatch and confirmation separately. Idle incremental reads wait for damage and are cancellable. The window closes through explicit session shutdown and worker join. The candidate provider also has its own decoder and transport queues. Its 4,096 network slots each accept up to 65,535 bytes. Size those queues for the production workload in P19. The proof's one-frame UI queue covers presentation backpressure.

## Provider decisions

| Provider | Decision and remaining work |
|---|---|
| VNC | Continue native integration with the proven owned RGB boundary. This proof negotiates Raw encoding and desktop size on a loopback endpoint. P19 owns authenticated transport, encodings, Unicode clipboard, full input coverage and multi-monitor behavior. [RFB spec](https://www.rfc-editor.org/rfc/rfc6143.html) · [vnc-rs 0.6.1](https://crates.io/crates/vnc-rs/0.6.1) |
| RDP | Evaluate IronRDP 0.17 for native decoded frames. P19 owns authenticated sessions, display control, clipboard channels and codec coverage. [IronRDP 0.17.0](https://crates.io/crates/ironrdp/0.17.0) |
| SPICE | Evaluate display and input channels through spice-gtk 0.41. P19 owns the target-platform loader, codec support and LGPL packaging review. Keep the capability disabled until the provider passes. [SPICE downloads](https://www.spice-space.org/download.html) |
| X11 forwarding | Use an SSH X11 channel with an X server or compositor integration. Track display setup and authorization per target. [RFC 4254 section 6.3](https://www.rfc-editor.org/rfc/rfc4254.html#section-6.3) |

The shared proof crate has no Slint dependency. Tokio `1.54.1` and vnc-rs `0.6.1` use `MIT OR Apache-2.0`. The 79 registry versions in the proof lockfile returned zero OSV matches on 2026-12-02. TigerVNC and Tk are installed as external test tools. Maintain upstream notices and corresponding source obligations for release builds. [P02 dependency review](https://github.com/sagehou/termera/pull/28) · [License strategy](../../../LICENSE_STRATEGY.md) · [OSV](https://osv.dev/)

## Platform and timing evidence

Debian 12 x64 passed the software-rendered synthetic and TigerVNC smokes under Xvfb. At `dab50b1`, the hosted synthetic smoke passed on Windows x64, macOS ARM64 and Ubuntu x64. The Ubuntu VNC smoke installed nine frames and measured 14.509 ms mean image install, 71.22 ms pointer-to-readback and 69.42 ms key-to-readback. Android integration and real-device runtime remain release follow-ups, along with other target-specific input and GPU behavior. [Platform CI](https://github.com/sagehou/termera/actions/runs/46871051840) · [P23 / #20](https://github.com/sagehou/termera/issues/20)

The renderer comparison ran the same synthetic workload three times per backend on Ubuntu 24.04 x64 with Rust 1.100.1 and Slint 1.19.1. Both backends used the same debug build with debug symbols disabled. FemtoVG used Mesa software OpenGL. The table reports medians and ranges. [Raw samples](linux-x64-renderers.csv) · [Linux job log](https://github.com/sagehou/termera/actions/runs/46871051840/job/143425007588)

| Metric | Slint software | FemtoVG on Mesa |
|---|---:|---:|
| Mean image install per run (ms) | 8.510 (7.996–8.773) | 7.832 (7.061–8.081) |
| Pointer to snapshot readback (ms) | 75.29 (75.16–83.05) | 61.51 (61.07–63.42) |
| Key to snapshot readback (ms) | 75.47 (74.89–91.79) | 40.10 (35.27–74.94) |
| Process CPU time (s) | 1.23 (1.19–1.28) | 1.74 (1.63–2.73) |
| Peak process RSS (KiB) | 51,984 (51,884–52,316) | 177,172 (175,164–204,292) |

Frame install measures from producer work to setting the Slint image. Pointer and key times include snapshot readback and the 35 ms test observation interval. GNU time samples the client process, including its worker threads. Virtual display servers are separate test infrastructure.

The first FemtoVG run took 8.37 seconds and coalesced 425 frames. The other two took 1.59–1.68 seconds. The software runs completed in 1.53–1.56 seconds with lower peak RSS, so software remains the proof default. Direct texture upload and physical GPU allocation measurements follow in P19 and P22. [P19 / #12](https://github.com/sagehou/termera/issues/12) · [P22 / #19](https://github.com/sagehou/termera/issues/19)
