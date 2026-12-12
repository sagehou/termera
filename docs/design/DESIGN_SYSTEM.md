# Termera native design system

Status: implemented foundation plus explicit next increments. The authoritative tokens are [`tokens.slint`](../../crates/termera-native/ui/tokens.slint); reusable controls and original vector icons are in [`controls.slint`](../../crates/termera-native/ui/controls.slint). This document does not declare unimplemented platform layouts complete.

Use the [Termera UI standard](UI_STANDARD.md) to review redesigns of the native and Web workspaces.

## Principles

1. **Terminal first.** Active terminal work has no duplicate page header or single-pane title. Auxiliary tools open for a target and can be dismissed.
2. **Native and bounded.** Slint primitives render all shell controls. Lists remain virtualized; there are no blur layers, decorative shadows, WebViews or unbounded animation.
3. **Density.** Shared desktop buttons retain 26–30 logical px faces within targets at least 32 logical px high and wide. Host rows are 38 px and the page header is 42 px. Compact shared buttons use 48 dp targets.
4. **One action owner.** Global navigation and commands are application-level; tabs/splits belong to the workspace; file operations belong to their file pane. Do not duplicate all three in every toolbar.
5. **State is more than colour.** Active rows also show text and selection shape; focused panes have a border; errors include messages and recovery actions.
6. **Interface and terminal appearance are independent.** Changing the interface theme does not mutate ANSI colours, terminal content or custom terminal palettes.

## Information architecture

| Level | Owns | Does not own |
|---|---|---|
| Global | Connections, Workspace, Files, Activity, Settings, command palette, locale/theme | Commands sent to a terminal |
| Connection inventory | Search, persisted group and tag chips, grouped rows, recents, profile selection and supported capabilities | Live transport ownership |
| Workspace tab | One session/resource and its split tree | Other tabs' actions |
| Pane | Focus, terminal input/find/selection, target-specific status | Global settings |
| Context panel | Current-target files in a collapsible 340px dock; other tools only when service-backed | Permanent terminal space |
| Activity | Detached/live sessions and supported operations | Duplicated profile editor |

### Required work states

- **No connection:** one sentence and **Create connection**. Search with no result offers clearing the query, not creating an unrelated profile.
- **One session:** one tab and the terminal; no redundant pane header.
- **Multiple sessions:** scrollable tab overflow, stable active tab, session actions in the same strip.
- **Splits:** visible focus border and titled panes; compact widths show one pane and a selector instead of illegibly small terminal grids.
- **Terminal + files:** current target is explicit. **Open files** opens a 340px dock beside the terminal once a file root/remote is mounted; credentials and full management stay in the Files surface. The dock hides pane chrome below 720px and is not a simulated toggle.
- **Failure/reconnect:** retain the target and offer a supported recovery action. Production terminal SSH state still depends on the authenticated transport integration tracked in the parity matrix.

## Layout

### Current desktop implementation

- Preferred window: 1120×740 logical px; minimum: 320×420.
- Navigation rail: 176 px, collapsing to 52 px below 720 px.
- Non-workspace page header: 42 px. Active workspace hides this duplicate header and exposes Commands in its tab strip.
- Workspace tabs: 32 px desktop / 48 px compact; actions scroll horizontally rather than covering tabs.
- Pane title: 32 px when multiple panes are visible and 48 px in compact touch mode.
- Terminal input, find and selection controls use 32 px desktop and 48 px compact targets. Find and selection surfaces appear on request.
- Status line: 22 px. Long targets elide; remote output and profile text remain verbatim.

### Platform adaptation specification

| Available space / platform | Required structure | Current status |
|---|---|---|
| Desktop ≥ 1100 px | Expanded rail, tabs + splits, optional resizable context panel | Shell and splits implemented; adjustable docked panel pending |
| Desktop 720–1099 px | Expanded rail until it threatens content, scrollable tabs/actions, splits only above pane minimums | Implemented baseline; further size screenshots required |
| Compact < 720 px | Icon rail, essential host columns, one visible pane + selector | Implemented baseline; this is not a claim of completed phone UX |
| Android tablet | Width-driven one/two-pane navigation, 48 dp targets, external keyboard and IME-safe terminal | Shares compact/wide Slint paths; physical-device acceptance pending |
| Android phone | Connections and terminal destinations, session picker, actions menu and a modifier key bar | The Slint phone layout and key bar are wired to terminal views. The real Android SSH connector and installed-device acceptance remain pending. |
| iOS | Reuse domain/services and mobile navigation concepts; evaluate Slint/platform capability separately | Deferred by the roadmap; no support claim |

High DPI uses logical sizes and Slint scale changes. No layout may depend on physical pixel constants, English text width or a fixed number of terminal columns.

## Colour

All components consume semantic roles, never per-page hex values.

| Role group | Roles |
|---|---|
| Base | `canvas`, `sidebar`, `panel`, `surface` |
| Interaction | `panel-hover`, `surface-hover`, `accent`, `accent-pressed`, `accent-muted` |
| Text | `foreground`, `subtle`, `faint`, `accent-foreground` |
| Structure | `line`, `line-active`, `scrim` |
| Status | `danger`, `danger-muted`, `info`, `info-muted`, `warning`, `warning-muted` |
| Terminal defaults | `terminal`, `terminal-foreground`, `terminal-cursor`; independent of interface `dark` |

The selector provides **System default**, **Light** and **Dark**. `System default` uses `ColorScheme.unknown` so Slint follows host changes. Explicit selections update both Fluent standard widgets and Termera tokens. The preference is stored in the existing owner-scoped, versioned `SettingsDocument`; terminal palette, background and keybindings are preserved on a theme change. Existing high-contrast settings remain decodable; its dedicated native editor is still pending.

Measured normal-text contrast for foreground/subtle/faint/accent/danger against the canvas exceeds 4.5:1 in both themes. Disabled text is exempt from the normal-text target but disabled controls must remain identifiable and expose `accessible-enabled: false`.

## Type, spacing and shape

- UI font: platform default through Slint. Terminal: monospace. Do not bundle a competitor font.
- Hierarchy: caption 10, small body 11, body 12, label 13, page heading 16 logical px. No marketing-scale titles.
- Spacing scale: 2, 4, 6, 8, 12, 16, 24 px. Legacy `small-gap`, `gap` and `page-gap` alias the scale.
- Radius: 4 px controls/rows and 6 px panels/dialogs. Pills are reserved for genuinely compact status badges, not primary actions.
- Borders and spacing separate regions. No decorative drop shadows, gradients or glass effects.
- Icons: original 24×24 vector paths, 1.6 px stroke, normally rendered at 14/16/20 px. Do not use Emoji or Unicode glyphs as product icons.

## Components and states

| Component | Required behaviour |
|---|---|
| `AppButton` | Default/primary/ghost/danger; hover, pressed, focused, selected, disabled; optional icon; dense desktop and 48 dp compact variants; accessible default action |
| `NavItem` | Selected surface and check icon or outline, keyboard activation, visible focus, icon-only accessible name in compact mode |
| `ConnectionCard` (dense row) | Protocol, name, account, tags, endpoint, state; selection separate from activation; Enter/double-click opens a terminal; right-click opens the host menu; favourites appear on hover or when set |
| `ProtocolBadge` | Text protocol plus restrained semantic tint; colour is not the sole protocol identifier |
| `EmptyState` | One message and one action; no fake secondary navigation |
| `AppIcon` | Original line paths only; accessible meaning supplied by the owning control |
| Standard `LineEdit`, `ComboBox`, `CheckBox`, `ScrollView`, `TextEdit` | Fluent light/system/dark palette, accessible labels, focus and platform editing behaviour |
| `SettingComboRow` | Shared label + selector; horizontal on desktop, stacked in compact layouts so Fluent's 160 px minimum cannot force overflow |
| `Files dock` | Reuses `FileWorkspace` single-pane, right side, docked chrome; icon-only actions with accessible names; collapses rather than shrinking the terminal below its minimum |
| `Host context menu` | Compact, window-bounded menu with Open terminal/files, Favorite, Copy address, Edit and Delete; destructive action separated and marked; Escape and outside click close it |
| `Toast` | 32px status pill above the status line for save/delete/favourite/copy outcomes; no modal interruption |
| Dialog/notice | Existing confirmation and inline error surfaces; target and recovery action required. A general dialog manager is not introduced until another workflow needs it |

Every interactive component supports keyboard focus. Hit targets may be visually dense on desktop but compact/touch mode uses 48 dp. Menus, tree rows and transfer-task rows should be extracted only when the corresponding functional workflow is implemented.

## Text, accessibility and localization

- All user-visible labels use `ShellStrings`/shared Fluent catalogs. Brand names, protocols, paths, identifiers and shortcuts are data, not translated prose.
- Layouts use stretch/minimum widths, elision or wrapping. Test English, Simplified Chinese, Traditional Chinese, Japanese and pseudo-localization; do not size a control from one translation.
- Errors pair text with colour. Active connection rows include a textual state on desktop and a shape in compact mode.
- Terminal capture has a visible release action and `Ctrl+Alt+Home`; command palette focus returns to its actual invoker.
- Settings scroll when legal content or a short window exceeds available height.

## Delivery rule

A component or menu is added only with a real application-service path, cancellation/error behaviour and tests. Group trees, favourites, authentication editors, host-key warnings, tab drag sorting, context menus, terminal theme editing and attached SFTP docking remain specified follow-ups until their data and interaction paths exist.
