# Encrypted configuration sync

P21 adds UI-independent sync over Git, WebDAV, SFTP and S3. SMB remains unavailable until the upstream dependency tracked by [#63](https://github.com/sagehou/termera/issues/63) is released. The sync service lives in `termera-sync`; the versioned configuration archive belongs to `termera-storage`. [P21 / #18](https://github.com/sagehou/termera/issues/18)

## Revision model

Remote storage is an append-only set of named revision files:

```text
termera-sync-<16 hex revision>-<16 hex device>.json
```

A revision is a small `TSYN` container: a JSON header with the revision number, device, parents and creation time, followed by an authenticated age envelope of a version 2 configuration archive. The header is bounded to 4 KiB, a revision to 4 MiB plus envelope overhead, at most eight parents are recorded, and a listing is capped at 4,096 revisions. The file name must match the header, and every listed name must have the canonical shape; unrelated files are ignored.

Revisions are never overwritten. A new revision is created with `If-None-Match: *` on WebDAV and S3, a create-only staged hard-link publication on SFTP, and a create-only file plus commit and push on Git. If a create races with an existing revision, the service reads the existing payload and accepts it only when the decrypted archive is identical; otherwise it advances to the next number.

## Encryption and privacy

- The passphrase and archive encryption reuse the age scrypt format from the credential vault (`termera-security`). The work factor is 17 in the supplied implementation.
- The configuration archive is encrypted before any transport call. Remote storage never sees plaintext profiles, workspace names, locale, settings or the keybinding map.
- Revision names and header fields expose only a revision number, a random per-installation device id and timestamps.
- The passphrase stays in memory; it is never written to the journal, logs or audit entries.
- Transports never put credentials on a command line. Git uses the checkout's normal credential configuration with interactive prompts disabled, and server-side checks are left to the repository provider.
- The sync audit log records the action, revision name, conflict count and stable error code. It never stores archive contents or credentials.

## Merge and conflicts

The local configuration is exported as a version 2 archive. The last committed archive is kept in the encrypted journal and used as the merge base.

- Connections merge by profile ID; workspaces by name; locale as one value.
- Settings merge recursively by object key. The keybinding map merges per command; arrays such as a terminal palette are atomic.
- When both sides changed the same value, the local value wins and the conflict is reported by section and key. The remote revision stays in transport history, so the other value is not silently destroyed. A conflict list is part of the outcome and the audit entry.
- A remote-only change is adopted locally. A local-only change is published as a new revision. Equal archives are unchanged.
- A missing or discarded base triggers a conservative three-way merge: identical local and remote archives are adopted, and different values produce reported conflicts rather than a silent overwrite.
- Credential references are not part of an archive, so a merged archive never introduces or removes secrets.

## Interrupted sync

The encrypted journal records the last committed base and any pending merge:

1. **Downloaded/merged** — the merged archive exists but the local configuration has not been replaced.
2. **Applied** — the local configuration matches the pending merge.
3. **Uploaded** — the transport confirmed the revision.
4. **Committed** — the base and pending state are replaced by the published revision.

Before a local replacement the service writes the pending merge and `applied: false`; after the replacement it sets `applied: true`; before upload it keeps the pending revision; after a transport acknowledgement it records the uploaded id and commits. On restart the service resumes the pending merge when the remote tip is the expected parent or the uploaded revision. If the remote advanced independently, it discards the stale pending merge, re-reads the tip and merges again. A repeated upload is idempotent because the revision name and decrypted bytes are compared. A wrong journal passphrase is reported as an authentication failure; a missing or corrupt journal falls back to conservative conflict detection.

Journal files are written through a temporary sibling and an atomic rename. The index names the revision, base size, pending stage and file sizes; plaintext archives are never written. The journal directory is created owner-only on Unix.

## Transports

| Transport | Publication | Transport checks |
|---|---|---|
| Git | Write the revision in a dedicated checkout, commit with `--no-verify`, push `HEAD:<branch>`; on a rejected push, rebase on the remote branch and retry once | `git` must be installed; the checkout and remote are application configuration; prompts disabled; bounded output and deadline; cancellation kills the child |
| WebDAV | Provider stages a hidden sibling and publishes with `MOVE`, create-only | HTTPS required when credentials are supplied; strong conditional replacement is not needed because revisions are immutable |
| SFTP | Provider writes a permission-restricted staging file and publishes through the OpenSSH hard-link extension | Verified host key and authenticated profile; create-only destination |
| S3 | Provider sends a conditional `PUT` with `If-None-Match: *` | Endpoint, region and prefix validated; TLS root verification; conditional PUT verification required |
| SMB | Not implemented | Blocked by the released-crypto dependency in #63; reported as unavailable |

Every transport receives the request owner, deadline and cancellation check. Local reads are bounded before allocation, directory scans stop at the listing cap, and all transports return stable domain errors. The Git adapter assumes a checkout owned by Termera; it does not expose a way to pass a token in process arguments.

`transport_support()` reports Git, WebDAV, SFTP and S3 as available and SMB as unavailable with the #63 reason. The native and Web sync views are presentation work for a later increment.

## Import and export

The manual import/export path uses the same version 2 archive as sync but does not require a journal or transport:

- Export includes profiles, workspace order, locale and settings; it never includes credential references or secret bytes.
- The same bytes can be wrapped in an age envelope before being moved.
- Import is atomic and rejects duplicate profile IDs, workspace names, an incompatible locale or different destination settings.
- Version 1 archives remain importable; absent settings leave the destination document unchanged.

## Bounds and recovery

| Limit | Value |
|---|---:|
| Configuration archive | 4 MiB |
| Revision header | 4 KiB |
| Revision file | 4 MiB + 16 KiB |
| Revision parents | 8 |
| Listed revisions | 4,096 |
| Retained sync audit entries | 128 |
| Journal index | 8 KiB |
| Maximum named revision number | 2^62 |

Remote history retention is intentionally append-only in this increment. Pruning old revisions remains an operator or later service concern; deletion cannot be inferred from the current interface. A lost or truncated remote history is treated as a first sync and resolved conservatively.

## Verification

```sh
cargo test --locked -p termera-sync
cargo test --locked -p termera-sync --test engine git_transport_commits_and_reads_revisions
cargo test --locked -p termera-storage --test configuration
cargo test --locked -p termera-test-fixtures --test sync -- --ignored
cargo test --locked -p termera-test-fixtures --test ssh interoperates_with_openssh_sftp_server -- --ignored
```

The contract suite covers revision naming and bounds, encrypted container round trips, manifest handling, three-way merges, reported conflicts, interrupted-apply and interrupted-upload resume, duplicate upload idempotence, wrong-passphrase handling, transport capability reporting, and a real local Git repository. The hosted WebDAV, MinIO and OpenSSH jobs exercise the revision transport against real servers. [Hosted evidence](evidence/p21/README.md) · [Settings contract](SETTINGS.md) · [Persistence](PERSISTENCE.md)
