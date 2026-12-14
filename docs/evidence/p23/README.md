# P23 release readiness evidence

> Historical snapshot preserved at its original baseline. #20 is closed. [P24 disposition](../../RELEASE.md#p23-disposition-for-p24) maps the items below to current gates. Add new results to [P24 evidence](../p24/README.md).

This is the review summary for [#20](https://github.com/sagehou/termera/issues/20). It records what the hosted checks demonstrate on the current `main`, which release claims those checks support, and what still needs a device, a signing identity or an owner decision. The procedure an operator follows is in [RELEASE.md](../../RELEASE.md); the release gate itself stays open until the open items below are closed.

The findings here are honest about scope: **a hosted build proves compilation, unit and fixture behaviour, and packaging on the runner's architecture. It does not prove an installed application on a physical device.** Nothing in this document converts a hosted job into a device acceptance result.

## Baseline

| Item | Value |
|---|---|
| Branch | `main` |
| Commit | [`aecea27`](https://github.com/sagehou/termera/commit/aecea277681139f4cd9bebd934dcb59dc8fa9f43) — merge of PR #75 |
| Reviewed | 2026-12-09 |
| Workspace version | `0.1.0` (`[workspace.package]` in `Cargo.toml`) |
| Locked third-party crates | 789 reachable on a release target, from 861 entries in `Cargo.lock` |
| Artifacts conveyed | none yet. No tag, no GitHub release and no published image exist. |

`main` and this branch carry the same tree apart from this increment's
documentation and notice changes. The two `docs/` clean-ups in PR #75 removed
leftover merge text; they do not change behaviour.

The unsigned archives the [test-build workflow](../../RELEASE.md#test-builds)
uploads to a workflow run are evaluation downloads, not conveyed artifacts: they
are untagged, unsigned and unpublished, and they leave every open item below
open.

## Hosted CI matrix on the baseline

Each workflow below ran to completion on the commit shown. Where a workflow is
path-filtered, the commit is the last one that touched its inputs, and no input
file changed between that commit and `aecea27`; that is what makes the result
current for the baseline. Jobs are named as the workflow names them.

| Workflow | Run | Commit | Runners exercised | Result |
|---|---|---|---|---|
| Rust workspace | [48215221237](https://github.com/sagehou/termera/actions/runs/48215221237) | `aecea27` | `ubuntu-24.04` (format, check, Clippy, tests, OpenSSH SFTP and SCP, samplers, Android ARM64 check), `windows-2025`, `macos-15-intel` | success |
| Web proof | [48215221552](https://github.com/sagehou/termera/actions/runs/48215221552) | `aecea27` | `ubuntu-24.04`: Svelte client in Chromium, Docker image, container health and graceful shutdown | success |
| Web service | [48215221871](https://github.com/sagehou/termera/actions/runs/48215221871) | `aecea27` | `ubuntu-24.04`: production image as uid 65532, Chromium against a real loopback SSH service | success |
| Native shell | [48203360741](https://github.com/sagehou/termera/actions/runs/48203360741) | `e93900a4` | Linux (Xvfb window), Windows, macOS Intel, Apple Silicon cross-check, Android ARM64 APK build and verification | success |
| Slint and Ghostty native proofs | [47477836671](https://github.com/sagehou/termera/actions/runs/47477836671) | `962d5783` | `ubuntu-24.04`, **`ubuntu-24.04-arm`**, `windows-2025`, **`macos-15` (Apple Silicon)**, `macos-15-intel`; Android ARM64 APK | success |
| Remote desktop proof | [47477836624](https://github.com/sagehou/termera/actions/runs/47477836624) | `962d5783` | `ubuntu-24.04`, `windows-2025`, **`macos-15` (Apple Silicon)** | success |
| Remote desktop | [48203360656](https://github.com/sagehou/termera/actions/runs/48203360656) | `e93900a4` | Linux, Windows, macOS contracts; loopback VNC | success |
| Locale proofs | [48203360662](https://github.com/sagehou/termera/actions/runs/48203360662) | `e93900a4` | `ubuntu-24.04`: Slint and Svelte switching | success |
| Configuration sync | [48203360698](https://github.com/sagehou/termera/actions/runs/48203360698) | `e93900a4` | Linux/Windows/macOS contracts; Git, WebDAV, S3 and OpenSSH SFTP transports | success |
| Container providers | [48203360679](https://github.com/sagehou/termera/actions/runs/48203360679) | `e93900a4` | `ubuntu-24.04`: Docker, Podman, Kubernetes | success |
| FTP and FTPS | [48203360731](https://github.com/sagehou/termera/actions/runs/48203360731) | `e93900a4` | `ubuntu-24.04`, ProFTPD over explicit TLS | success |
| S3 mutations | [48203360685](https://github.com/sagehou/termera/actions/runs/48203360685) | `e93900a4` | `ubuntu-24.04`, MinIO | success |
| WebDAV mutations | [48203360671](https://github.com/sagehou/termera/actions/runs/48203360671) | `e93900a4` | `ubuntu-24.04`, WsgiDAV | success |
| Terminal runtime | [48207769491](https://github.com/sagehou/termera/actions/runs/48207769491) | `7a064080` | `ubuntu-24.04` | success |
| Files large directory | [48207769420](https://github.com/sagehou/termera/actions/runs/48207769420) | `7a064080` | Linux, Windows, macOS | success |
| Database providers | [48207769558](https://github.com/sagehou/termera/actions/runs/48207769558) | `7a064080` | `ubuntu-24.04`: SQLite, MariaDB, MySQL, TiDB, CockroachDB, PostgreSQL, rqlite, Redis, MongoDB, Elasticsearch | success |
| Host operations | [48207769452](https://github.com/sagehou/termera/actions/runs/48207769452) | `7a064080` | Linux contracts, Windows and macOS compatibility | success |
| ZMODEM | [48207769566](https://github.com/sagehou/termera/actions/runs/48207769566) | `7a064080` | `ubuntu-24.04`, `sz`/`rz` from lrzsz | success |
| Regression soak and sampling | [48204105792](https://github.com/sagehou/termera/actions/runs/48204105792) | `8bd14484` | Linux 30-second soak, macOS and Windows process-tree samplers | success |
| Android Files | [48201960544](https://github.com/sagehou/termera/actions/runs/48201960544) | `fca810ca` | `ubuntu-24.04` emulator with a debug APK | success |
| AI integration | [48207769528](https://github.com/sagehou/termera/actions/runs/48207769528) | `7a064080` | Linux, Windows, macOS | **failure — see below** |

### The AI integration failure

The latest AI run on `main` failed its Windows job:

| Run | Job | Failing check |
|---|---|---|
| [48207769528](https://github.com/sagehou/termera/actions/runs/48207769528) (push, `7a064080`) | `Compatibility (windows-2025)` | `cargo test -p termera-ai --test mcp` → `cancellation_reaches_the_server_and_interrupts_the_tool` |
| [48203360736](https://github.com/sagehou/termera/actions/runs/48203360736) (push, `e93900a4`) | `Contracts and agent` (`ubuntu-24.04`) | the same test |

The same test passed on `task/11` at `8bd14484` ([48204105673](https://github.com/sagehou/termera/actions/runs/48204105673)) with an identical `crates/termera-ai` tree. The failure is therefore intermittent under a loaded runner, not a regression introduced by a merge:

- The test cancels a `tools/call` while the server is executing it and then waits for the executor to observe the cancellation.
- The client notifies the server with `notifications/cancelled`. The client stops waiting as soon as it sees its own cancellation flag, which its 100 ms poll can notice before the write of the notification has been flushed and read.
- The server's reader task and the executor task then compete for the runtime. On a busy two-worker runtime the executor's 5 ms sleeps can outlive the test's 6 s window, so `observed` stays `false`.

This blocks a release claim for the AI increment, and it is the first item to fix. The fix belongs in a dedicated change with its own hosted run; it is not bundled into this documentation increment. The tracked work is listed under [Open items](#open-items) as `AI-CANCEL-1`.

## Platform build coverage

"Built" means the target compiled on hosted hardware. "Runs" means a window or
package was actually exercised there.

| Target | Build evidence | Runs on hosted hardware | Installed-app device evidence |
|---|---|---|---|
| Windows x64 | `windows-2025`: Rust workspace, native shell Clippy and tests, window smoke, proof smokes | yes (window smoke) | none |
| Windows ARM64 | no CI job. The native dependency set has not been validated for that target. | no | none |
| macOS Apple Silicon | `macos-15`: native proof window smoke and remote-desktop proof, both on Apple Silicon | yes (proof builds) | none: the shipping native shell is not exercised on Apple Silicon, only cross-checked from the Intel host |
| macOS Intel | `macos-15-intel`: Rust workspace, native shell tests and window smoke, proof smokes | yes (window smoke) | none |
| Linux x64 | `ubuntu-24.04`: Rust workspace, native shell under Xvfb, every provider fixture | yes (Xvfb) | none |
| Linux ARM64 | `ubuntu-24.04-arm`: native proof window smoke and terminal protocol fixtures | yes (proof build) | none: the shipping native shell is not built or run on Linux ARM64 |
| Android ARM64 | APK build, signature, `classes.dex`, native entry points, min/target SDK, emulator Files smoke | emulator only | none |

Consequences for the feature matrix:

- Windows ARM64 and Linux ARM64 stay **planned**. The native shell has never
  been built for either, so neither target can carry a release claim.
- macOS Apple Silicon is the first supported macOS target in
  [PLATFORM_CAPABILITIES.md](../../PLATFORM_CAPABILITIES.md), and the proof builds
  run there, but the shipping `termera` shell has only been cross-checked. A
  native-shell window smoke on Apple Silicon is still required.
- Android is **built, debug-signed and exercised on an emulator**. A
  physical-device run is still required; the
  [P22 evidence](../p22/README.md#reference-device-sampling-still-open) lists the
  same missing device for performance sampling.

## License and notice evidence

| Obligation | State | Evidence |
|---|---|---|
| Project license | `GPL-3.0-only`, unmodified GPLv3 text in `LICENSE` | [LICENSE_STRATEGY.md](../../LICENSE_STRATEGY.md) |
| SPDX identifiers in source | present on the Rust sources and the Python tools | `tools/*.py`, `crates/**/*.rs` |
| Third-party inventory | generated from `Cargo.lock` for all six release targets | [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md) |
| Inventory stays current | `python3 -B tools/check_notices.py` fails on unreviewed terms or a drifted file; it runs in `ci.yml` | [tools/check_notices.py](../../../tools/check_notices.py) |
| Unreviewed license terms | none. Every expression a release target reaches has a recorded decision | the review table in the notices file |
| Slint's GPLv3 option | selected; the alternative expressions are recorded, not used | ADR-011, [dependency review](../m0/dependencies.md#slint-1191) |
| Native shell legal page | copyright, license text and warranty notice, reachable from Settings | `crates/termera-native/ui/shell.slint`, `locales/en.ftl` |
| Web legal footer | footer notice plus a `/LICENSE` route served from the repository file | `proofs/i18n-web/src/WorkspaceApp.svelte`, `crates/termera-server/src/web/mod.rs` |
| Corresponding Source | not published yet: nothing has been conveyed | open item `LEGAL-1` |
| `THIRD_PARTY_NOTICES.md` reachable from the app | not yet: the notices ship with the source, not with the binary | open item `LEGAL-2` |

## Performance and reliability gates

The P22 deterministic bounds pass in ordinary CI, and the scheduled soak passes. The matched physical-reference sampling does not exist, so the 60 MB idle and 30% reduction hypotheses are still preliminary and must not be quoted as release targets. See [P22 evidence](../p22/README.md#reference-device-sampling-still-open) for the required devices.

## Open items

Each item names what is missing, who can close it, and what it blocks. Items marked **blocking** prevent a “verified” release claim; the first public release should not be tagged while any of them is open.

| Id | Item | Owner | Blocks | Blocking |
|---|---|---|---|---|
| `AI-CANCEL-1` | The MCP cancellation test fails intermittently on Windows and on a loaded Linux runner (see above) | Development | The AI increment's release claim | yes |
| `DEV-WIN-ARM` | No Windows ARM64 build or device run | Hardware | Windows ARM64 claim | yes, for that target |
| `DEV-LINUX-ARM` | The native shell is not built or run on Linux ARM64; only the proof builds are | Development | Linux ARM64 claim | yes, for that target |
| `DEV-MAC-ARM` | The native shell is cross-checked from the Intel host, not run on Apple Silicon | Development | macOS Apple Silicon claim for the shipping shell | yes, for that target |
| `DEV-ANDROID` | No physical Android device run | Hardware | Android claim | yes, for that target |
| `DEV-INSTALL` | No installed-application smoke on any desktop target: installer, first run, uninstall | Hardware | “All release platforms pass smoke tests” | yes |
| `DEV-INPUT` | Native IME, accessibility-tool, mixed-DPI and compositor checks from #3/#4 | Hardware | The platform input and accessibility claims | yes |
| `DEV-RDP-VNC` | RDP and VNC device and additional-server acceptance | Hardware | RDP/VNC “verified” status | yes |
| `PERF-REF` | Matched reference-device performance sampling (#19) | Hardware | The performance gate | yes |
| `SIGN-WIN` | Windows code-signing identity for installers | Owner | Windows distribution | yes |
| `SIGN-MAC` | Apple Developer ID, notarization credentials | Owner | macOS distribution | yes |
| `SIGN-APK` | Android release keystore | Owner | Android distribution | yes |
| `REL-IMAGE` | The Web image has no published registry tag or digest | Owner | Web distribution | no |
| `LEGAL-1` | Publish the Corresponding Source for the first conveyed build | Development | GPLv3 §6 compliance | yes |
| `LEGAL-2` | Ship `THIRD_PARTY_NOTICES.md` and reach it from the native and Web Legal surfaces | Development | GPLv3 §4 and the license strategy | yes |
| `DOC-UPGRADE` | Upgrade, rollback, import and recovery procedures are drafted in [RELEASE.md](../../RELEASE.md) but have not been rehearsed on a release build | Development | The acceptance criterion for recovery procedures | yes |
| `UPDATE-1` | The update channel is specified, not implemented | Development | “Packaging, signing, updater, release automation” | no: the first release can ship without an updater if the documentation says so |
| `DIAG-1` | No crash-report capture or opt-in diagnostic bundle exists | Development | The crash-diagnostics scope item | no: a first release can ship with a documented no-telemetry policy and a manual diagnostic procedure |
| `SUPPORT-1` | The support policy in [RELEASE.md](../../RELEASE.md) needs the owner's confirmation of response targets and the security contact | Owner | The support-policy scope item | yes |

## What this increment changed

- `THIRD_PARTY_NOTICES.md`: the first complete, generated inventory, replacing the “add before the first distributable build” placeholder.
- `tools/check_notices.py` and `tools/test_notices.py`: the generator and its policy tests, wired into `ci.yml`.
- `docs/RELEASE.md`: the release, upgrade, rollback, migration, recovery, diagnostics and support procedures.
- `docs/evidence/p23/README.md`: this document.
- Cross-links and status corrections in [FEATURE_PARITY.md](../../FEATURE_PARITY.md), [PLATFORM_CAPABILITIES.md](../../PLATFORM_CAPABILITIES.md), [ROADMAP.md](../../ROADMAP.md), [LICENSE_STRATEGY.md](../../LICENSE_STRATEGY.md) and [QUALITY.md](../../QUALITY.md).

## Review steps

1. Read the open-item table and confirm the owners, especially `SUPPORT-1`, `SIGN-WIN`, `SIGN-MAC` and `SIGN-APK`.
2. Re-run the deterministic checks listed in [RELEASE.md](../../RELEASE.md#pre-release-checks) on the tag commit.
3. Fix `AI-CANCEL-1` and record the passing Windows and Linux runs.
4. Collect the device evidence (`DEV-*`, `PERF-REF`) and attach it here.
5. Merging, tag creation, issue closure and the release decision stay with the repository owner.
