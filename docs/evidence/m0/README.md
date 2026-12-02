# M0 evidence index

This directory contains reproducible evidence for the Termera Engineering Gate.

Do not place screenshots or claims here without recording the exact source commit, tool versions, platform, test procedure, and result.

## Required evidence

| Area | Required artifacts |
|---|---|
| CI and toolchains | Workflow run links, pinned toolchain manifests, build matrix, build logs |
| Licensing and dependencies | Dependency inventory, SPDX identifiers, license texts/notices, Slint written clarification, decision record |
| Slint | Proof source reference, platform build/run results, UI interaction/accessibility/IME test notes, resource measurements |
| Ghostty VT | Pinned upstream release/checksum, adapter source, VT fixtures, platform build results, protocol gap matrix |
| Performance | Reference uniTerm baseline, Termera proof measurements, raw samples, scripts, hardware/OS details |
| Remote desktop | Native frame presentation proof, input/clipboard proof, protocol integration report, renderer decision |
| Web | Rust service + Svelte proof, Docker image/run details, API/event contract, auth/tenant test results |

For [P01](https://github.com/sagehou/termera/issues/1), the [toolchain manifest](../../../rust-toolchain.toml) and [local checks](../../../AGENTS.md#local-checks) reproduce the Linux workspace job. Each [Rust CI run](https://github.com/sagehou/termera/actions/workflows/ci.yml) records the source revision, runner and individual check results. Desktop build smoke checks begin when the native application target exists.

## Naming

Use stable names such as:
- `slint/windows-x64.md`
- `ghostty/linux-x64.md`
- `benchmarks/windows-x64/summary.md`
- `remote-desktop/vnc-linux.md`
- `web/docker-proof.md`

Store raw logs and machine-readable benchmark output alongside a short human-readable summary. Avoid committing secrets, terminal contents, connection strings, or private user data.

## Gate review

Every M0 workstream must link:
1. The issue.
2. The source commit or PR.
3. The exact test command/procedure.
4. The CI run or device/hardware evidence.
5. The decision: GO, CONDITIONAL GO, or NO-GO.
6. Remaining limitations and the owner of each follow-up.

The M0 gate is not passed while a critical blocker has no explicit decision.
