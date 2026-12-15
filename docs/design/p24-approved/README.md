# P24 approved UI reference

Review baseline for [#94](https://github.com/sagehou/termera/issues/94). Approved to implement on 15 December 2026. This is an **offline prototype and visual reference, not the implemented application**. Download [workspace-preview.html](workspace-preview.html) and open it in a browser; it has no external dependencies and uses only synthetic data.

## Visual and interaction priorities

1. **Left:** saved hosts. The single Settings entry is at the bottom-left and opens an independent page. [Settings page](settings-page.png) illustrates the categories; the entry was subsequently moved to the bottom-left in the approved combined preview. Live controls must be backed by real settings, not merely present in this mock.
2. **Center:** real work stays visible in the terminal. Do not add an extra permanent row for files, transfer or account status. Desktop allows session tabs. Android uses one compact session header, no persistent row of tabs or “Connected,” and must respect OS keyboard insets and input composition.
3. **Right:** the Files, Transfers and AI views share a resizable rounded dock. They must not open as full-window overlays. A file conflict, AI attachment inspection and approval stay in the dock. Existing terminal and file task lifetimes are not tied to what is visible.
4. **AI:** multiple simultaneous AI chat tabs, each with independent draft, model, selected context and history. Bind to the exact SSH instance, not host label. Two sessions on the same host remain distinct. Only explicit rebind can change the target. Show or switch to the bound terminal before inserting; never execute a command because a model suggested it.
5. **Geometry:** full corner radii and clearance around both side panels and sub-panels. Use palette, type and dimension choices as a reference, not a reason to swap or break native IME, system dialogs or keyboard focus.

## Screens

- [Approved desktop workspace and AI tabs](workspace-desktop.png)
- [Files dock](files-dock.png)
- [Inline file conflict](file-conflict-dock.png)
- [Dedicated Settings page](settings-page.png)

The desktop screenshot and interactive preview are the authoritative version for the single Settings entry placement and per-SSH AI binding. The file/conflict/settings frames come from the immediately preceding mock and illustrate their flows rather than superseding those two decisions. Actual implementation steps and acceptance live in #94. Never include secrets, real hostnames or private output in visual fixtures.
