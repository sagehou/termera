# Execution order and dependency map

## P24 delivery order

[Milestone](https://github.com/sagehou/termera/milestone/1) · [#79](https://github.com/sagehou/termera/issues/79) · [Audit](evidence/p24/README.md) · [Scope](PLATFORM_CAPABILITIES.md) · [Quality](QUALITY.md) · [Release](RELEASE.md)

P24A–H are stable work packages. P0–P2 indicate release priority independently of the historical P numbers. All eight packages own P0 outcomes. Pick the first ready slice in this order. Hard dependencies apply to acceptance, so service and fixture work can start early.

| Package | Owner of outcome | Requires | Start independently |
|---|---|---|---|
| P24A [#80](https://github.com/sagehou/termera/issues/80) | MCP cancellation and shared bounds | None | Trace the failed assertion and add deterministic regressions |
| P24B [#81](https://github.com/sagehou/termera/issues/81) | Windows sessions, PTY and Files | None | Review unmerged SSH work, wire trust and live transports |
| P24C [#82](https://github.com/sagehou/termera/issues/82) | Docker Web identity, VT and files | None | Define scoped routes and browser tests |
| P24D [#83](https://github.com/sagehou/termera/issues/83) | Android sessions and SFTP | None | Exercise mobile input, lifecycle and document grants |
| P24E [#84](https://github.com/sagehou/termera/issues/84) | SQL and infrastructure on Windows/Web, Windows monitoring | B, C | Route shared operations now. Land each UI against its own client contract |
| P24F [#85](https://github.com/sagehou/termera/issues/85) | AI tools and approvals | A, B, C, D | Implement scoped executor fixtures now. Integrate each client separately |
| P24G [#86](https://github.com/sagehou/termera/issues/86) | Device, deployment, security and performance evidence | A–F | Reserve devices, establish baselines and rehearse fixtures |
| P24H [#87](https://github.com/sagehou/termera/issues/87) | Distribution and recovery | G for sign-off | Prepare candidate builds, keys, notices and restore drills before G |

B–D own session and credential integration. E and F own their module views and shared routing. Reuse one owner, timeout, cancellation and error contract in [Core](CORE_API.md). G tests private candidates supplied by H. H verifies matching digests before distribution. A change to the tested bits requires affected checks again.

If blocked, record the missing contract, owner and reproducer on the issue and pick an independent slice. Keep preview data in tests. Link each PR to its issue and add evidence per target. Do not close a package on partial integration. SMB #63, SPICE and compatibility-only targets block no P0 path.

## Historical issue order

The original P01–P23 dependencies below explain the earlier program. Keep GitHub IDs and closed issues intact. The [P23 record](evidence/p23/README.md) is historical.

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

## CI policy: intentionally lightweight

Required on normal pull requests:
- `cargo fmt --all -- --check`
- `cargo check --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`

Keep the default workflow small and deterministic. Do not run full OS × architecture matrices, Android emulators, performance benchmarks, long soak tests, mutation tests, or full integration stacks on every PR. Use focused platform smoke builds when native code changes, and run expensive performance/soak checks manually or on a schedule. Dependency/license review is owned by P02 and should not be duplicated by a complex CI pipeline.

Hosted Windows and macOS compatibility jobs remain useful. Investigate shared failures on any runner. Use dedicated workflows for live fixtures, hardware and long runs.
