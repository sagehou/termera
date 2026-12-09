# Platform capability matrix

Use this matrix to decide which actions the client should offer. Enable a capability once its provider reports availability for the current platform, host and permissions. Release claims require implementation evidence for each target.

These are intended workflows, not release claims. Which target actually builds, runs on hosted hardware, or has device evidence is recorded in [the P23 evidence](evidence/p23/README.md#platform-build-coverage); a capability stays a target until that evidence exists.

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

P18 introduces the first host-operations increment. Host monitoring and firewalld/UFW command adapters are implemented and tested on Linux; macOS, Windows, and Android return `unsupported` until their native adapters land, and the Web client has no local host access. Packet capture remains a later increment with the documented privilege boundaries. [Host operations](OPERATIONS.md)

P20 introduces the first AI increment. Provider streaming, the tool policy, the agent loop, Skills, prompts and the MCP client and server are platform-neutral Rust and are hosted-tested on Linux, Windows and macOS. An Android deployment is bounded by app process lifetime, and a Web deployment terminates MCP in the server rather than the browser. The server entry, v1 contract and Web routes for conversations, runs, approvals and Skills are implemented; the native and Web views, and the host-side executors, are not yet implemented. [AI integration](AI.md)

P21 adds encrypted configuration sync. The Git, WebDAV, SFTP and S3 transports are portable Rust code and are exercised on hosted Linux; desktop builds compile them on Windows and macOS. SMB remains unavailable until issue #63 unblocks its dependency. Background image bytes stay on the local device; only the opaque asset identifier is synchronized. [Sync contract](SYNC.md)

## Automated evidence

| Proof | What passed | Product integration |
|---|---|---|
| Dependency review | Slint's GPLv3 option and Ghostty VT's MIT terms support evaluation builds. Preserve each release's locked source and notices. [P02 review](https://github.com/sagehou/termera/pull/28) | Select and review the shipped features and native packaging in the owning issues. |
| Slint | Window smoke on Windows x64, macOS ARM64 and Linux x64. Android ARM64 APK build and verification. [P04 evidence](https://github.com/sagehou/termera/blob/dev/p04-slint-native-proof/docs/evidence/m0/slint/README.md) | P10 covers the shell and keyboard workflows. P23 tracks installed-app release checks. |
| Ghostty VT | Terminal protocol fixtures on hosted desktop targets, including Linux x64/ARM64 and macOS ARM64/Intel. Android ARM64 APK link and signature. Kitty Graphics inline RGB placements passed at the engine boundary. [P05 evidence](https://github.com/sagehou/termera/blob/dev/p05-ghostty-vt-proof/docs/evidence/m0/ghostty/README.md) | P12 integrates the renderer and owns Kitty composition. Keep Sixel and iTerm2 image actions disabled. |
| Remote desktop | Synthetic frame and input checks on hosted Windows x64, macOS ARM64 and Linux x64. Raw VNC frame and input readback against a loopback endpoint on Linux. P19 adds the VNC/RDP providers, SSH X11 forwarding and a blocked SPICE boundary. [P06 evidence](https://github.com/sagehou/termera/blob/dev/p06-remote-desktop-proof/docs/evidence/m0/remote-desktop/README.md) · [P19](REMOTE_DESKTOP.md) | RDP/VNC device and additional-server acceptance remains P23; SPICE awaits an approved provider and fixture. |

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
- Support Apple Silicon first; Intel support is a compatibility target. The proof builds run on Apple Silicon, while the shipping shell is tested on the Intel runner and only cross-checked for Apple Silicon.
- Account for signing, notarization, Keychain, sandboxing, and system permission prompts.
- X11 forwarding may require an external X server and should be labeled accordingly.

### Linux
- Support common x64 desktop environments first; ARM64 is a target. The proof builds run on `ubuntu-24.04-arm`; the shipping shell is not built for that target yet.
- Document X11/Wayland and GPU backend differences.
- Native libraries must be packaged or built reproducibly; do not assume distribution-independent ABI compatibility.

### Android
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
- Track device-dependent release checks in [P23](https://github.com/sagehou/termera/issues/20).
