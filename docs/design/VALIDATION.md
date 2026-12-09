# UI validation record

Source state: dirty working tree based on commit `9e5c59c` plus pre-existing and current UI edits. Review time: 2026-12-09 UTC. Host: Debian 12 x86_64. This record deliberately separates completed static checks from unexecuted build/runtime acceptance.

## Completed locally without building

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed; formatting only, no compilation |
| `python3 -B tools/check_workspace.py` | Passed; workspace dependency boundaries |
| `python3 -B tools/check_locales.py` | Passed; 295/295 messages in en, zh-Hans, zh-Hant and ja; partial locales retain per-message fallback |
| `python3 -B tools/check_notices.py` | Passed; notices match 789 locked packages |
| `python3 -B -m unittest discover -s tools -p 'test_*.py'` | 19 tests passed |
| `python3 -B -m unittest discover -s scripts/test-build` | 26 tests passed |
| Slint delimiter scan | All six native `.slint` files balanced; this is not a substitute for the Slint compiler |
| Raw-colour scan | No semantic `background`, `color` or `border-color` hex values outside `tokens.slint` |
| WCAG relative-luminance calculation | Dark foreground/subtle/faint/accent/danger on canvas: 16.20/7.86/6.14/10.90/10.31:1. Light equivalents after faint adjustment: at least 14.78/5.86/4.84/4.55/6.07:1. Light panel ratios are higher |
| Disk guard | Initial timed-out build artifacts removed; `target/` absent at the end of static checks; approximately 12 GiB free |

The added Rust theme-index, compact-selector/focus and persisted-theme smoke checks are source coverage only at this point: they have **not been executed**. Delimiter and colour scans likewise do not prove that Slint type checking, callbacks or layouts are valid.

## Build and runtime acceptance not performed

Local compilation was explicitly prohibited to avoid exhausting disk space. No existing Termera application binary or downloadable artifact for this dirty source state was available. Therefore the following were not run and must not be marked passed:

- `cargo check --workspace`, Clippy and Rust unit/integration tests;
- `cargo test --locked -p termera-native --features shell-tests`;
- native `--smoke` and terminal/file workflows;
- actual application launch and screenshots;
- multi-session interaction, terminal input/focus and reconnect regression;
- Android/device, IME, accessibility-tree or high-DPI runtime checks;
- startup, idle CPU/memory and high-volume output comparison.

## Required screenshot matrix

Capture the real application, not `termera-workspace-v1.png` and not a Slint-only mock. Each image should record commit, build command, OS, scale, locale and window size.

| Surface | States | Sizes / scales |
|---|---|---|
| Connections | Empty, populated, filtered, selected, keyboard focus, long profile/address | 1120×740 and 320×660 at 1×; 1120×740 at 2× |
| Create connection | SSH defaults, validation, FTP warning, other supported protocols | 1120×740 and 320×660 |
| Workspace | Empty, one session, 10 tabs with overflow, right/below splits, active/inactive focus, find and selection open | 1440×900, 720×740, 320×660 |
| Files | Current-target remote form, mounted dual/single pane, active transfer, failed/retry state | 1120×740 and compact |
| Activity | Empty, attached/detached, end-session confirmation | Wide and compact |
| Settings | System/light/dark, language menu, legal expanded, long translations | 1120×740, 320×420 and 320×660 |

Run the matrix in English and Simplified Chinese first, then spot-check Traditional Chinese, Japanese and pseudo-localization. Check that terminal colours remain unchanged when only the interface theme changes.

## Acceptance decision

**Not yet visually accepted.** The source now contains a coherent design foundation and focused native refactor, but the user's runtime screenshot, functional-regression and performance criteria remain open. The next authorized CI/maintainer build must finish these checks before the increment is presented as deliverable UI rather than an unverified implementation.
