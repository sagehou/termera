# Release procedure

**No production release has been made.** P24 [#79](https://github.com/sagehou/termera/issues/79) carries forward the [P23 evidence](evidence/p23/README.md). Use [P24G](QUALITY.md#release-gate) for target acceptance and P24H [#87](https://github.com/sagehou/termera/issues/87) for distribution under the [license strategy](LICENSE_STRATEGY.md).

## Scope of a release

| Artifact | Target | Required inputs |
|---|---|---|
| Signed installer and executables | Windows x64 | Locked release build with live SSH, local PTY, Ghostty and all P0 workspaces enabled. Evaluation packages still need installer and signing checks. |
| Release APK | Android ARM64 | Production feature set, ARM64 native libraries, owner-managed release keystore and upgrade-compatible identity |
| Service image | Linux amd64 | Pinned base, service target of proofs/web/Dockerfile, browser bundle and persistent state. Add other architectures after validation. |
| Corresponding Source and notices | Every artifact | Exact revision, build inputs, scripts, interface definitions and license materials |

### P23 disposition for P24

| Historical item | First-release decision |
|---|---|
| AI-CANCEL-1 | [#80](https://github.com/sagehou/termera/issues/80) blocks release regardless of failing runner |
| DEV-ANDROID, DEV-INSTALL, DEV-INPUT, PERF-REF | [#86](https://github.com/sagehou/termera/issues/86) requires physical Android, installed Windows and target-specific input, accessibility and measured workloads including Docker Web |
| SIGN-WIN, SIGN-APK, LEGAL-1, LEGAL-2, DOC-UPGRADE, SUPPORT-1 | [#87](https://github.com/sagehou/termera/issues/87) requires signatures, source and in-app notices, rehearsed recovery and an approved support and security contact |
| REL-IMAGE | Required for Docker delivery. Publish a verifiable digest and signed checksum manifest |
| DEV-WIN-ARM, DEV-LINUX-ARM, DEV-MAC-ARM, SIGN-MAC, DEV-RDP-VNC | Outside P0. No Windows ARM64, Linux desktop, macOS distribution, notarization, device or remote desktop certification gate. iOS is unscheduled |
| UPDATE-1, DIAG-1 | Manual updates and documented opt-in manual diagnostics suffice |

Prepare private packages for testing before final sign-off. Record the candidate revision and digests in the [evidence register](evidence/p24/README.md). Only the owner authorizes tagging and publication. Recheck any changed artifact before distribution.

## Version and tag

1. Set `[workspace.package] version` in `Cargo.toml` and refresh `Cargo.lock`
   with `cargo update --workspace --offline`. Commit both together.
2. Update the Svelte client's release date in
   `proofs/i18n-web/src/WorkspaceApp.svelte`, which the legal footer displays.
3. Tag `v<version>` on the commit that `main` was validated at, and push the
   tag. A tag is the only revision a release may be built from.
4. Record the tag, the commit, and the digest of every artifact in the release
   notes, in the same table shape the evidence uses.

## Pre-release checks

Run these on the tag commit. They are the same commands CI runs; the hosted
result, not a local run, is the acceptance evidence.

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B -m unittest discover -s tools -p 'test_*.py'
python3 -B tools/check_workspace.py
python3 -B tools/check_locales.py
python3 -B tools/check_notices.py
```

`check_notices.py` resolves all six inventory targets from `Cargo.lock` and fails
if a crate carries unreviewed terms or if `THIRD_PARTY_NOTICES.md` has drifted.
Regenerate the file with `python3 -B tools/check_notices.py --write` after a
dependency change, then read the diff before committing it.

Require green shared checks and applicable native, Android, service, provider and regression workflows for the release revision. Classify failures by cause. Compatibility-only packaging and UI failures do not block P24. Shared defects found on any runner do. Record the evidence for all three targets before declaring P24 complete.

## Packaging and signing

| Platform | Requirement | State |
|---|---|---|
| Windows x64 | Code-sign the installer and every executable with an EV or OV certificate; timestamp the signature; verify the result with `signtool verify /pa`. | **Not done.** No signing identity is available. |
| Android ARM64 | Build with a release keystore, not the debug key. Verify with `apksigner verify`. | **Not done.** No release keystore is available. |
| Container image | Pin the base image by digest, run as uid 65532, mount the state directory, and publish the image digest next to the source link. | The image builds and passes its deployment check; it is not published under a tag. |

An unsigned artifact must not be presented as a release download. If the owner
decides to publish an unsigned build for testing, it is labelled as such, with
the verification steps a user must skip.

## Test builds

[The test-build workflow](../.github/workflows/test-build.yml) produces unsigned
archives for evaluation. It is manual (`workflow_dispatch`) or runs when its own
files change, and it is **not** the release pipeline. It tags nothing, publishes
nothing under a release, signs nothing and uploads nothing to a registry.

```sh
gh workflow run test-build.yml --ref main -f scope=p24
# Opt in to Linux and macOS evaluation builds as well:
gh workflow run test-build.yml --ref main -f scope=all
```

The default `p24` scope, including pull-request runs, builds Windows x64, Android
ARM64 and Docker Web from the same commit. Use manual `all` to include Linux
and macOS compatibility packages. See [the candidate checklist](P24_CANDIDATE.md).
Neither scope changes compatibility CI or replaces on-device acceptance.

Each job builds one evaluation target from the checked-out commit and packages
the output with [`scripts/test-build/package.py`](../scripts/test-build/package.py),
which writes `termera-test-<version>-<platform>-<commit>.tar.gz` or `.zip`
beside a `.sha256` file:

| Artifact | Built with | Signature |
|---|---|---|
| `linux-x64` | `cargo build --release --locked -p termera-native --features shell` | unsigned |
| `windows-x64` | `cargo build --release --locked -p termera-native --features terminal` on `windows-2025` with the pinned Ghostty DLL and license | unsigned, no Authenticode timestamp |
| `macos-x64` | the same build on `macos-15-intel` | unsigned and not notarised |
| `macos-arm64` | the same build on `macos-15` | unsigned and not notarised |
| `android-arm64` | `scripts/android/build-debug-apk.sh aarch64-linux-android` | debug keystore |
| `web-container` | `docker build --target service` from `proofs/web/Dockerfile`, exported with `docker save` | unsigned image digest |

Every archive carries `LICENSE`, `THIRD_PARTY_NOTICES.md` and a
`TEST-BUILD-README.txt` that names the commit, the exact build command, the
runtime requirements and the missing signature. A final job checks that every expected target is present, verifies each
`.sha256` file and writes the digests into the run summary; each desktop job starts the built shell once with `--smoke` before
packaging.

To download a build, open the run in the Actions tab, take the archives from its
artifacts, keep each archive beside its `.sha256` file and check it with
`sha256sum -c`, `shasum -a 256 -c` or `Get-FileHash`. Artifacts expire with the
retention setting; there is no permanent download page.

Evaluation builds leave these production checks open.

- Nothing is tagged, so no release revision exists for it and it is not the
  Corresponding Source publication that `LEGAL-1` requires, even though its
  notice names the commit it was built from.
- No production signing takes place, so the platform checks under
  [Packaging and signing](#packaging-and-signing) do not apply to it and it must
  not be installed on a user's machine as a supported application.
- It runs on hosted runners only. No `DEV-*` device item, no `PERF-REF` sampling
  and no `DOC-UPGRADE` rehearsal is satisfied by a green test build.
- `AI-CANCEL-1`, `LEGAL-2`, `SUPPORT-1` and the remaining open items in
  [the P23 evidence](evidence/p23/README.md#open-items) keep their state.
- The README's “Not production-ready” status and the support policy's
  “development builds are not supported” line stand unchanged.

## Corresponding Source

GPLv3 §6 requires the Corresponding Source for every conveyed binary, APK,
image and served client module, as [LICENSE_STRATEGY.md](LICENSE_STRATEGY.md#release-verification)
sets out. For a Termera release that means:

1. Publish the tagged source archive, and link it next to each artifact and its
   digest, including the image reference.
2. Include the interface definitions and the scripts that control compilation
   and installation, which for Termera are the workspace `Cargo.toml`,
   `Cargo.lock`, `rust-toolchain.toml`, `build.rs` files and `scripts/`.
3. Include the native inputs that a build links: the pinned libghostty-vt
   revision and its build inputs (see
   [the dependency review](evidence/m0/dependencies.md)) and the pinned Android
   SDK, NDK and Build Tools versions that `native-shell.yml` downloads.
4. Ship `THIRD_PARTY_NOTICES.md` beside the source and make it reachable from
   the application's Legal surface. The native shell already shows the full
   license; the notices file is not yet surfaced there, and the Web service
   serves `/LICENSE`, `/THIRD_PARTY_NOTICES.md` and the xterm.js license texts.
5. For a binary the user can install in a User Product, check §6 installation
   information: do not lock down the installation in a way that denies the
   recipient the ability to run a modified version.

A clean checkout of the tagged source, with the pinned toolchain and the
dependency files recorded in the notices, must reproduce the release inputs.

## Upgrade

In-place upgrade is only defined for the Web service today:

1. Stop the container.
2. Back up the state directory, including `termera.sqlite3` and the `vault/`.
3. Start the new image against the same state directory and the same passphrase
   file. Schema migrations run on startup in one transaction.
4. Verify health, restored profile ownership and a new SSH login before returning traffic. Live SSH processes do not survive a server restart.

For Windows and Android rehearse a manual signed upgrade with the same publisher or APK identity. Back up state first, retain profiles and trust, and verify credential access after migration. On Windows test both retaining user data and explicit removal of app-owned data and credential references. Document residual backups. No automatic updater is required.

## Rollback

| Case | Procedure |
|---|---|
| Web service, new image is faulty | Stop the container, start the previous image digest against the restored state backup. Schema migrations are forward-only, so a rollback across a schema version needs the backup taken before the upgrade. |
| Web service, no backup | The previous image runs only if its schema version matches. Check the recorded schema version before deciding. |
| Windows or Android | Preserve a protected pre-upgrade backup. Restore compatible state with a trusted package. Android may reject a lower version code. Rehearse a signed corrective upgrade and avoid uninstalling before recovery is proven. See [persistence](PERSISTENCE.md#sqlite). |
| Configuration mistake | Restore the archive taken before the change, or the database backup. Credential references survive an archive import, but the secret material must be re-entered because archives never carry it. |

## Import and migration

Rehearse the versioned archive at the storage boundary. Advertise client import only after the corresponding UI passes. For supported formats use this procedure.

1. Export from the source installation with the configuration archive
   (version 2) and keep it outside the application directory.
2. Import into the destination owner. The import is one transaction: a profile
   ID, workspace name or incompatible locale aborts it, and nothing is applied.
3. Re-enter credentials. An imported profile has a credential reference but no
   secret, by design.
4. For OpenSSH, PuTTY or the reference application, follow the field mapping and
   preview rules in [PERSISTENCE.md](PERSISTENCE.md#external-configuration-mapping).
   Unsupported directives are reported, not silently dropped.

Database schema versions are forward-only. A downgrade requires the backup taken
before the migration; there is no downgrade path in the application.

## Recovery

| Failure | Recovery |
|---|---|
| A migration fails | The migration runs in one transaction and rolls back. The application reports the schema version; restore the pre-upgrade backup if the failure persists. |
| The Web vault passphrase is lost | Credentials in that vault are unrecoverable. Recreate the vault and re-enter credentials; stored profile metadata remains. |
| Sync reports a conflict | Termera keeps the local revision and reports the conflict. Resolve it on one device, then sync again. |
| A transfer is interrupted | Retained partials can be resumed where the provider supports it: local copies and SFTP downloads. Otherwise restart the transfer; published files are never overwritten. |
| The application is killed during a tool call | An approval consent is single-use and a tool call is not replayed. Start it again explicitly. |
| A crash or a hang | Follow [Diagnostics](#crash-diagnostics-and-diagnostics). |

## Crash diagnostics and diagnostics

Termera has **no automatic crash reporting.** Nothing is uploaded, and no
telemetry is collected; [OPERATIONS.md](OPERATIONS.md) and
[WEB_SERVICE.md](WEB_SERVICE.md) define the audit trail that stays local or
server-side under the deployment's control.

Until a capture path exists, the manual procedure is:

1. Reproduce with an explicit data directory (`TERMERA_DATA_DIR`) so the state is
   known, and note the application version, the platform, and the pinned
   dependency versions from `Cargo.lock`.
2. For the Web service, collect the container logs and the health route output.
   Do not include the passphrase, the principals file or any session content.
3. For a native crash, collect the platform crash report
   (`%LOCALAPPDATA%\CrashDumps` on Windows, `~/Library/Logs/DiagnosticReports`
   on macOS, the `coredumpctl` entry on Linux) and attach it to the issue
   together with the steps.
4. Redact before sharing: no credentials, no private keys, no terminal content,
   no connection strings. The rule in [QUALITY.md](QUALITY.md#security) is that
   secrets never appear in logs or crash reports; a user-supplied report must
   follow the same rule.

An opt-in diagnostic bundle, and a crash-capture path that redacts by default,
are open items rather than implemented features.

## Update channel

The update channel is **specified and not implemented**. The requirements in
[SETTINGS.md](SETTINGS.md#update-channel-requirements) are the contract any
implementation must satisfy:

- A manifest and the payload each carry a signature; both are verified before
  installation.
- The manifest names the version, channel, platform, architecture and digest. A
  downgrade is refused without an explicit operator decision.
- A download is staged outside the installed application and verified after
  transfer.
- The previous verified artifact stays available until the new version starts.
- Update state is owner- or administrator-scoped, is never synchronized as a
  user preference, and contains no credentials.
- A failure reports a stable code and leaves the installed version runnable.

Until then, an update is a manual download from the release page with the
package replacement described under [Upgrade](#upgrade).

## Support policy

**Draft, pending owner confirmation.** The following is the policy a release
would ship with; the owner must confirm the response targets and the security
contact before the first public release.

| Item | Policy |
|---|---|
| Supported versions | The latest minor release, plus the previous minor for security fixes. Pre-release and nightly builds are unsupported. |
| Supported platforms | The targets listed as verified in [FEATURE_PARITY.md](FEATURE_PARITY.md). A feature that is `deferred` or `blocked` there is not a supported configuration. |
| Security reports | Privately, to the address the owner names before publication. Do not open a public issue for a vulnerability. Acknowledgement within two business days, and a coordinated disclosure date. |
| Bug reports | Through the repository issue tracker with the template fields: version, platform, steps, expected and actual result, redacted logs. |
| Response targets | Best effort, no contractual response time. A paid support offering, if any, would be a separate agreement. |
| End of life | At least one release cycle of notice before a platform is dropped from the supported list. |
| Data and privacy | No telemetry, no automatic crash upload, no remote logging. Everything the application stores stays in the data directory the operator chose. |
| Not supported | Development builds, self-patched binaries, unsupported platforms, and deployments that expose the Web service without a TLS proxy. |

## Documentation a release must carry

- This procedure and [the P24 evidence](evidence/p24/README.md).
- [Feature parity](FEATURE_PARITY.md) and [platform capabilities](PLATFORM_CAPABILITIES.md),
  with `verified` used only where the acceptance tests passed on that platform.
- [Web service deployment](WEB_SERVICE.md), including the TLS proxy, principal
  provisioning and backup rules.
- [Persistence and recovery](PERSISTENCE.md) for the archive format and schema
  versioning.
- [License strategy](LICENSE_STRATEGY.md), `LICENSE` and `THIRD_PARTY_NOTICES.md`.
- The build instructions in [AGENTS.md](../AGENTS.md#local-checks) and
  [NATIVE_SHELL.md](NATIVE_SHELL.md), so the Corresponding Source is buildable.

## Release checklist

Copy this into the release issue and tick each line with a link to its evidence.

- [ ] P24A–G have linked evidence and all applicable [P23 carryovers](#p23-disposition-for-p24) have owners and results.
- [ ] The pre-release checks are green on the tag for every advertised target.
- [ ] Windows x64, Android ARM64 and Docker Web artifacts are built from the tag.
- [ ] Each artifact is signed, and the signature is verified on a clean machine.
- [ ] The container image is pinned by digest and passes its deployment check.
- [ ] `python3 -B tools/check_notices.py` passes on the tag, and the notices are
      shipped with the source and reachable from the app.
- [ ] The Corresponding Source is published and linked next to every download.
- [ ] Upgrade, rollback, import and recovery were rehearsed on a release build.
- [ ] The support policy is confirmed and names a security contact.
- [ ] The feature matrix uses `verified` only for platforms with released device
      evidence, and every other row explains its limit.
- [ ] Measured baselines and reviewed per-target budgets are attached and met.
- [ ] The release notes list the version, tag, artifact digests, the withheld
      targets, and the known limitations.
