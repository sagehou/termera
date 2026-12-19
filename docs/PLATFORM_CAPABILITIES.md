# Platform capability matrix

## P24 release scope

[P24 tracker](https://github.com/sagehou/termera/issues/79) · [Actual integration](FEATURE_PARITY.md#p24-integration-audit) · [Acceptance](QUALITY.md#release-gate)

P0 blocks first delivery on the named target. P1 improves the first workflows without blocking release. P2 belongs to a later version. Deferred has no current implementation commitment. These are targets. Gate actions on actual provider, platform and permission checks.

| Priority | Windows x64 · lead desktop | Docker Web · Linux server and browser | Android ARM64 · mobile companion |
|---|---|---|---|
| P0 access | Profile CRUD, credential references, host trust, SSH, PowerShell and CMD | User and permission management, authorized profiles, vault and SSH | Touch profile management, secure authentication and SSH |
| P0 terminal | Ghostty VT, tabs, splits, search, selection, clipboard, reconnect, IME and shortcuts | VT screen and input, resize, selection, clipboard, reload and scoped reattachment | Touch selection, modifier bar, IME, rotation, session switch and recovery |
| P0 files | Local and SFTP browse, changes and transfer | Remote SFTP management and browser upload/download | System picker and scoped SFTP browse and transfer |
| P0 operations | PostgreSQL workbench, Docker Engine, Kubernetes, host overview | PostgreSQL workbench, Docker Engine and Kubernetes through the server | Session and transfer activity |
| P0 assistance | Scoped AI chat, tool review, approval, denial and cancellation | Same guarantees per user and tenant | Explicit context, assistance and touch approvals |
| P0 delivery | Signed installer, upgrade, rollback, uninstall and data choice | Persistent image deployment, HTTPS/WSS, backup, restore and graceful shutdown | Signed APK, install and upgrade on physical hardware, power and lifecycle tests |
| P1 | Jump hosts, tunnels, WSL, SCP, FTP/FTPS, WebDAV, S3, Podman, network diagnostics, import/export, themes and binding editor | More database engines, Podman, additional file transports and monitoring | Kubernetes inspection and common actions, monitoring, compact queries, quick commands and history |
| P2 | RDP/VNC, X11, privileged operations and additional terminal protocols | Remote desktop and advanced fleet operations | Advanced layouts and peripheral protocols |

All clients require accessible controls, English and Simplified Chinese, bounded work, secure storage or explicit prompts, audit redaction and recovery. PostgreSQL is the initial remote SQL acceptance fixture. P1 includes additional existing database engines, Skills and MCP management UI and encrypted sync UI on Windows and Web. Automatic updates are P2. Existing features outside P0 retain tests and safety requirements.

**Deferred** covers SMB [#63](https://github.com/sagehou/termera/issues/63), SPICE, macOS-specific work, Linux desktop distribution, Windows ARM64 certification and iOS development. Preserve existing compatibility paths and CI. Linux remains a required Web host. A shared defect found on any OS still counts.

## Longer-term capability targets

The following design inventory includes compatibility and future options. Full and partial targets here do not expand P24. See [P23](evidence/p23/README.md#platform-build-coverage) for historical build evidence.

- **Full target** describes the intended workflow.
- **Partial target** describes an intended workflow with a named platform limit.
- **Unavailable** marks a capability outside the current product scope on that platform.
- **N/A** marks an operation outside the client model.

| Capability | Windows | macOS | Linux | Android | Web |
|---|---|---|---|---|---|
| Workspace and language settings | Full target | Full target | Full target | Partial target, one pane at phone widths | Full target, server-owned sessions |
| Encrypted configuration sync | Full target, Git/WebDAV/SFTP/S3 | Full target, Git/WebDAV/SFTP/S3 | Full target, Git/WebDAV/SFTP/S3 | Partial target, remote transports over the network | Partial target, server-managed transport and passphrase |
| SSH | Full target | Full target | Full target | Full target | Full target via server |
| Telnet / Raw TCP | Full target | Full target | Full target | Partial target, subject to app network and lifecycle policy | Full target via server |
| Mosh | Partial target, UDP provider validation | Partial target, UDP provider validation | Partial target, UDP provider validation | Partial target, foreground and roaming validation | Partial target, UDP runs on server |
| Local shell / PTY | Full target | Full target | Full target | Partial target, app-sandboxed process only where available | N/A |
| WSL | Full target | N/A | N/A | N/A | N/A |
| Serial devices | Partial target, system device access | Partial target, system device access | Partial target, device permissions | Partial target, USB host and per-device permission | Unavailable |
| SFTP / SCP | Full target | Full target | Full target | Full target | Full target via server |
| FTP / FTPS, SMB, WebDAV, S3 | Full target | Full target | Full target | Full target | Full target via server |
| Local files | Full target | Full target | Full target | Scoped folder browsing and read-only text preview through the system picker | Partial target, browser-selected uploads and downloads |
| ZMODEM | Full target | Full target | Full target | Partial target, system-selected files | Partial target, browser-selected files and server transfer |
| Kitty Graphics | Partial target, inline media after renderer tests | Partial target, inline media after renderer tests | Partial target, inline media after renderer tests | Partial target, inline media after renderer tests | Partial target, subject to Web renderer |
| Sixel / iTerm2 inline images | Unavailable | Unavailable | Unavailable | Unavailable | Unavailable |
| RDP / VNC | Partial target, native provider and hosted fixture; device acceptance pending | Partial target, native provider and device acceptance pending | Partial target, native provider and device acceptance pending | Unavailable in this increment | Partial target, server-backed stream |
| SPICE | Blocked, provider and fixture gap | Blocked, provider and fixture gap | Blocked, provider and fixture gap | Unavailable | Unavailable |
| X11 forwarding | Partial target, external X server | Partial target, external X server | Partial target, accessible local display server | Unavailable | N/A |
| Database workbench | Full target | Full target | Full target | Partial target, compact results and editing | Full target via server |
| Docker / Podman | Full target, available runtime or remote endpoint | Full target, available runtime or remote endpoint | Full target, available runtime or remote endpoint | Partial target, remote endpoint | Full target via server |
| Kubernetes | Full target | Full target | Full target | Full target | Full target via server |
| Host monitoring | Full target | Full target | Full target | Partial target, app-visible local metrics and remote hosts | Partial target, remote and server-visible hosts |
| Packet capture | Partial target, privileged helper | Partial target, privileged helper | Partial target, privileged helper | Unavailable | Partial target, authorized server capture |
| Firewall management | Partial target, Windows adapter | Unavailable | Partial target, firewalld and UFW adapters | Unavailable | Partial target, supported server adapters |
| AI providers / Agent | Full target | Full target | Full target | Full target | Full target via server |
| MCP client and server | Full target | Full target | Full target | Partial target, app lifecycle bounds | Partial target, server-side transports |
| Secure sync and credential selection | Full target | Full target | Full target | Partial target, app-private storage | Partial target, server-managed credentials |
| Global shortcuts / tray | Full target | Full target | Partial target, desktop-environment support | N/A | Unavailable |
| Updates | Full target, signed installer | Full target, signed and notarized package | Partial target, distribution packaging | Partial target, store or system-managed package installation | Partial target, server image upgrade |

P18 introduces the first host-operations increment. Host monitoring and firewalld/UFW command adapters are implemented and tested on Linux; Windows has a CPU, physical memory and network overview in Activity, macOS and Android have no host sampler, and the Web client has no local host access. Packet capture remains a later increment with the documented privilege boundaries. [Host operations](OPERATIONS.md)

P20 introduces the first AI increment. Provider streaming, the tool policy, the agent loop, Skills, prompts and the MCP client and server are platform-neutral Rust and are hosted-tested on Linux, Windows and macOS. An Android deployment is bounded by app process lifetime, and a Web deployment terminates MCP in the server rather than the browser. The server entry, v1 contract and Web routes for conversations, runs, approvals and Skills are implemented; the native and Web views, and the host-side executors, are not yet implemented. [AI integration](AI.md)

P21 adds encrypted configuration sync. The Git, WebDAV, SFTP and S3 transports are portable Rust code and are exercised on hosted Linux; desktop builds compile them on Windows and macOS. SMB remains unavailable until issue #63 unblocks its dependency. Background image bytes stay on the local device; only the opaque asset identifier is synchronized. [Sync contract](SYNC.md)

## Automated evidence

| Proof | What passed | Product integration |
|---|---|---|
| Dependency review | Slint's GPLv3 option and Ghostty VT's MIT terms support evaluation builds. Preserve each release's locked source and notices. [P02 review](https://github.com/sagehou/termera/pull/28) | Select and review the shipped features and native packaging in the owning issues. |
| Slint | Window smoke on Windows x64, macOS ARM64 and Linux x64. Android ARM64 APK build and verification. [P04 evidence](https://github.com/sagehou/termera/blob/dev/p04-slint-native-proof/docs/evidence/m0/slint/README.md) | P10 covers the shell and keyboard workflows. P24G owns installed-app release checks. |
| Ghostty VT | Terminal protocol fixtures on hosted desktop targets, including Linux x64/ARM64 and macOS ARM64/Intel. Android ARM64 APK link and signature. Kitty Graphics inline RGB placements passed at the engine boundary. [P05 evidence](https://github.com/sagehou/termera/blob/dev/p05-ghostty-vt-proof/docs/evidence/m0/ghostty/README.md) | P12 integrates the renderer and owns Kitty composition. Keep Sixel and iTerm2 image actions disabled. |
| Remote desktop | Synthetic frame and input checks on hosted Windows x64, macOS ARM64 and Linux x64. Raw VNC frame and input readback against a loopback endpoint on Linux. P19 adds the VNC/RDP providers, SSH X11 forwarding and a blocked SPICE boundary. [P06 evidence](https://github.com/sagehou/termera/blob/dev/p06-remote-desktop-proof/docs/evidence/m0/remote-desktop/README.md) · [P19](REMOTE_DESKTOP.md) | RDP/VNC device and additional-server acceptance remains pending outside P24; SPICE awaits an approved provider and fixture. |

## Platform-specific principles

The [P04 native proof](evidence/m0/slint/README.md) records Slint window and rendering checks on Windows x64, macOS ARM64 and Linux x64, and APK packaging on Android ARM64. Runtime device evidence and production capability verification are tracked per platform.

P05 exercises the pinned Ghostty VT adapter with hosted Slint window checks and an Android ARM64 evaluation package. The evidence lists each tested architecture and its follow-up. [P05 platform results](evidence/m0/ghostty/README.md#platform-evidence)

P06 exercises remote desktop presentation with synthetic frames on desktop and a TigerVNC session on virtual Linux. P19 adds the UI-independent `termera-remote` providers: VNC (RFB `None`/`VncAuth`, Raw/CopyRect/ZRLE/TRLE, clipboard, resize, reconnect), RDP (TLS/NLA, pinned certificate, bitmap updates, clipboard, resize, reconnect), and SSH X11 forwarding. SPICE is a recorded blocked provider boundary rather than a claim. [Remote desktop](REMOTE_DESKTOP.md) · [P06 evidence](evidence/m0/remote-desktop/README.md) · [P19 / #12](https://github.com/sagehou/termera/issues/12) · [P23 / #20](https://github.com/sagehou/termera/issues/20)

P15 adds the rooted desktop adapter and SFTP v3 transfer support. Local no-overwrite rename uses the Linux and macOS filesystem APIs. Guarded original-file saves use the Linux, macOS and Windows filesystem APIs and the SFTP server's OpenSSH atomic rename extension. The SFTP adapter gates uploads on the server's OpenSSH hard-link extension. The Rust SCP adapter transfers individual files with a verified SSH profile and requires server-side hard links for new destinations. The read-only FTP provider supports explicit FTPS and `MLSD` listings. GitHub Actions verifies both TLS channels against ProFTPD on Linux. [File provider checks](FILES.md)

### Windows
- Support Windows x64 first; ARM64 is a target but must be validated for all native dependencies. No Windows ARM64 build or device result exists yet.
- WSL and Windows-specific credential, PTY, serial, firewall, and system integration use dedicated adapters.
- Do not assume every protocol dependency ships an ARM64 binary.

### macOS
- Retain Apple Silicon and Intel compatibility. The [evaluation builds](RELEASE.md#test-builds) include both architectures.
- Account for signing, notarization, Keychain, sandboxing, and system permission prompts.
- X11 forwarding may require an external X server and should be labeled accordingly.

### Linux
- Retain desktop compatibility on x64 and future ARM64 options. The proof builds run on `ubuntu-24.04-arm`; the shipping shell is not built for that target yet.
- Document X11/Wayland and GPU backend differences.
- Native libraries must be packaged or built reproducibly; do not assume distribution-independent ABI compatibility.

### Android
- The default debug APK connects direct SSH with one-attempt passwords and Ghostty VT. Physical keyboard, power, network handoff and scoped remote transfer acceptance remain open under #83.
- Treat Android as a mobile client, not a desktop with a smaller screen.
- Use scoped storage/Storage Access Framework and Android permission models.
- Define background session behavior, foreground service requirements, battery restrictions, keyboard/IME, USB serial permissions, and reconnect behavior.
- Features requiring desktop-only system access may be unavailable or partial.

### Web
- Browser local file access is user-mediated; it is not equivalent to native filesystem access.
- Local serial, local shell, local firewall, and device monitoring are not available by default.
- Remote operations run on the Termera server under authenticated user/tenant scope.
- WebSocket streams require backpressure, cancellation, reconnect, and tenant isolation.
- Remote desktop may require a separately designed browser rendering/streaming path.

## Rules for changing this matrix

- Record the test, platform and provider for each implementation claim.
- Reflect platform limitations in the client, documentation and feature parity matrix.
- Record device-dependent release checks in [P24 evidence](evidence/p24/README.md).
