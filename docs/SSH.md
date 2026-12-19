# SSH provider

`termera_protocols::ssh::SshProvider` uses the shared session runtime and credential store. An application can install `provider.connector(...)` in `SessionManager` to open SSH terminals from saved profiles. The options resolver uses the owner and profile to supply the authentication mode and ordered jump hosts. The shell requests an `xterm-256color` PTY at 80×24. Terminal rendering and resize integration belong to P12. [P11 / #9](https://github.com/sagehou/termera/issues/9)

## Host trust and authentication

- Before connecting, set the SHA-256 fingerprint supplied by the server operator through a trusted channel. `inspect_host_key` reads the key offered by a direct endpoint without authenticating or changing trust. Compare it with the operator's value independently, then use `parse_fingerprint` and `HostKeyStore::set_trusted_host_key` to save the verified value. Trust belongs to the requesting tenant and user and the exact host and port. One fingerprint per endpoint is supported. Rotation and removal compare the previous fingerprint so a stale request cannot overwrite newer trust.
- Missing trust returns `ssh_host_unknown`. A mismatched key returns `ssh_host_key_changed` before the client authenticates. Every jump and the destination must have a saved fingerprint. Routes accept up to four jumps. Each hop opens the next `direct-tcpip` channel after authenticating.
- Passwords, private keys and optional key passphrases are read by reference from the P09 vault. Keyboard-interactive uses an owner-scoped responder. The application supplies explicit answers to remote prompts. Authentication does not fall back to another method. RSA signatures require SHA-2, and OpenSSH host certificates are outside the current trust model.
- Agent authentication selects one key by fingerprint and binds the local agent session to the verified server key. Unix uses an explicit socket or `SSH_AUTH_SOCK`. Windows uses an OpenSSH agent named pipe. The client declines server-initiated agent forwarding.

## Forwarding and shutdown

A dedicated authenticated connection owns each tunnel. Local forwarding and SOCKS5 CONNECT listen on IPv4 loopback. Remote forwarding requests an IPv4 loopback listener on the server and connects only to the configured local socket address. On OpenSSH servers, `GatewayPorts no` preserves the loopback binding. The caller controls who can access its host's loopback interface. An unsolicited inbound channel cannot open another destination.

Connection establishment and authentication share a ten-second budget. Channel setup, tunnel setup, connection attempts within a tunnel and individual relay writes have a five-second budget. Idle operations remain cancellable. SSH keepalives detect an unresponsive peer. Each tunnel admits up to 16 running connections. `Tunnel::close` releases listeners and active flows and requests remote listener cancellation. Dropping the tunnel or cancelling its token also stops its worker. Dropping an SSH route closes its transport, including during authentication.

When SSH loses its transport, the runtime attempts resume. The provider declines because SSH does not resume a dropped PTY channel. A fresh connection uses a new session ID with an empty input queue. `open_sftp` opens the authenticated subsystem channel used by the desktop file workspace and SFTP provider. [File operations](FILES.md#sftp-browsing-transfers-and-changes)

## Implementation and checks

Russh 0.65.4 targets Tokio, supports Windows, macOS, Linux and Android and is licensed Apache-2.0. Termera enables ring and RSA and disables default features. The upstream release was published 2026-11-21 and requires Rust 1.89. The locked-dependency review found a maintenance advisory for `chrono` in a WebAssembly-only dependency path. The native graph does not enable that path. [Russh 0.65.4](https://crates.io/crates/russh/0.65.4) · [Ring license](https://github.com/briansmith/ring/blob/main/LICENSE) · [RustSec maintenance advisory](https://rustsec.org/advisories/RUSTSEC-2026-0543.html)

```sh
cargo test --locked -p termera-test-fixtures --test ssh
cargo test --locked -p termera-storage
```

The integration tests use disposable loopback SSH servers. They cover authentication, host-key rejection and rotation, one-hop proxying, local and remote forwarding, SOCKS5, the SFTP channel, credential-safe diagnostics, cancellation, timeouts and recovery with a fresh session after network loss. Linux runs the selected-key test with a temporary OpenSSH agent. CI also exercises desktop workspace builds and Android ARM64 compilation.

## Windows terminal login

The [native shell](NATIVE_SHELL.md) inspects the host key before requesting authentication. First contact requires explicit fingerprint confirmation. A changed pin blocks authentication. Files and terminals share owner-scoped trust. A typed secret belongs to one connector and one profile snapshot. Its temporary reference never replaces the saved SQLite credential. Changing the saved target drops its credential reference. Supply a fresh secret for a different account. Cancelling a prompt discards the attempt. Reconnect requires a fresh login.

## Android password prompt

The terminal APK probes the SSH endpoint before enabling login. Verify the full SHA256 fingerprint with the operator. The prompt binds the offered key and first-use decision to an immutable profile snapshot. A replacement prompt cancels the previous probe. A changed pin stops login before sending credentials. The password connector rechecks first-use keys and saves only the approved fingerprint. It consumes the password once and declines automatic resume. A new attempt requires fresh input. Terminal history limits are sampled when the SSH transport starts.

## Reviewing saved host keys

The [native Settings page](SETTINGS.md#clients) lists at most 1,024 endpoints for the current owner. Forgetting a key compares the reviewed SHA256 fingerprint with the current value in the write transaction. A pending terminal login that saw a saved key cannot restore it after removal. The desktop provider also checks the exact reviewed key on new SSH channels requiring a fresh connection. Existing authenticated transports are independent of the trust list. End them separately in Activity or disconnect Files when revoking access.
