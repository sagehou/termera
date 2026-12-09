# Execution order and dependency map

This document is the authoritative order for the 25 implementation issues.

Early milestones can close with reproducible automated tests, hosted runner results or documented technical findings. P22 owns performance comparisons on reference hardware. P23 owns device-specific input, accessibility, rendering and release validation. [P22 / #19](https://github.com/sagehou/termera/issues/19) · [P23 / #20](https://github.com/sagehou/termera/issues/20) · [release procedure](RELEASE.md) · [P23 evidence](evidence/p23/README.md)

## How numbering works

GitHub issue numbers are permanent and cannot be changed. Each issue title therefore carries a project priority prefix `[P01]` through `[P23]`, plus P10A localization and P10B product UX/platform specification. Follow the P-number, not the GitHub issue ID, when choosing the next task.

The order is a priority sequence, **not a single-file waterfall**. Start an issue as soon as its listed hard prerequisites are ready. Parallel tracks are intentional. A proof-of-concept or licensing question must not stop independent Rust core, storage, benchmark, or protocol work.

## Ordered issue list

| Priority | GitHub issue | Work | Hard prerequisites |
|---:|---:|---|---|
| P01 | [#1](https://github.com/sagehou/termera/issues/1) | Engineering bootstrap, pinned Rust toolchain, minimal CI | None |
| P02 | [#2](https://github.com/sagehou/termera/issues/2) | Dependency, license, and platform review | #1 |
| P03 | [#21](https://github.com/sagehou/termera/issues/21) | uniTerm baseline and Termera benchmark harness | #1 |
| P04 | [#3](https://github.com/sagehou/termera/issues/3) | Slint native UI capability proof | #1 |
| P05 | [#4](https://github.com/sagehou/termera/issues/4) | Ghostty VT adapter and terminal compatibility proof | #1; Slint rendering subtask also uses #3 |
| P06 | [#22](https://github.com/sagehou/termera/issues/22) | Native remote-desktop frame/input proof | #1, #3 |
| P07 | [#5](https://github.com/sagehou/termera/issues/5) | Rust workspace, domain model, capability interfaces | #1 |
| P08 | [#6](https://github.com/sagehou/termera/issues/6) | Session lifecycle, cancellation, bounded streams | #5 |
| P09 | [#8](https://github.com/sagehou/termera/issues/8) | SQLite, secret storage abstraction, migration | #5 |
| P10A | [#24](https://github.com/sagehou/termera/issues/24) | Shared i18n, locale detection, runtime switching | #5; UI integration in #7 and #23 |
| P10B | [#25](https://github.com/sagehou/termera/issues/25) | Product UX specification and platform capability matrix | None; update with evidence from #2, #3, #4, #22 |
| P10 | [#7](https://github.com/sagehou/termera/issues/7) | Native shell and independent Termera design system | #3, #5, #24, #25 |
| P11 | [#9](https://github.com/sagehou/termera/issues/9) | SSH, authentication, host keys, jump hosts, tunnels | #5, #6 |
| P12 | [#10](https://github.com/sagehou/termera/issues/10) | Terminal renderer, input, tabs, split workspace | #4, #6, #7 |
| P13 | [#23](https://github.com/sagehou/termera/issues/23) | Shared Rust Core + Svelte + Docker Web proof | #5, #6; locale behavior follows #24 |
| P14 | [#11](https://github.com/sagehou/termera/issues/11) | Production Web service and Svelte client | #5, #6, #23 |
| P15 | [#13](https://github.com/sagehou/termera/issues/13) | File transfer and file manager | #5; SFTP uses #9, credentials use #8, ZMODEM uses #10 |
| P16 | [#14](https://github.com/sagehou/termera/issues/14) | Database provider framework and workbench | #5; credentials use #8, native UI uses #7 |
| P17 | [#15](https://github.com/sagehou/termera/issues/15) | Docker, Kubernetes, and additional container providers | #5, #6; credentials use #8, native UI uses #7 |
| P18 | [#17](https://github.com/sagehou/termera/issues/17) | Monitoring, network toolbox, firewall operations | #5, #6; SSH-based tools additionally use #9 |
| P19 | [#12](https://github.com/sagehou/termera/issues/12) | RDP, VNC, SPICE, X11 | #5, #6, #22, #7 |
| P20 | [#16](https://github.com/sagehou/termera/issues/16) | AI Agent, Skills, MCP, operational tools | #5, #6; integrations added as providers become available |
| P21 | [#18](https://github.com/sagehou/termera/issues/18) | Sync, import/export, themes, expanded localization | #5, #24; UI uses #7, encrypted sync uses #8 and #13 |
| P22 | [#19](https://github.com/sagehou/termera/issues/19) | Full performance, reliability, security regression | #21 baseline; extend incrementally from #6 onward |
| P23 | [#20](https://github.com/sagehou/termera/issues/20) | Release readiness and verified platform/feature matrix | All implementation and validation issues |

## Parallel workstreams

### Start in parallel from day one
- P01 engineering bootstrap.
- P10B (#25) product UX and platform capability specification.

### Start as soon as the P01 toolchain baseline is available
- P02 licensing/dependency review.
- P03 reference benchmark harness and rehearsal.
- P04 Slint proof.
- P05 Ghostty VT adapter and protocol fixtures.
- P07 Rust workspace/domain model.

### After P05
- P08 session lifecycle and P09 storage can proceed in parallel.
- P10A localization foundation can proceed once the shared domain preference model is available.
- P10B product UX/platform specification can start immediately and run alongside P07–P10A.
- P10 native shell can proceed once P04, P07, P10A, and P10B have defined its core workflows.
- P13 Web proof can proceed once P07 and P08 are ready.

### Feature implementation
Once the shared core and relevant capability interfaces exist, these tracks can run in parallel:
- Terminal and SSH: P11–P12 (renderer can start with mock stream; SSH transport is integrated when ready).
- Web: P13–P14.
- Files: P15 (local filesystem first; network providers added independently).
- Databases: P16 (provider/query services can start before the full native UI).
- Containers/Kubernetes: P17 (Docker/Kubernetes first; other runtimes independent).
- Monitoring/network: P18.
- Remote desktop: P19 (RDP, VNC, and SPICE are separate adapters).
- AI: P20, adding tools incrementally as providers become available.
- Sync and UX: P21 (themes/settings and encrypted sync are separate subtracks).

A protocol/provider is not a blocker for unrelated providers. For example, WSLC does not block Docker/Kubernetes; SPICE does not block RDP; ZMODEM does not block local/SFTP file management.

## Localization and product UX are cross-cutting foundations

P10A and P10B are deliberately placed before the native shell, not at the end of the project. The locale service and translation pipeline must be established before UI components proliferate. #7 and #23 integrate it into Slint and Svelte. #18 expands translation coverage and adds further locales. #25 defines the original workflows and platform boundaries that #7 implements. Localization must not block UI-independent protocol/core work.

## M0 is not a global development freeze

The following require a decision before production distribution or final integration:
- Dependency compatibility review for GPL-3.0-only, including Slint's GPLv3 option, third-party libraries, assets, and binary source-distribution obligations. The root LICENSE is already present; no Royalty-free confirmation is required.
- Ghostty VT license, pinned version, packaging and required terminal compatibility.
- Native rendering path for remote desktop protocols.
- Secure Web service boundary and tenant model.

However, these decisions do **not** block the UI-independent Rust workspace, session state machine, storage schema, baseline benchmarks, or mock-based Web/API work.

If a proof fails:
1. Record the result and affected capability.
2. Select a fallback for that capability only.
3. Update the architecture decision and feature matrix.
4. Continue unrelated work.

Do not hold the whole project because one optional protocol or platform is unresolved.

## CI policy: intentionally lightweight

Required on normal pull requests:
- `cargo fmt --all -- --check`
- `cargo check --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`

Keep the default workflow small and deterministic. Do not run full OS × architecture matrices, Android emulators, performance benchmarks, long soak tests, mutation tests, or full integration stacks on every PR. Use focused platform smoke builds when native code changes, and run expensive performance/soak checks manually or on a schedule. Dependency/license review is owned by P02 and should not be duplicated by a complex CI pipeline.

## Definition of ready to start M1 feature work

M1 core work may start after P01. It does not wait for every M0 proof. Production adoption of a specific framework or native library waits only for the relevant proof and license decision. The final M0 review consolidates the evidence; it is not a single gate that blocks all parallel work.
