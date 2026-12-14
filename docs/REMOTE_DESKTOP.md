# Remote desktop

`termera-remote` is the UI-independent P19 provider layer for RDP, VNC, SPICE, and X11 forwarding. It completes the provider boundary proven by P06 and keeps every protocol behind an explicit capability record. [P19 / #12](https://github.com/sagehou/termera/issues/12) · [ADR-013](DECISIONS.md#adr-013-native-remote-desktop-frames-in-slint) · [P06 evidence](evidence/m0/remote-desktop/README.md)

The crate does not depend on Slint, Svelte, a terminal engine, or a windowing system. The native client consumes owned RGB frames and maps input through `termera-native::remote_desktop`; a Web deployment must run the same providers on the server and carry only bounded encoded frames and input events to the browser.

## Provider status

| Provider | Linux | macOS | Windows | Android | Web |
|---|---|---|---|---|---|
| VNC/RFB | Implemented | Implemented | Implemented | Unsupported in this increment | Server-backed only |
| RDP | Implemented | Implemented | Implemented | Unsupported in this increment | Server-backed only |
| SPICE | Blocked | Blocked | Blocked | Blocked | Blocked |
| X11 forwarding | Implemented with an external X server | Implemented with an external X server | Implemented with an external X server | Unsupported | Not applicable |

`Status::Implemented` means the adapter is in the workspace and has repository tests. It does not mean every server, codec, or device variation is accepted. `Status::Blocked` is a recorded provider gap, not a silent stub. The authoritative platform matrix remains [PLATFORM_CAPABILITIES.md](PLATFORM_CAPABILITIES.md).

## Shared boundary

| Type | Contract |
|---|---|
| `FrameSink` | Keeps at most one undelivered complete RGB image. A new frame replaces the pending one and increments the coalesced count. Closing the sink drops the pending image and wakes consumers. |
| `Frame` | Top-down RGB bytes, a `Size`, a monotonic sequence, and the decode-ready `Instant`. The maximum desktop is 3840×2160. |
| `Commands` | A bounded 64-slot input queue. A full queue cancels the session instead of dropping a key-up or button-up. Clipboard is bounded to 16 KiB UTF-8 and text to 4096 characters. |
| `Input` | X11 keysym key events, printable text for RDP Unicode input, pointer position and held mask, wheel steps, release-all, clipboard, resize, and reconnect. |
| `Event` | Connecting, connected, clipboard, desktop size/layout, certificate fingerprint, reconnect progress, failure, disconnected, and closed. |
| `Session` | Owns the worker thread and cancellation token. Shutdown cancels and joins. A dropped session does the same. |

The worker never draws. Providers apply protocol damage to an owned surface and publish one complete image at a time. The UI can call `FrameSink::take` from its event loop or await `FrameSink::next`. A frame offered after the consumer closes the sink stops the provider.

## VNC

The VNC adapter uses the `vnc-rs` 0.6.1 transport tested by P06. [RFB specification](https://www.rfc-editor.org/rfc/rfc6143.html) · [vnc-rs](https://crates.io/crates/vnc-rs/0.6.1)

| Area | Implemented contract |
|---|---|
| Versions | RFB 3.3, 3.7 and 3.8 negotiation through the provider. |
| Security | `None` and `VncAuth` (DES challenge). No VeNCrypt, TLS, Apple ARD, or SASL. |
| Encodings | Raw, CopyRect, ZRLE, TRLE, DesktopSize and ExtendedDesktopSize. Tight/JPEG is not offered because the adapter has no JPEG decoder. |
| Input | X11 keysyms, pointer mask, wheel as buttons 4/5, release-all, resize request. |
| Clipboard | ISO 8859-1 only, on both directions. Non-Latin-1 text is refused with `clipboard_rejected`; the session stays alive. |
| Geometry | Raw and CopyRect rectangles are bounds-checked. Invalid rectangles fail the session without partially mutating the surface. |
| Multi-monitor | ExtendedDesktopSize screens are exposed as `Event::DesktopLayout`; the frame is the layout's bounding box. |
| Reconnect | Explicit `Input::Reconnect` and bounded automatic retries with backoff; queued input from the previous desktop is discarded. |
| Timeouts | 10 s connect/handshake and 3 s input dispatch by default. |

VNC itself has no transport encryption or server authentication. Treat the network as untrusted and tunnel VNC through SSH or a trusted private network; the adapter does not hide that limitation.

## RDP

The RDP adapter uses `rdp-proto` 1.0.0, a pure-Rust stack written from the Microsoft Open Specifications. It was selected after IronRDP 0.17 was rejected: `ironrdp-connector` pins the pre-release `picky 7.0.0-rc.25`, which violates the dependency rule for released cryptography recorded in ADR-014. [rdp-proto](https://crates.io/crates/rdp-proto/1.0.0) · [MS-RDPBCGR](https://learn.microsoft.com/openspecs/windows_protocols/ms-rdpbcgr/)

| Area | Implemented contract |
|---|---|
| Security | TLS 1.2/1.3 and CredSSP/NTLMv2. Legacy RDP security is disabled. RD Gateway, RDSTLS, and smart-card auth are not offered. |
| Certificate policy | `Pinned(sha256)` accepts only the owner-approved certificate. `AcceptAny` is explicit and intended for disposable fixtures or trusted test networks. The default rejects an unknown certificate and publishes `Event::Certificate(fingerprint)` for approval. |
| Display | Bitmap updates only, decompressed by `rdp-proto`. GFX/H.264, RemoteFX, surface commands, drawing orders, and bitmap-cache persistence stay off. |
| Input | US-layout Set-1 scancodes for common keys and modifiers, Unicode input when the server advertises it, pointer buttons, wheel, and release-all. |
| Clipboard | `cliprdr` text redirection with a 16 KiB bound. File-list clipboard and image formats are not offered. |
| Resize | Display Control resize request. The server may reject or ignore it; the session reports a resize failure without dropping the desktop. |
| Multi-monitor | Initial monitor layout and server Monitor Layout PDUs are exposed through `Event::DesktopLayout`. A server change reallocates the surface. |
| Reconnect | Bounded retries with the server's auto-reconnect cookie when the transport drops; server-initiated logoff/disconnect is not retried. |
| Timeouts | 20 s default connection budget; every poll is bounded and cancellation shuts the socket down. |

The `rdp-proto` candidate is new and the adapter deliberately keeps the conservative feature set. Enabling GFX, UDP multitransport, or drawing orders requires a separate acceptance round against a documented server matrix.

## SPICE

SPICE stays **blocked** in this increment. The adapter boundary validates a saved endpoint and reports the exact missing work instead of presenting a partial or unverified desktop. The evaluated options were:

- **spice-gtk**: a native GObject library with LGPL packaging, a GLib main loop, and display/audio/input channels. It needs a per-platform loader and a hosted QEMU/SPICE fixture; neither is present in this increment.
- **pure-Rust `spice-client`**: experimental, reports a deprecated/ambiguous GPL metadata value, has no clipboard or TLS, and its event loop takes ownership of display channels before a surface can be read reliably.

Missing requirements recorded by `SpiceConfig::missing_requirements`:

1. An approved native or pure-Rust SPICE display/input provider.
2. LGPL packaging and dynamic-loader review for spice-gtk.
3. A hosted QEMU/SPICE display, input, and clipboard fixture.
4. Authentication, TLS, codec, and multi-monitor acceptance evidence.

`Session::start` returns `unsupported` for a SPICE provider. The capability matrix keeps SPICE at the partial/blocked level until these items land.

## X11 forwarding

X11 forwarding is an SSH transport capability, implemented in `termera-protocols::ssh`. It follows RFC 4254 section 6.3. [RFC 4254](https://www.rfc-editor.org/rfc/rfc4254.html#section-6.3)

1. The SSH connection sets `SshOptions::x11`; the destination handler accepts server-opened `x11` channels into a bounded broker.
2. `SshConnection::open_x11` opens a session channel and sends `x11-req` with `MIT-MAGIC-COOKIE-1`, a fresh random fake cookie, the requested screen, and `want_reply`.
3. Each server-opened `x11` channel is bridged byte-for-byte to the local X server. The bridge limits concurrent channels to eight and never parses or logs X11 payloads.
4. `X11Display::parse` accepts `:N`, `unix:N`, `host:N`, and `host:N.S`; `X11Display::tcp` supports custom endpoints. Unix sockets are used on Unix, TCP port 6000+N otherwise.
5. The session channel is kept open for the forwarding lifetime. Cancellation closes the bridge and the session channel.

An external X server is required. Linux normally has one; macOS uses XQuartz and Windows uses a third-party X server. Android and Web cannot host this integration and are recorded as unsupported. X11 clipboard, selection, and input are handled by the local X server and the forwarded X11 protocol, not by a Termera clipboard channel.

## Saved profiles and capabilities

`termera-domain::ConnectionTarget` now has explicit `Rdp`, `Spice`, and `X11` variants (alongside the existing `Vnc`). They are persisted by `termera-storage`, mapped to `rdp`/`spice`/`x11` by the Web v1 adapter, and advertise `Capability::RemoteDesktop`. Usernames, domains, and hosts are validated before a profile is saved. Credentials remain owner-scoped secret references; a target never stores a password.

The native preview reports remote-desktop capability for all four desktop target kinds. The full desktop view and credential prompt are the next application increment; the provider and adapter boundaries are testable without a view.

## Platform adaptation

| Platform | Provider behavior |
|---|---|
| Linux | VNC and RDP workers run on a current-thread Tokio runtime or a dedicated thread. X11 uses the local Unix socket or TCP display. |
| macOS | VNC and RDP run natively. X11 needs XQuartz and an explicit `X11Display`; the system `DISPLAY` is not assumed. |
| Windows | VNC and RDP run natively. X11 needs an external X server over TCP; Unix sockets are unavailable. |
| Android | The crate compiles as a library, but no provider is claimed in this increment: there is no touch/IME integration or mobile lifecycle acceptance. The platform records `unsupported`. |
| Web | The server can run VNC/RDP/X11 providers under tenant scope; the browser receives frames and input through a future server stream. No browser-local claim is made. |

## Security boundaries

- VNC is unencrypted; use SSH or a trusted network.
- RDP pins the server certificate before credentials are sent. `AcceptAny` must never be a default.
- Clipboard text is bounded and never logged. X11 payloads are not parsed or logged.
- Input queue overflow stops the session rather than leaving a remote key or button held.
- No provider writes a password, certificate private key, clipboard payload, or frame to disk in this increment.
- `Session` cancellation is explicit; dropping the handle cancels and joins the worker.

## Verification

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --locked -p termera-remote -p termera-protocols --all-targets -- -D warnings
cargo test --locked -p termera-remote
cargo test --locked -p termera-test-fixtures --test x11
cargo test --locked -p termera-native --features remote-desktop remote_desktop
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

The TigerVNC fixture runs the real provider against a disposable authenticated RFB server:

```sh
cargo build --locked -p termera-remote --example vnc-smoke
python3 crates/termera-remote/tests/tigervnc-smoke.py target/debug/examples/vnc-smoke
```

Acceptance evidence:

| Claim | Test |
|---|---|
| Frame sinks keep one image and report coalescing | `frame::tests::the_sink_keeps_only_the_latest_frame` |
| Waiting consumers wake for a frame and on close | `frame::tests::waiting_consumers_wake_for_a_new_frame_and_on_close` |
| Damage rectangles are bounded and atomic | `frame::tests::rgbx_updates_are_atomic_and_preserve_neighbours`, `frame::tests::rdp_updates_and_overlapping_copies_are_bounded` |
| A full input queue cancels without dropping a release | `input::tests::a_full_queue_cancels_instead_of_dropping_a_release` |
| Clipboard sequences and bounds are enforced | `input::tests::invalid_clipboard_never_consumes_capacity`, `input::tests::clipboard_sequences_only_change_for_new_local_text` |
| VNC authentication, frames, input, and clipboard work against RFB | `tests/vnc.rs::vnc_auth_frame_input_and_clipboard_are_exercised` |
| VNC without authentication still handshakes | `tests/vnc.rs::an_unauthenticated_vnc_endpoint_still_gets_a_handshake` |
| Real TigerVNC frame and clipboard round trip | `crates/termera-remote/tests/tigervnc-smoke.py` |
| RDP connection failures are bounded and reported | `tests/rdp.rs::a_refused_rdp_connection_is_reported_without_an_unbounded_retry` |
| RDP profiles reject unsafe values | `tests/rdp.rs::rdp_configuration_rejects_unsafe_or_incomplete_values` |
| SPICE is blocked before a worker starts | `lib::tests::spice_is_blocked_before_a_worker_starts` |
| Provider debug output redacts credentials | `lib::tests::configuration_debug_output_never_contains_credentials` |
| X11 display syntax is bounded | `ssh::x11::tests::display_forms_are_parsed_without_ambiguity` |
| X11 options bound the remote screen | `ssh::x11::tests::x11_options_bound_the_screen` |
| An SSH X11 channel is bridged to a local display | `tests/x11.rs::an_ssh_x11_channel_is_bridged_to_the_local_display` |
| X11 requires explicit connection opt-in | `tests/x11.rs::x11_forwarding_requires_the_connection_option` |
| Desktop targets carry remote-desktop capability | `termera-domain::model::tests::desktop_endpoints_validate_hosts_accounts_and_domains` |
| Native frames and viewport input mapping | `termera_native::remote_desktop::tests::viewport_letterboxes_and_maps_to_desktop_pixels`, `termera_native::remote_desktop::tests::a_frame_becomes_a_slint_image_with_the_same_geometry` |
| Capability records do not overclaim mobile or SPICE | `platform::tests::desktop_capabilities_are_implemented_and_mobile_claims_are_not_made` |

Hosted evidence at `e0d38c6`:

| Workflow | Run | Result |
|---|---|---|
| Remote desktop | [48080331694](https://github.com/sagehou/termera/actions/runs/48080331694) | Linux contracts, Clippy, provider tests, the SSH X11 bridge, the native adapter and the real TigerVNC fixture passed. Windows and macOS compatibility jobs passed. |
| Rust CI | [48080331766](https://github.com/sagehou/termera/actions/runs/48080331766) | Workspace formatting, check, Clippy and tests passed on Linux, macOS and Windows. |
| Native shell | [48077541607](https://github.com/sagehou/termera/actions/runs/48077541607) | Native shell and Android ARM64 builds passed with the new crate in the workspace. |

The repository evidence summary is [P19 evidence](evidence/p19/README.md).

## Remaining work

1. RDP interoperability against a hosted xrdp server, plus additional VNC encodings and server variants.
2. SPICE provider and QEMU fixture after the packaging/licensing review.
3. Native credential prompt, saved-profile editor, desktop pane, touch/IME mapping, and Web frame streaming.
4. Real-device and GPU checks before claiming a desktop protocol on any target, outside [P24 P0](PLATFORM_CAPABILITIES.md#p24-release-scope).
5. Performance measurement of frame latency, input latency, CPU, memory, and GPU uploads on target hardware.
