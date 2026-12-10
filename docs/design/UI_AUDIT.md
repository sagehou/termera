# Native UI audit and phased delivery

Audit baseline: repository state on 2026-12-09, including the pre-existing uncommitted native-shell redesign. The design image `termera-workspace-v1.png` is a **concept image only**; it is not an application screenshot and is not validation evidence.

## Architecture and capability findings

- The Slint shell consumes `Application`, `Workspace`, `PreviewTerminals` and file-browser services. Session/file lifetime is not owned by a view. The UI refactor must keep these boundaries.
- The `terminal` feature still uses preview transports in the native shell. Rust SSH authentication, host trust and tunnels are implemented at provider level, but the authenticated terminal connection flow is not therefore considered finished.
- Files already has substantial local/SFTP/SCP/FTP/WebDAV/S3 behaviour, bounded queues, cancellation and retry. Reuse it instead of drawing a second mock file manager.
- `termera-settings` already persists versioned interface themes, terminal palettes, backgrounds and keybindings through `SqliteStore`. The native shell now connects only the interface-theme selection; other editors remain pending.
- Shared Fluent catalogs and runtime language selection already exist. New shell labels must extend the canonical catalogs rather than hard-code translations.

## Problems found and disposition

| Finding | Impact | Disposition in this increment |
|---|---|---|
| Per-page styling and Unicode/Emoji-like icons | Inconsistent rendering across platforms, weak product identity | Central semantic tokens and original 24×24 line icons added |
| Dark-only shell and forced `fluent-dark` | Failed light/system requirement | System/light/dark selector, Fluent scheme switching and persisted preference added |
| Interface and terminal colours coupled | A UI theme change could distort terminal use | Terminal defaults are separate, non-conditional tokens; ANSI palettes remain in settings core |
| Active Workspace repeated the page title, tab title and pane title | Lost terminal rows and unclear hierarchy | Active workspace header removed; commands moved to tab strip; single-pane header removed |
| Wide workspace action strip left little tab overflow space | Multi-session usability | Compact icon actions with accessible names in a bounded scroll area |
| Connection cards acted as large navigation cards / selection identity was at risk under filtering | Poor density and wrong-profile action risk | 38 px rows, stable `source-index`, searchable protocol/account/endpoint fields, Enter/double-click activation |
| Connection state used font circles and colour | Platform-dependent and colour-only | Vector-independent shape plus textual active state on desktop |
| Hard-coded terminal cursor/find colours | Light/dark inconsistency | Semantic terminal tokens |
| Settings could overflow when legal text opened or height was small | Hidden actions/content | Scrollable settings content and narrower compact selectors |
| Concept design permanently allocated left and right panels | Terminal area reduced even when tools unused | Rejected as implementation direction; context tools must be on demand |
| Groups, favourites, tags, editing and context menus absent | Large-inventory workflow incomplete | Kept visible in follow-ups; no fake controls added |
| No attached session SFTP dock | Terminal/file parallel workflow requires page switch | Existing active-target Files entry retained; dock requires a focused follow-up |
| Production SSH terminal trust/auth UI absent | Cannot claim core production connection acceptance | Explicitly open; provider code was not rewritten |
| No runtime screenshot/performance result for the dirty tree | Visual and regression acceptance incomplete | Hosted builds, tests and screenshots now pass; performance comparison remains open. See VALIDATION.md |

## Phase record

### 1. Research and audit — completed with evidence limits

Official uniTerm/Motty/Termius screenshots and documentation were inspected; uniTerm and Motty source snapshots were available. Termius's downloaded background video was not treated as a product walkthrough. Details and source revisions are in [COMPETITIVE_RESEARCH.md](COMPETITIVE_RESEARCH.md).

### 2. Information architecture and design system — documented

The original single-workbench direction, action ownership, responsive states, tokens, controls and accessibility contracts are in [DESIGN_SYSTEM.md](DESIGN_SYSTEM.md). The permanent three-column concept was intentionally not implemented.

### 3–4. Reusable foundation and native refactor — implemented, build verification pending

Changed surfaces: navigation, connections, empty states, workspace tabs/actions, pane headers, terminal input/find/select, status colours and Settings. No SSH, VT, file-protocol or session state machine was rewritten. No external dependency was introduced; `termera-native` now directly uses the existing workspace `termera-settings` crate.

### 5. Real application screenshots — completed on Linux CI

No local build was permitted. The hosted [Native UI visual validation workflow](../.github/workflows/native-ui-visual.yml) now builds the shell, runs Clippy and 38 native tests, and captures the real `ShellWindow` at 1×/2× DPI. The passing run and its reviewed findings are recorded in [VALIDATION.md](VALIDATION.md). The screenshots are build artifacts, not committed concept images.

### 6. Fix and validate — completed for the Linux desktop scope

Formatting, catalogs, dependencies, Clippy, native tests and the 1×/2× visual matrix pass in the hosted workflow. Visual review found and drove fixes for terminal sizing, light-theme controls, compact settings, connection elision and pane status. Files/Activity visual variants, non-Linux captures, device accessibility and performance comparisons remain listed in [VALIDATION.md](VALIDATION.md).

## Next controlled increments

1. **Verification first:** run the standard native tests and window smoke in CI or an approved build environment; capture English/Chinese, light/dark, 320/720/1120 widths and 2× DPI. Fix layout defects before adding more UI.
2. **Authenticated terminal workflow:** connect the existing SSH provider and host trust/cancellation state to native terminal tabs. This is the prerequisite for claiming the core SSH journey complete.
3. **Current-target context panel:** add a collapsible/resizable file dock backed by the existing file browser and queue; keep Activity independent of view lifetime.
4. **Inventory scale:** persist and expose groups, tags, favourites/recents, profile editing and context menus with keyboard equivalents and virtualized tree/rows.
5. **Appearance and platform finish:** terminal ANSI editor, configurable keybindings, Android phone navigation/modifier bar, safe areas, IME and device accessibility evidence.
6. **Release comparison:** measure startup, whole-process idle memory/CPU and high-volume output against the unchanged baseline on reference targets. Do not infer performance from code inspection.
