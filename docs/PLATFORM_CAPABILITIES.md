# Platform capability matrix

This is the initial capability-planning matrix. It records intended support, not verified support. A feature may only be advertised as supported after the relevant implementation and platform tests pass.

Legend:
- **Target** — intended full support; still requires proof and implementation.
- **Partial** — expected limitations or platform-specific integration.
- **TBD** — must be decided by the corresponding technical/product issue.
- **N/A** — not applicable to that client model.

| Capability | Windows | macOS | Linux | Android | Web |
|---|---|---|---|---|---|
| SSH client | Target | Target | Target | Target | Target via server |
| Telnet / Raw TCP | Target | Target | Target | Partial | Target via server |
| Mosh | TBD | TBD | TBD | TBD | TBD |
| Local shell / PTY | Target | Target | Target | Partial; Termux-like shell not assumed | N/A |
| WSL integration | Target | N/A | N/A | N/A | N/A |
| Serial devices | Target | Target | Target | TBD; USB host/permission constraints | N/A |
| SFTP / SCP | Target | Target | Target | Target | Target via server |
| FTP / FTPS | Target | Target | Target | Target | Target via server |
| SMB / WebDAV / S3 | Target | Target | Target | Target | Target via server |
| Local file access | Target | Target | Target | Scoped storage / SAF | Browser-mediated only |
| ZMODEM | Target | Target | Target | TBD | TBD |
| RDP | TBD | TBD | TBD | TBD | Target via server or isolated stream |
| VNC | TBD | TBD | TBD | TBD | Target via server or isolated stream |
| SPICE | TBD | TBD | TBD | TBD | TBD |
| X11 forwarding | Target with X server | Partial; external X server | Target with display server | TBD | N/A |
| Database clients | Target | Target | Target | Partial; responsive UI constraints | Target via server |
| Docker / Podman | Target | Target | Target | N/A | Target via server |
| Kubernetes | Target | Target | Target | Target | Target via server |
| Host monitoring | Target | Target | Target | Device-local subset | Server hosts only |
| Packet capture | Permission-dependent | Permission-dependent | Permission-dependent | Restricted / TBD | Server-side only |
| Firewall management | Windows-specific adapter TBD | N/A or platform adapter | firewalld/UFW | N/A | Server-side only |
| AI providers / Agent | Target | Target | Target | Target | Target via server |
| MCP client/server | Target | Target | Target | Target | Server-side and browser policy dependent |
| Secure sync | Target | Target | Target | Target | Server-mediated |
| Global shortcuts / tray | Target | Target | Desktop-environment dependent | N/A | Browser permission/shortcut limits |
| Auto update | Target | Target | Distribution-dependent | Store/sideload model TBD | Server image upgrade |

## Platform-specific principles

The [P04 native proof](evidence/m0/slint/README.md) records Slint window and rendering checks on Windows x64, macOS ARM64 and Linux x64, and APK packaging on Android ARM64. Runtime device evidence and production capability verification are tracked per platform.

P05 exercises the pinned Ghostty VT adapter with hosted Slint window checks and an Android ARM64 evaluation package. The evidence lists each tested architecture and its follow-up. [P05 platform results](evidence/m0/ghostty/README.md#platform-evidence)

P15 adds the rooted desktop adapter and SFTP v3 transfer support. Local no-overwrite rename uses the Linux and macOS filesystem APIs. Guarded original-file saves use the Linux, macOS and Windows filesystem APIs and the SFTP server's OpenSSH atomic rename extension. The SFTP adapter gates uploads on the server's OpenSSH hard-link extension. [File provider checks](FILES.md)

### Windows
- Support Windows x64 first; ARM64 is a target but must be validated for all native dependencies.
- WSL and Windows-specific credential, PTY, serial, firewall, and system integration use dedicated adapters.
- Do not assume every protocol dependency ships an ARM64 binary.

### macOS
- Support Apple Silicon first; Intel support is a compatibility target.
- Account for signing, notarization, Keychain, sandboxing, and system permission prompts.
- X11 forwarding may require an external X server and should be labeled accordingly.

### Linux
- Support common x64 desktop environments first; ARM64 is a target.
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

- Update this document when #2, #3, #4, #22, or #25 provides new evidence.
- Replace Target/TBD with Full, Partial, or Not supported only after evidence exists.
- A platform limitation must be reflected in the UI, documentation, and feature parity matrix.
- Do not silently hide a failed capability or claim cross-platform parity based only on successful compilation.
