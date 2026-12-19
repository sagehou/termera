# Persistence and credentials

`SqliteStore` implements the shared `Store` for connections and locale preferences. It also saves named workspaces as ordered profile references and records the latest open time per profile. Callers supply the tenant and user through `RequestContext`. Restore starts from saved profiles. Live pane state belongs to the client and session runtime. [P09 / #8](https://github.com/sagehou/termera/issues/8)

## SQLite

- Open and migrate during application startup on a blocking worker. The store uses the application's Tokio handle for subsequent calls. Each database admits eight pending calls and serializes transactions on its connection.
- Schema 1 creates the profile, preference, workspace and recent-connection tables. Schema 2 adds trusted SSH fingerprints scoped by owner, hostname and port. Schema 3 adds the owner-scoped settings document. Schema 4 adds local terminal font and history preferences per owner. Schema 5 adds cursor shape and blink, retaining the steady underline on existing profiles. Schema 6 stores two local transfer choices per owner without storing paths, document grants, endpoints or jobs. Back up the database before launching a schema 6 candidate. Earlier clients reject the upgraded database. Migrations run in one transaction with the application and schema identifiers. A failed statement rolls back the migration. Unknown versions and foreign databases return an error. Back up the database before applying a future migration. Restore that backup to return to an earlier schema.
- Reads use a consistent snapshot. Writes wait for at most 100 ms on SQLite lock contention, limited by the request deadline. A deadline or a dropped request observed before commit rolls back the transaction. A caller that loses the response during commit can read the latest state before retrying.
- Each owner can store 512 profiles with up to 4 KiB of metadata per profile, 64 workspaces with up to 64 profiles each, 256 recent connections, and one settings document of up to 64 KiB. History contains profile IDs and timestamps. A profile's credential column is an opaque reference. The secure store owns the credential bytes. [Settings contract](SETTINGS.md)

## Secure stores

| Platform | Credential adapter |
|---|---|
| Windows | Credential Manager |
| macOS | Login Keychain |
| Linux | Secret Service over the system D-Bus library with an encrypted session and a five-second bus connection limit |
| Android or headless service | Passphrase-encrypted vault selected by the application |

Desktop builds include the platform adapter. The caller can choose the passphrase vault if the platform service is unavailable. Platform access and unlock requirements come from the installed credential service. Run credential operations on application-owned blocking workers. Credentials are addressed by tenant, user and reference.

The encrypted vault lives in an application-private directory. It verifies a passphrase against an encrypted marker and writes each entry through an atomic file replacement. The authenticated entry includes its owner and reference. The age envelope uses scrypt at work factor 17. The process serializes scrypt operations, limits each credential to 128 KiB and clears Termera-owned plaintext buffers on drop. Back up the entire vault directory, including its marker, and keep the passphrase independently. Recovery requires the original passphrase or re-entering credentials into a new vault. Existing records remain available for retry when an unlock fails. Platform stores follow the OS account's recovery and backup policy. [Age specification](https://c2sp.org/age)

## Configuration archives

Version 2 is a JSON archive of profile metadata, workspace profile order, the optional locale override and the optional settings document. Version 1 remains readable and contains the first three fields only. The maximum decoded size is 4 MiB; the settings document inside it is limited to 64 KiB. The same archive can be wrapped in an authenticated age envelope. Imported profiles require credential selection in the destination vault. History belongs to the source installation.

An import runs in one transaction under the destination owner. An existing profile ID, duplicate workspace name, incompatible locale override, different destination settings, unsupported version or malformed field aborts the transaction. The imported IDs remain stable. Workspaces resolve references within the destination owner. A missing locale override or settings object leaves the destination value in effect. Version 1 archives therefore keep the destination settings unchanged.

`merge_configuration` merges a base, local and remote archive for sync: profiles by ID, workspaces by name, locale as one value and settings recursively. `replace_configuration` applies an already merged archive atomically, removes stale profiles and workspaces, preserves credential references for retained profile IDs, and does not take secret material from the archive. [Sync contract](SYNC.md)

### External configuration mapping

- OpenSSH imports should preview explicit `Host` aliases and their supported `HostName`, `Port` and `User` fields. Report wildcard blocks, `Include`, `Match`, command substitutions and proxy directives as unsupported until the relevant provider can represent them. Import creates metadata. The user explicitly chooses any identity files or credentials through the secure store.
- For PuTTY and the reference application, use a documented user export or format with independently testable field mappings. Preview unsupported fields and profile conflicts before applying changes. Preserve the source configuration and use the same atomic Termera import when the user accepts the preview.

## Dependencies and verification

`rusqlite` 0.43.0 uses the public-domain SQLite 3.54.1 bundled by `libsqlite3-sys` 0.40.0. Android builds use the r29 NDK C compiler. Linux links the distribution's libdbus so the OS supplies its security updates. The Windows, macOS and Linux keyring adapters use the platform APIs. [SQLite license](https://www.sqlite.org/copyright.html) · [P02 review](https://github.com/sagehou/termera/pull/28)

`age` 0.13.0 supplies the authenticated archive and vault format with its default features disabled. Its `basic-toml` dependency is flagged as unmaintained. It runs during compilation in the translation proc macros and reads package metadata. [age](https://crates.io/crates/age/0.13.0) · [RustSec advisory](https://rustsec.org/advisories/RUSTSEC-2026-0374.html)

Run `cargo test --workspace --locked`. Tests cover migration rollback and the schema 3 upgrade, reopening, owner isolation, cancellation before admission, conflict rollback, settings persistence, version 1 and 2 archive compatibility, deterministic merges, credential-preserving replacement, encrypted archive round trips, vault key verification and credential binding. The shared application opens an in-memory test session using a profile read from the SQLite adapter. The hosted checks exercise the desktop builds and compile the Android target.
