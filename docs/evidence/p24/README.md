# P24 production readiness audit

[Milestone](https://github.com/sagehou/termera/milestone/1) · [Delivery tracker #79](https://github.com/sagehou/termera/issues/79) · [Execution order](../../EXECUTION_ORDER.md) · [Scope](../../PLATFORM_CAPABILITIES.md) · [Acceptance](../../QUALITY.md) · [Release](../../RELEASE.md)

## Hosted resource measurements

[Windows job](https://github.com/sagehou/termera/actions/runs/50493348317/job/155805223741) · [Raw CSV and JSON](https://github.com/sagehou/termera/actions/runs/50493348317/artifacts/17313165536)

On Windows Server 2025 at 96 dpi, the same worker alternated fresh portable launches of Termera 2d3bafd and Motty v0.4.93. Each launch settled for five seconds before six process-tree samples at one-second intervals. The table gives medians of five launch medians. The clients opened at their own default sizes, with empty profiles and no SSH connection.

| Client | Client pixels | Private bytes | Working set bytes | Idle CPU cores |
|---|---|---:|---:|---:|
| Termera | 1120 × 740 | 10,440,704 | 37,150,720 | 0 |
| Motty | 1024 × 720 | 105,635,840 | 104,955,904 | 0 |

The sampling interval did not resolve an idle CPU difference. The GPU comparison is unavailable because the host returned no Termera GPU samples. Matched device, startup latency, active SSH, scrolling, file transfer, power and long-run measurements remain open.

### Viewport diagnostics

At 2d3bafd each hosted debug run compared five alternating pairs of 64 frames at 120 × 40. These are median elapsed microseconds for all 64 VT updates, excluding Slint and transport. In each pair the final frames matched.

| Host | Prompt full | Prompt incremental | Scroll full | Scroll incremental |
|---|---:|---:|---:|---:|
| [Windows](https://github.com/sagehou/termera/actions/runs/50493348306/job/155800673587) | 42,621 | 2,010 | 39,260 | 34,557 |
| [Linux](https://github.com/sagehou/termera/actions/runs/50493348306/job/155800673568) | 47,078 | 2,946 | 47,714 | 49,616 |
| [Intel macOS](https://github.com/sagehou/termera/actions/runs/50493348306/job/155800673615) | 113,635 | 5,325 | 148,063 | 126,114 |

The Linux scrolling median increased and the sample ranges overlap. The follow-up in 26064ee checks all displayed cell data before reusing a moved row, and measures Slint model reuse separately. The earlier figures exclude that change.

At 1d408e5 the [Linux terminal job](https://github.com/sagehou/termera/actions/runs/50497842517/job/155814335677) passed 78 native tests and Xvfb. The 64-frame scroll diagnostic reused 39 of 40 Slint rows and took 1,989 µs compared with 45,578 µs for a full rebuild. This measures the model update alone. It excludes transport, VT decoding, painting and presentation.

## Windows monitoring checks

At 3cc39fc the [Windows operations tests](https://github.com/sagehou/termera/actions/runs/50494764545/job/155804996277) passed. The Windows operations test samples real local counters and verifies caching and watch release. The terminal build's smoke path requests two readings in Activity, leaves the page and checks that the monitor and its values are cleared. Synthetic tests cover counter reset, interface churn, overflow of the history window and CPU baselines. Installed Windows acceptance and permission-denial evidence remain outstanding.

## Workspace and mobile checks

At 1d408e5 [all four native jobs](https://github.com/sagehou/termera/actions/runs/50497842519), the [SSH and SAF emulator](https://github.com/sagehou/termera/actions/runs/50497842461), [Windows visual run](https://github.com/sagehou/termera/actions/runs/50497842454) and [three test packages](https://github.com/sagehou/termera/actions/runs/50497842456) passed. The [screenshot archive](https://github.com/sagehou/termera/actions/runs/50497842454/artifacts/17314243307) includes desktop transfer conflict review, the two transfer preferences and real Windows activity counters. A visual check of the simplified Chinese views at 100% confirms the controls are visible. Later gateway, excerpt and Web registry changes require separate checks.

The [Windows visual check at 3cc39fc](https://github.com/sagehou/termera/actions/runs/50494764594/job/155805053953) passed with [32 captures](https://github.com/sagehou/termera/actions/runs/50494764594/artifacts/17313253708). The [same revision on Linux](https://github.com/sagehou/termera/actions/runs/50494764664/job/155804996081) passed the VT palette change tests, including the idle peer and truecolour checks, 76 native tests and Xvfb. Later changes to the queue, diagnostics and scrolling require their own runs.

At a935f76 the [terminal runtime](https://github.com/sagehou/termera/actions/runs/50494148289/job/155803111268) passed 76 native tests and both Xvfb probes, including session-bound AI drafts, trust review and keyboard resize. At f1869dd the [emulator](https://github.com/sagehou/termera/actions/runs/50493729320/job/155801832791) passed the expanded recovery and SAF/SFTP checks. Windows capture requests include the interrupted job, transfer settings and local Activity pages at both scales and in both languages.

## Android candidate checks

At `afec45f` the [x86_64 emulator](https://github.com/sagehou/termera/actions/runs/50491806551/job/155795863271) passed SSH cancellation, Chinese VT output, reconnect with a fresh prompt, changed-key rejection and scoped local Files. The [ARM64 build](https://github.com/sagehou/termera/actions/runs/50491806592/job/155795863445) packaged a debug APK. At `789c2b6` the [emulator with OpenSSH](https://github.com/sagehou/termera/actions/runs/50492662037/job/155798530496) also verified download cancellation and retry, duplicate upload rejection, byte identity in both directions and no residual staging files in the fixture directory. The [ARM64 APK](https://github.com/sagehou/termera/actions/runs/50492662008/job/155798530232) built on the same revision. Physical IME, power, network handoff and device recovery remain open.

## Baseline and reconciliation

On 2026-12-14 the default branch was [6f0fac8](https://github.com/sagehou/termera/commit/6f0fac8a3787c54c32d336d28bd7af136ed7b74f). This is a source and hosted evidence review. No installed Windows, physical Android or complete Docker workstation run was performed for this audit.

- Reviewed issues and PRs through #78 before creating P24. No open PR or duplicate delivery tracker was found. [P22 #19](https://github.com/sagehou/termera/issues/19) and [P23 #20](https://github.com/sagehou/termera/issues/20) are closed. Their [regressions](../p22/README.md) and [readiness inventory](../p23/README.md) remain evidence for their recorded revisions. Closure does not grant platform acceptance.
- PR #75 reconciled contracts, #76 recorded SMB constraints, #77 recorded P23 and #78 added evaluation packages. The latter advances packaging beyond P23's aecea27 baseline, including a macOS ARM64 evaluation build. Test archives carry notices but do not prove in-app access, production signing or source delivery. No tags or GitHub releases were present.
- The sole open issue was [SMB #63](https://github.com/sagehou/termera/issues/63). Its initial resolver notes predate the additional 0.13.0 constraints in [Files](../../FILES.md). Preserve both investigations. Revisit only after stable dependencies resolve under ADR-014 and interoperability tests exist.
- [ui/native-workbench at 0dba417](https://github.com/sagehou/termera/blob/0dba4174c5a6268bd4bb1dd337c045b2fcc0d51e/docs/design/VALIDATION.md) is separate from main. It contains SSH workspace, profile and visual work. [Visual](https://github.com/sagehou/termera/actions/runs/48925981453) and [Web](https://github.com/sagehou/termera/actions/runs/48925981457) runs passed on 9e28b7d after failures on b79e540. B/C should compare and reuse reviewed slices, reconcile profile migrations and rerun live tests on the integrated revision. Branch screenshots cannot establish main support.

## Trace from entry point to service

See the [per-client inventory](../../FEATURE_PARITY.md#p24-integration-audit) for stage definitions. No P0 journey has a Verified result yet.

| Surface | What can be exercised on main | Missing acceptance path |
|---|---|---|
| Native connections and terminal | [Shell](../../../crates/termera-native/src/shell.rs) saves profiles, switches locale, manages panes and Activity. Default shell injects PreviewSessions. The terminal feature creates PreviewTerminals with [PreviewConnector](../../../crates/termera-native/src/terminal.rs). Ghostty parses real bytes in the separate runtime and SSH fixture. | A saved target or local address does not open a production SSH or PTY session. Exercise trust, credential choice, failed login, cancellation, reconnect and shutdown from the shipping UI. |
| Desktop Files | [files_view](../../../crates/termera-native/src/files_view.rs) has independent mounts, transfers, stop/retry and conditional resume. [Shell smoke](../../NATIVE_SHELL.md#checks) exercises local conflicts and invalid SFTP trust. OpenSSH fixtures test transports separately. | Drive valid remote transfers through Slint on Windows. Test missing server extensions, failed publication and retry. File authentication does not establish terminal login. |
| Mobile | [Native manifest](../../../crates/termera-native/Cargo.toml) gates Files/protocol integrations to desktop. [Android Files](../../../crates/termera-native/src/android_files.rs) handles selected trees. The [emulator](../../../.github/workflows/android-files.yml) checks cancellation, grant boundaries, paging and preview. | Debug ARM64 packaging and x86_64 emulator checks do not cover mobile networking, picker writes, remote transfers, recovery or power. |
| Browser | [WorkspaceApp](../../../proofs/i18n-web/src/WorkspaceApp.svelte) uses [workspace-client](../../../proofs/i18n-web/src/workspace-client.ts) for token login, listing, password SSH via server-held references, text input, bounded preformatted output, stream reconnect and end. [Deployment tests](../../../proofs/web/check-service.py) use a loopback SSH fixture, Playwright, other principals and restart. | [Router](../../../crates/termera-server/src/web/mod.rs) exposes GET connections and session operations. No profile editor, role administration, full VT, file, SQL or cluster workspace. A live stream reattach differs from session discovery after reload or a fresh login after server loss. |
| SQL and infrastructure | [Workbench](../../../crates/termera-databases/src/workbench), [container adapters](../../../crates/termera-containers/src) and [ops](../../../crates/termera-ops/src) cover bounded queries, resource streams, consent and Linux metrics. | No end-user routing from either UI for these workflows. Provider cancellation and policy tests cannot validate focus, retained drafts or recovery from uncertain writes. |
| Assistant | [Assistant](../../../crates/termera-server/src/assistant.rs), HTTP routes, injected providers and policy tests cover scoped calls. | Supply model configuration, scoped host executors, chat and approval surfaces and end-to-end cancellation. |
| Other capabilities | [Remote](../../REMOTE_DESKTOP.md#remaining-work) has frame and transport components. [Settings](../../SETTINGS.md) and [sync](../../SYNC.md) implement models and transports. | No complete remote desktop pane, sync conflict UI or general shortcut/theme editor on main. |

## Hosted checks on 6f0fac8

| Run | Result and boundary |
|---|---|
| [Rust CI](https://github.com/sagehou/termera/actions/runs/48253245922) | Failed. Linux and Windows passed. [macOS Intel job](https://github.com/sagehou/termera/actions/runs/48253245922/job/148128569302) failed the shared MCP test. |
| [Web proof](https://github.com/sagehou/termera/actions/runs/48253245911) and [Web service](https://github.com/sagehou/termera/actions/runs/48253246257) | Passed for the implemented subset. |
| [Test build](https://github.com/sagehou/termera/actions/runs/48253807448) | Passed for evaluation archives. Desktop builds use shell alone. Android uses a debug key. |
| [Regression](https://github.com/sagehou/termera/actions/runs/49022442347) | Passed scheduled checks. No matched hardware baseline follows from this result. |

The same assertion failed in [earlier Linux CI](https://github.com/sagehou/termera/actions/runs/48231539081/job/148056323312). P23 also records Windows failures. The [original test](https://github.com/sagehou/termera/blob/6f0fac8a3787c54c32d336d28bd7af136ed7b74f/crates/termera-ai/tests/mcp.rs#L435-L473) polled for entry without requiring it, then asserted that the executor had set an observation flag. [PR #88](https://github.com/sagehou/termera/pull/88) reproduced this on macOS. A successful rerun alone cannot resolve the race.

## P24A cancellation regression

[Issue #80](https://github.com/sagehou/termera/issues/80) · [PR #89 checks](https://github.com/sagehou/termera/pull/89/checks) · [MCP tests](../../../crates/termera-ai/tests/mcp.rs)

The server sets the matching pending request's flag. The [dispatcher](../../../crates/termera-ai/src/dispatch.rs) can observe it on its 100 ms tick while the old executor sleeps between 5 ms polls. Returning from dispatch drops that future, so it never sets the old observation flag. Waiting longer cannot wake a dropped future. The historical logs cannot establish the exact scheduling of each run. The new fixture forces this ordering by suspending indefinitely after signalling entry and reporting the server flag from a drop guard.

- Run three connections concurrently with 16 cancel/read cycles each. Require entry, client cancellation, exactly one drop with the server flag set, and correct readback despite any stale reply. Peer close exercises the same drop guard.
- With one pending slot, admit ID 2, reject ID 3, cancel ID 2, require its JSON-RPC -32800 response and admit ID 4. A separate virtual-clock deadline drops the executor with the cancellation flag clear.
- Hold the client lock through cancellation and expiry and require zero outgoing frames. Cancel a suspended consent request and verify no plan remains. The runtime now wakes waiting clients, checks scope after lock acquisition and records failed notification writes without logging arguments.

The [first revision](https://github.com/sagehou/termera/actions/runs/49201000151) passed the 16-cycle test on Linux, Windows and macOS. Use the final PR checks for the expanded concurrent and virtual-clock cases. These are hosted runtime checks only.

## Candidate evidence register

| Target | Required record | Result |
|---|---|---|
| Windows x64 | Installed build, live workflows, accessibility, resource samples, data retention | Pending |
| Docker Web | Browser and image digest, proxy, owner isolation, restore and shutdown | Pending |
| Android ARM64 | Signed APK, physical device, keyboard, network, storage and power | Pending |

Append one record per target and journey with issue, commit, artifact digest, OS/device/browser, fixture versions, steps, expected and observed results, failure/retry outcome, redacted evidence URL and reviewer. Retain failed runs. Recheck changed paths before promoting any row to Verified.

## P24B Windows workstation

[Issue #81](https://github.com/sagehou/termera/issues/81) · [Source comparison](https://github.com/sagehou/termera/compare/a262cf9...0dba417) · [Native checks](../../../.github/workflows/native-shell.yml)

The earlier audit remains the baseline. Compared with main a262cf9, ui/native-workbench 0dba417 supplied Slint panes, profile editing, platform PTYs, Ghostty rendering and Files controls. The port excludes the independent Web client changes. The original login sent an empty pin and shared pending credentials by owner. The port probes asynchronously, confirms first trust and binds each login to a profile snapshot. The Windows evaluation archive now carries the terminal build, Ghostty DLL and license.

| Environment | Reproduction and expected result | Evidence boundary |
|---|---|---|
| Windows 2025 | Run native shell-tests with terminal enabled. Read calculated PowerShell and CMD results from Ghostty frames and close sessions. | Hosted runner, no installed desktop claim |
| Windows 2025 | Run `cargo test --locked -p termera-test-fixtures --features native-terminal --test ssh`. Reject wrong trust and credentials, read unique SSH output, interrupt both SFTP directions and retry with byte equality. | Loopback services, separate from UI smoke |
| Windows device | Install, edit and remove a profile, cancel and retry, split SSH and local tabs, resize, search, paste, detach and end each session. Move between mixed-DPI displays and commit IME text once. Verify conflict handling, transfer digests and process cleanup. | Pending physical evidence under #81 and [#86](https://github.com/sagehou/termera/issues/86) |

The [P24B PR](https://github.com/sagehou/termera/pull/90) adds a scaled Windows input probe and a windows-native-fixture-views artifact with synthetic profiles and output. Record exact CI revisions and outcomes in #81. Never attach real host details, secrets or session contents. No Verified status is implied.

## P24C Docker Web workstation

[Issue #82](https://github.com/sagehou/termera/issues/82) · [PR #91 and check results](https://github.com/sagehou/termera/pull/91/checks) · [Deployment workflow](../../../.github/workflows/web-service.yml)

At main c5eaa29 the browser used provisioned SSH and bounded text. The audit of ui/native-workbench 0dba417 identified reusable Svelte navigation, themes, tabs, Activity, session discovery and lease tests. Its text view and line input did not cover interactive VT, authorization administration or SFTP. The port preserves P24B and excludes unrelated native and visual workflow changes.

Run [check-service.py](../../../proofs/web/check-service.py) with the fresh Linux service image and the loopback fixture as in CI. The [browser suite](../../../proofs/i18n-web/tests/deployment.e2e.js) uses Chromium, ephemeral Nginx HTTPS/WSS, disposable SSH and OpenSSH SFTP.

| Exercise | Expected evidence |
|---|---|
| Personal profile lifecycle, forged destination, wrong pin, expired token, tenant and user boundaries | Denials, owner-only discovery and active socket closure on revocation |
| Cursor overwrite, alternate screen, PTY resize, selection, paste and composition | Rendered cells, selected clipboard text and SSH echo |
| Disconnect, reload, authenticate and reattach, then SIGTERM and restart | Same live stream before restart, ended indication and explicit new session afterwards |
| Create and rename folder, transfer both ways, stop at SFTP startup and retry | Traversal rejection, concurrent operation refused, byte equality and deletion |
| Audit and state | No test credentials or terminal input in service logs, encrypted vault survives restart |

Record exact revisions and results on #82. This covers a hosted fixture. Independent production proxy, load, physical IME, backup restore and release evidence remain with #86 and #87. Keep the matrix at Integration.

The [8e99ccf deployment](https://github.com/sagehou/termera/actions/runs/49247078927/job/151507582226) passed both initial Chromium cases including interactive VT over WSS and reattachment. Later runs add file, permission, selection and restart scenarios. Use the `web-acceptance` artifact for the image ID and successful workflow revision.

At [c39bd9a](https://github.com/sagehou/termera/actions/runs/49247754166/job/151509857501) the expanded deployment suite passed on Ubuntu 24.04. Both interrupted SFTP directions retried with matching bytes. The same-tenant administrator revoked a live stream. Chromium recovered the live session after reload, then required a new connection across container restart. The alternate tenant's incorrect pin was rejected.

## Workspace follow-up on #98

[Draft #100](https://github.com/sagehou/termera/pull/100) tracks #81, #82, #86 and #94. The [Web proof](https://github.com/sagehou/termera/actions/runs/50479559865) and [OpenSSH deployment](https://github.com/sagehou/termera/actions/runs/50479559867) passed at 8527025. This covers searchable SSH instances, assistant navigation with scripted responses, panel sizing and duplicate uploads. The editor was added later and requires separate checks.

The [Windows visual workflow](../../../.github/workflows/windows-visual.yml) also asks for a real local conflict beside live disposable SSH and the Terminal settings view in English and Simplified Chinese at both scales. Confirm the proposed name and that cancelling does not create the copy. The [terminal smoke](../../QUALITY.md) checks sparse model reuse separately from framebuffer output. Hosted runs do not establish installed-device acceptance or a performance comparison.

At 1607d3c the [Web deployment](https://github.com/sagehou/termera/actions/runs/50480752418) and [terminal checks](https://github.com/sagehou/termera/actions/runs/50480752428) passed. The [Windows capture](https://github.com/sagehou/termera/actions/runs/50480752485) failed when the conflict fixture added a directory ahead of README.txt. The follow-up checks the list origin independently of enumeration order, then verifies that the folder and both files fit inside that list.

At c61bc03, the [Windows capture](https://github.com/sagehou/termera/actions/runs/50483274649) produced 32 screenshots. Review of the files and gateway images found a collapsed multi-select segment and unreadable disabled primary text. The follow-up checks the actual segment hit area, pointer toggle and bright glyph pixels inside the disabled action. Both scales use the same dark theme. The startup sample recorded 10,539,008 median private bytes and 37,185,536 median working-set bytes across six readings with no GPU counter. This sample covers the packaged visual harness at clean startup on a hosted runner.

The [Linux terminal smoke](https://github.com/sagehou/termera/actions/runs/50483274621/job/155769788857) passed at c61bc03, including 68 native tests and the 1,000-entry file list. The [Web deployment](https://github.com/sagehou/termera/actions/runs/50483274636/job/155769788708) passed its 16 browser interaction cases and eight deployment cases.

## Android terminal candidate · #83

The [emulator workflow](../../../.github/workflows/android-files.yml) builds a separate x86_64 smoke APK with terminal support. It drives the Slint callbacks against disposable password SSH endpoints, cuts the first transport, checks a fresh connection and changes the endpoint key. The script verifies Unicode echo in the rendered model. This does not exercise physical IME composition. ARM64 packaging, hosted emulator results and installed-device acceptance must be recorded separately. Physical network handoff, battery restrictions, rotation, picker writes and SFTP transfer recovery remain open.

The SFTP check uses a separate endpoint backed by OpenSSH's SFTP server, an app-scoped picker grant and two binary fixtures larger than a single read. The host verifies both outputs and checks for leftover server files. Device-only checks include revocation during writes, cloud providers, process death and retry after interrupted publication.
