# P24 production readiness audit

[Milestone](https://github.com/sagehou/termera/milestone/1) · [Delivery tracker #79](https://github.com/sagehou/termera/issues/79) · [Execution order](../../EXECUTION_ORDER.md) · [Scope](../../PLATFORM_CAPABILITIES.md) · [Acceptance](../../QUALITY.md) · [Release](../../RELEASE.md)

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

The same assertion failed in [earlier Linux CI](https://github.com/sagehou/termera/actions/runs/48231539081/job/148056323312). P23 also records Windows failures. In [the test](../../../crates/termera-ai/tests/mcp.rs#L435-L473) the start polling loop can expire without asserting start. The client returns Cancelled but the final executor flag is false. The [client](../../../crates/termera-ai/src/mcp/client.rs) awaits the notification send and ignores its result. The [server](../../../crates/termera-ai/src/mcp/server.rs) looks up the pending request by ID. These facts leave the cause open. [P24A](https://github.com/sagehou/termera/issues/80) must distinguish dispatch timing, failed delivery and executor drop using ordered observations. Increasing a sleep or dropping macOS coverage would leave the shared failure unresolved.

## Candidate evidence register

| Target | Required record | Result |
|---|---|---|
| Windows x64 | Installed build, live workflows, accessibility, resource samples, data retention | Pending |
| Docker Web | Browser and image digest, proxy, owner isolation, restore and shutdown | Pending |
| Android ARM64 | Signed APK, physical device, keyboard, network, storage and power | Pending |

Append one record per target and journey with issue, commit, artifact digest, OS/device/browser, fixture versions, steps, expected and observed results, failure/retry outcome, redacted evidence URL and reviewer. Retain failed runs. Recheck changed paths before promoting any row to Verified.
