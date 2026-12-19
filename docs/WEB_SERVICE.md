# Web service

Termera Web serves the Svelte workspace and its versioned API from one origin. It reuses the shared Rust application, session manager, SQLite store and SSH provider. [P14 / #11](https://github.com/sagehou/termera/issues/11) · [API v1 and streaming contract](evidence/m0/web/README.md#api-v1)

## Production boundary

The [P24 audit](evidence/p24/README.md) separates the current service from the independent workstation target. P24C owns browser profiles, permissions, VT and files. P24E and F own data, infrastructure and AI views. Assistant routes alone do not expose tools to browser users.

For P24H rehearse a stopped backup of state and principals with the original passphrase held separately in protected storage. Restore to an empty host using the recorded image digest and account IDs. Check permissions, health, HTTPS and WebSocket upgrades, profile ownership, an authorized new login and cross-tenant denial before cutover. A stream can reattach only while its session remains alive. Record restart, rollback and recovery times in [P24 evidence](evidence/p24/README.md).

## Provision an installation

Each account starts with operator-approved SSH destinations. In Connections, create a personal profile by choosing a destination and entering a name. Editing can change the name or select another approved account. Deleting the personal profile leaves the original and its vault entry intact. Operators provision or rotate secrets offline. A mismatched fingerprint blocks connection. [Feature matrix](FEATURE_PARITY.md)

The service uses xterm.js for VT rendering, keyboard input, IME, selection and paste. Fit reports geometry to the SSH PTY. The interactive view retains up to 1,500 scrollback lines and rejects OSC 52 clipboard requests. Search uses bounded text history. A disconnected tab can reconnect during the server grace period. After a reload authenticate again and choose Reattach. Detached output can be lost. Input is never replayed. Only instance and profile identifiers are saved per account in session storage. With this metadata available, a different service instance marks the previous sessions ended. Open a new terminal explicitly.

Files opens [SFTP](FILES.md#docker-web-sftp) on the selected account. The SSH server enforces remote filesystem permissions. For independent user data, give users distinct restricted remote accounts. Browser permissions cannot isolate two shells sharing the same Unix account.

Use a private data directory with mode `0700`. The service creates `termera.sqlite3` and an encrypted `vault/` there. A volume lock excludes concurrent servers and provisioning commands. Supply the vault passphrase through a read-only file from the deployment's secret manager and keep it available for recovery. The application holds it in memory while the vault is unlocked.

For each account, generate a random 32-byte token, encode it as 64 hexadecimal characters, and supply the SHA-256 of that text in the principals file. Use distinct digests and canonical, nonzero 32-character hexadecimal tenant and user IDs. Deliver the original token to its account holder through a secure channel. The file accepts 1–128 accounts. Change or remove a digest and restart to revoke the old credential and its sessions.

The optional principal fields `admin` (default false) and `expires_at` (Unix seconds, omitted for no expiry) control administration and token lifetime. Settings lets an administrator change grants for existing non-administrators in the same tenant. The default `manage` permits personal profile changes. The `use` grant allows terminals and file changes but prevents profile edits. Choose `disabled` to revoke access, terminate leases and cancel transfers. Expiry also terminates access. Account creation and administrator changes stay in the principals file. Include the access JSON files in backups. Restore them before starting the server to preserve restrictions.

| Environment | Purpose |
|---|---|
| `TERMERA_WEB_PRINCIPALS_FILE` | Read-only JSON array of objects containing `tenant_id`, `user_id` and `token_sha256` |
| `TERMERA_WEB_DATA_DIR` | Private state directory. The Docker service target uses `/var/lib/termera`. |
| `TERMERA_WEB_VAULT_PASSPHRASE_FILE` | Read-only vault passphrase with at least 12 characters and at most 1024 bytes |
| `TERMERA_WEB_BIND` | Socket address. The executable defaults to `127.0.0.1:8080`. |
| `TERMERA_WEB_ORIGIN` | Exact public browser origin, including the port when it is nondefault. A non-loopback listener requires an HTTPS origin. |
| `TERMERA_WEB_BUNDLE` | Svelte output directory. The image sets `/opt/termera/web`. |

With the service stopped, pass a profile manifest and pipe the SSH password bytes from the deployment's secret manager into the provisioning command.

```sh
termera-web provision-ssh /path/to/ssh-profile.json
```

The manifest takes `tenant_id`, `user_id`, `id`, `name`, `host`, `port`, `username` and `fingerprint`. The ID has the same representation as the tenant and user IDs. Supply the host's verified OpenSSH `SHA256:…` fingerprint for that exact endpoint. Provisioning accepts a new profile ID and rejects a conflicting endpoint fingerprint. The secret is read to EOF as UTF-8. The SQLite profile only contains a credential reference. Keep target hosts and credentials under deployment operator control. [SSH trust model](SSH.md) · [Encrypted persistence](PERSISTENCE.md)

## Workspace controls

To enable the AI dock, set TERMERA_AI_PROVIDER to openai or anthropic, TERMERA_AI_ENDPOINT to a trusted HTTPS base URL, TERMERA_AI_MODELS to the allowed comma-separated model IDs and TERMERA_AI_CREDENTIAL_FILE to a read-only secret mount. A single TERMERA_AI_MODEL remains supported in place of the list. Each conversation can select its own model. A change takes effect on the next explicit Send. The provider receives that conversation’s prior messages. See [Web SSH chat](AI.md#web-ssh-chat).

The wide desktop workspace has a searchable host list and a shared Files, Transfers and AI panel. Search authorized names, accounts, hosts or ports. Each host action opens a new SSH instance. A chat's target button returns to its bound terminal without sending input or changing the binding. A completed response with exactly one single-line shell block can be inserted into that terminal's empty input for review. Select the bound session first. The control only changes the editable draft. It never submits a command, runs a tool or reads terminal output. The user still controls submission. Drag the separator, use Left/Right in 16 px steps, or use Home/End for 292/510 px. Double-click restores 356 px. Narrow touch layouts keep the single-surface switcher.

Preview a terminal palette, cursor shape and font size in Settings. Changes apply across this browser profile to open and new terminal views. They do not change the SSH account or the interface theme.

Filter or sort the current remote directory without another SSH request. Host and file lists mount at most 32 entries per page in the sidebar and dock. After a duplicate upload, **Keep both** submits the same file to a different name in the original folder on that profile. Publication remains create-only, including when another writer takes the proposed name. The operator can cancel the pending choice. This does not add overwrite permission.

## Run behind a TLS proxy

```sh
docker build --file proofs/web/Dockerfile --target service --tag termera-web .
docker create --name termera-web --read-only --cap-drop ALL \
  --security-opt no-new-privileges \
  --publish 127.0.0.1:8080:8080 \
  --env TERMERA_WEB_ORIGIN=https://termera.example \
  --env TERMERA_WEB_PRINCIPALS_FILE=/run/termera/principals.json \
  --env TERMERA_WEB_VAULT_PASSPHRASE_FILE=/run/termera/vault-passphrase \
  --mount type=bind,source=/srv/termera/state,target=/var/lib/termera \
  --mount type=bind,source=/srv/termera/identity,target=/run/termera,readonly \
  termera-web
docker start termera-web
```

The image runs as UID and GID 65532. Make the state directory writable and the identity mount readable by that account. Run an ephemeral container with the same mounts and `--interactive` for `provision-ssh`. Mount the profile manifest read-only and pass its path after the command. Use the runtime's deployment-managed secret input for the password. Stop the main container before provisioning.

Terminate TLS in the reverse proxy and route the HTTPS site to the loopback-published listener. Forward the exact browser Origin and both WebSocket upgrade and subprotocol headers. Give upgraded connections an idle timeout above the server's 15-second heartbeat. Allow 5 MiB requests and at least 60 seconds for file operations. Disable request buffering to propagate cancellation. Apply a request rate limit to login and session opening at the proxy. Keep the proxy's request and response body logging disabled, and exclude `Authorization` and `Sec-WebSocket-Protocol` from logs. The application accepts HTTP only when both the listener and public browser origin are loopback, for local development.

The service allows one stream per session, eight live sessions per principal and 32 per process. Each WebSocket uses the documented frame, queue and reconnect bounds. Session ownership is derived from the authenticated credential on each HTTP request and upgrade. The WebSocket subprotocol response selects `termera.v1`. Browser tokens stay in memory and the Web responses use `Cache-Control: no-store`.

The container health check calls `GET /healthz`. Use SIGTERM and allow a 12-second stop window for active streams and owned sessions to shut down. Stop the service before backing up the entire state directory and save the principals file independently. Restore the directory as a unit with the original vault passphrase and original account IDs. Rotate tokens by updating the principals file and restarting.

## Audit and verification

The Linux harness needs Nginx, OpenSSL and OpenSSH sftp-server. It creates a temporary certificate for loopback HTTPS and WSS. Only the deployment test browser accepts the self-signed certificate. Run on a disposable, isolated host.

The browser uses the official MIT packages `@xterm/xterm` 6.0.0 and `@xterm/addon-fit` 0.11.0. The first handles VT parsing and rendering, the second measures browser cells. Neither runs in Rust or the native client. The bundle includes both license texts under `/assets/terminal-licenses.txt`. Review upstream releases, lockfile integrity, browser compatibility and security advisories on upgrades. The dynamic renderer requires inline style elements. Script sources remain restricted to the same origin.

The service emits JSON audit records to stderr for authentication, session admission, attachments, detachment, explicit close and reclamation. An event contains an instance-scoped identifier, timestamp, known tenant and user, known session ID and outcome. Failed ownership checks record the authenticated owner without recording the unverified session ID. Collect the stream in the deployment's audit sink. Terminal content, passwords, vault passphrases and bearer tokens stay outside these records.

```sh
cargo build --locked -p termera-server --features web-service --bin termera-web
cargo build --locked -p termera-test-fixtures --example web-ssh-fixture
npm --prefix proofs/i18n-web ci --ignore-scripts
npm --prefix proofs/i18n-web exec -- playwright install --only-shell chromium
npm --prefix proofs/i18n-web run build
python3 -B proofs/web/check-service.py --binary target/debug/termera-web \
  --fixture target/debug/examples/web-ssh-fixture
```

On 2026-12-03, the Linux deployment test provisioned a real loopback SSH connection, denied access to two other principals, reattached to the same session, restarted the service with the same data directory, and checked audit redaction. GitHub Actions runs these checks against the service image. Serve the corresponding source and third-party notices with any distributed build. The workspace footer links directly to the project's full GPLv3 license. [License strategy](LICENSE_STRATEGY.md)

## Evaluation image

For changes under the Web client, server or deployment directories, the Web service workflow on main saves the tested image in the seven-day `test-build-web-container` artifact. Download it from the successful run and extract the Actions ZIP. Check `sha256sum -c *.sha256`, unpack the tar.gz, then run `docker load -i termera-web-service.tar` from the unpacked directory. Substitute the loaded `termera-test-web` tag for the build in the deployment example. The archive includes source, legal files and a sanitized acceptance summary. This unsigned evaluation image has no registry publication or production support.
