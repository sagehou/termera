# Architecture decisions

This document records decisions and their status. A decision marked "accepted" is the current direction; validation may refine implementation details without changing the product goal.

## ADR-001: Rust as the application and business-logic language

**Status:** Accepted

Rust is the long-term language for session management, protocol adapters, persistence, security, AI/MCP, and the server. No permanent Go backend is planned.

**Rationale:** Fine-grained resource ownership, no tracing garbage collector, memory-safe concurrency, and one shared core across native and Web deployments.

## ADR-002: Slint for native UI

**Status:** Accepted, subject to platform and licensing validation

Slint is the native UI framework for desktop and Android. It avoids a WebView application shell and provides a cross-platform declarative UI model.

Before production adoption, validate required widgets, accessibility, CJK text input/IME, drag-and-drop, window management, GPU fallbacks, Android integration, and the applicable license.

### Licensing selection

Termera uses Slint under its GPLv3 option. The repository owner selected GPL-3.0-only for Termera's own source code, and the root LICENSE file is present. Slint's official license overview states that its framework is available under GPLv3 at no cost for open-source applications on desktop, mobile, Web, and embedded platforms.

No Royalty-free attribution route or paid Slint developer-seat clarification is required for this selected GPLv3 path. The dependency review in #2 must still inspect file-level licenses for Slint tools, examples, documentation, and third-party assets that Termera actually copies or redistributes.

Official references:
- https://github.com/slint-ui/slint/blob/master/LICENSE.md
- https://github.com/slint-ui/slint/blob/master/LICENSES/GPL-3.0-only.txt
- https://www.gnu.org/licenses/gpl-3.0.html

## ADR-003: Separate Svelte Web client

**Status:** Accepted

The Web client is a separate Svelte application consuming the shared Rust service API. Do not force the native UI to compile into the browser or duplicate business logic.

## ADR-004: Ghostty libghostty-vt as terminal state engine

**Status:** Conditional go for renderer and session integration

Use a small, version-pinned adapter around libghostty-vt. The current upstream release is 1.0.2 (2026-11-24), MIT licensed, and the C ABI is stable across 1.x releases from 1.0. This removes the earlier concern that the released C ABI is still experimental; it does not remove the need to validate behavior and platform packaging.

P05 validated the pinned ABI, core terminal fixtures, a Slint cell renderer, and platform packaging. Continue with the engine for text terminal integration. Route clipboard effects through application policy. Design image composition and ZMODEM stream handling in their owning features. Keep production support conditional on their acceptance results. [Protocol evidence and follow-ups](evidence/m0/ghostty/README.md)

Packaging constraints to account for:
- Linux has no official prebuilt package; build from source.
- The documented build requires a pinned Zig 0.17 toolchain.
- Windows x64 uses the pinned DLL and MSVC import library. Windows ARM64 runtime verification is tracked in #20.
- macOS uses the universal static XCFramework slice. Android uses a shared library to isolate the Wuffs symbols from Slint's Skia renderer.
- Use release tags and verify upstream signatures and checksums.

Official references:
- https://lib.ghostty.org/vt/
- https://lib.ghostty.org/vt/stability.html
- https://lib.ghostty.org/vt/installing.html
- https://lib.ghostty.org/vt/release-notes.html

## ADR-005: Tokio for asynchronous services

**Status:** Accepted

Tokio is the default async runtime for network sessions, server APIs, streaming, and background operations. Avoid blocking the async executor; use bounded blocking pools for unavoidable blocking APIs.

## ADR-006: SQLite for local persistence

**Status:** Accepted, implementation details pending

SQLite stores non-secret application data and versioned configuration. Secret values are held through platform secure storage or an encrypted vault with a documented key lifecycle.

## ADR-007: Native-first desktop and Android; server-backed Web

**Status:** Accepted

Desktop and Android use Slint. Docker Web uses Svelte and the shared Rust service layer. iOS and HarmonyOS remain future platform evaluations.

## ADR-008: Independent product design

**Status:** Accepted

Termera will establish its own information architecture, visual language, navigation, workflows, and component system. The reference application supplies capability requirements only.

## ADR-009: M0 is an evidence gate, not a demo milestone

**Status:** Accepted

M0 uses reproducible builds, automated proofs, license reviews and synthetic measurements to make integration decisions. Record an owner and fallback for each remaining capability gap. P22 and P23 recorded the original measurement and device gaps. P24G carries forward those applicable to the first release. [Execution order](EXECUTION_ORDER.md)


## ADR-010: Shared internationalization and environment-aware locale selection

**Status:** Accepted

Termera uses BCP 47 locale identifiers and a shared locale service for native and Web clients. Resolution order is explicit user preference, native OS/browser preferred language list, then English. Users can select System default or a specific locale, and changes apply immediately.

Chinese locale matching must distinguish Simplified and Traditional scripts. Language is never inferred from IP/geolocation. UI translations use one canonical source with reproducible Rust/Slint and Svelte adapters. Initial complete UI locales are English and Simplified Chinese; the architecture supports additional locales.

Terminal output, remote host data, SQL content, paths, identifiers, and user-generated data are not automatically translated.

P10A selects Fluent FTL because the Rust and Svelte adapters can load the same message IDs, text and plural forms. The application stores the user's locale override separately from the active catalog language. [Interface language contract](I18N.md)


## ADR-011: GPL-3.0-only for Termera and Slint GPLv3

**Status:** Accepted by repository owner; implemented in the repository LICENSE file.

- Termera's own source code is licensed under **GNU GPL version 3 only** (SPDX: `GPL-3.0-only`).
- Slint is used under its **GNU GPLv3** licensing option.
- The project does not offer an "or later" grant. The selected SPDX identifier is `GPL-3.0-only`.
- The full license text is in the repository root `LICENSE`.
- New Termera source files should carry an SPDX header identifying `GPL-3.0-only`.
- Distributed binaries must be accompanied by the Corresponding Source or a GPLv3-compliant source offer/access method.
- Interactive application interfaces must provide the appropriate legal notices required by GPLv3 section 5(d): copyright notice, no-warranty notice, statement of GPL rights, and a way to view the license.
- Third-party dependencies retain their own licenses. Maintain a complete dependency and asset inventory, preserve notices, and verify GPLv3 compatibility before distribution.
- Apache-2.0 and MIT dependencies may be included in a GPLv3-covered combined work where their terms are compatible; this does not relicense the original upstream dependency itself.
- This is not AGPL. Merely operating a modified Termera Web service for users over a network does not, by itself, trigger GPLv3 source-conveyance obligations. If network-use source disclosure becomes a product requirement, revisit AGPL-3.0.

Rationale: Slint's official repository explicitly offers the framework under GPLv3 at no cost for open-source applications on desktop, mobile, Web, and embedded targets. Slint also states that application developers may choose GPLv3-compatible terms. This avoids the Royalty-free license's attribution and developer-seat ambiguity for this project.

Official references:
- https://github.com/slint-ui/slint/blob/master/LICENSE.md
- https://github.com/slint-ui/slint/blob/master/LICENSES/GPL-3.0-only.txt
- https://www.gnu.org/licenses/gpl-3.0.html
- https://spdx.org/licenses/GPL-3.0-only.html

## ADR-012: Platform-specific capability matrix

**Status:** Accepted

Termera targets Windows, macOS, Linux, Android, and server-backed Web, but individual capabilities are not assumed to be universally available. The platform capability matrix is authoritative for intended support and must be updated with evidence from technical proofs and implementation tests.

## ADR-013: Native remote desktop frames in Slint

**Status:** Conditional go for native frame and input integration

Use an owned framebuffer between a Rust session and Slint. Apply damage rectangles to the framebuffer, keep one pending complete image for the UI and map input through the displayed image geometry. Start with CPU pixel buffers and the software renderer. FemtoVG can upload the same buffers when its backend is available. Keep direct texture ownership and partial GPU uploads for a measured production follow-up.

VNC is the first proven frame source. Evaluate IronRDP's decoded output against the same boundary. Evaluate SPICE display, input and audio channels with their native library and packaging constraints. Keep X11 forwarding separate. [P06 evidence and provider decisions](evidence/m0/remote-desktop/README.md)

## ADR-014: Dependency requirements and update policy

**Status:** Accepted

`Cargo.toml` uses caret requirements (`"1.2.3"`) for direct dependencies and `Cargo.lock` records the reviewed, reproducible set. CI resolves and builds with `--locked`, so a manifest change cannot silently move a version, while a routine `cargo update` can take semver-compatible patch and minor releases without editing manifests.

- Prefer the latest stable release of a dependency. Do not pin a pre-release (`-alpha`, `-beta`, `-rc`) or vendor a crate. A candidate that only resolves through pre-release cryptography is not adoptable; the read-only SMB provider stayed blocked on exactly that condition (see `FILES.md`).
- Review maintenance status, license, platform support and security posture before adding a dependency, and record the result in the owning document (for example `FILES.md` for a file provider).
- Keep the reviewed versions visible: the owning document names the locked version, and CI proves the lock still builds.
- Update deliberately in small changes. A dependency change lands with the code and tests that exercise it, not as a drive-by edit in an unrelated pull request. A bump that changes a crate the proof workspaces include must update their separate lockfiles in the same change, and the lock diff must be reviewed: a targeted `cargo update` can re-resolve unrelated entries in a small graph, so keep only the intended version and checksum changes.
- A known upstream advisory without a fixed release is recorded with its identifier and review date instead of being hidden. `RUSTSEC-2026-0542` (`humantime` is unmaintained, all versions affected) is tracked that way for the S3 adapter's `object_store` dependency.
- Two current exceptions show the rule in practice. The SSH transport stays on `russh` 0.65.4 because 0.66.0 requires pre-release `ssh-cipher` and `ssh-encoding` builds; 0.65.4 is the latest release whose full graph is released crates. SMB stays unimplemented for the same reason: every `smb` release resolves only through pre-release builds, currently `sspi`'s `rsa`/`pkcs1`/`picky` pins plus the `kbkdf` pre-release requirement.
- `cc` and `tower-http` follow the rule directly: both move to their current stable release in the same change that introduces this policy.

## ADR-015: Remote desktop providers for P19

**Status:** Accepted

- VNC uses `vnc-rs` 0.6.1, the transport exercised by P06, behind a UI-independent provider. The adapter offers `None` and `VncAuth`, Raw/CopyRect/ZRLE/TRLE, Latin-1 clipboard, resize and bounded reconnect. It does not claim TLS, VeNCrypt, Apple ARD or JPEG Tight support.
- RDP uses `rdp-proto` 1.0.0, a pure-Rust stack with only `ring`, `rustls` and `zeroize` as direct dependencies. The adapter enables TLS/NLA, bitmap updates, clipboard, Display Control and auto-reconnect, and requires an explicit certificate policy. IronRDP 0.17 is rejected because its connector pins the pre-release `picky 7.0.0-rc.25`, which conflicts with ADR-014.
- SPICE remains a blocked provider boundary. spice-gtk needs native LGPL packaging and a hosted QEMU fixture; the evaluated pure-Rust client is experimental and does not meet the clipboard/TLS/frame acceptance conditions.
- X11 forwarding is an SSH transport capability. It sends `x11-req` on a kept-open session channel with a fresh fake MIT magic cookie and bridges server-opened X11 channels to a local display. It never parses or logs X11 payloads.
- Frames cross the provider/view boundary as one bounded pending RGB image; input uses one bounded command queue. A full queue cancels the session rather than dropping a key or button release. [Remote desktop](REMOTE_DESKTOP.md)

## ADR-016: Injected AI transport and framed MCP

**Status:** Accepted; implemented in `termera-ai`.

Model providers are adapted behind `ModelTransport`. The crate ships one production transport over TLS and accepts a scripted transport in tests, so provider protocol behaviour is verified without a network dependency. Streaming is parsed from Server-Sent Events incrementally and every provider event maps to the shared `ChatEvent` model; a provider is never allowed to collect an unbounded response.

MCP uses newline-delimited JSON-RPC 2.0 over an `McpTransport`. Framing, bounds, authentication and cancellation live in the crate so a stdio or authenticated HTTP adapter only supplies the byte channel. The server reuses the same tool dispatch path as the in-process agent, which keeps permissions, confirmation and audit identical on both entry points.

A tool is described by a JSON Schema subset rather than free-form text, and a destructive classification always requires consent unless the profile explicitly disables destructive operations. This keeps the model, the policy and the executor from disagreeing about what a tool will do.
