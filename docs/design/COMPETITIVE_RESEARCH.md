# Competitive UI research

Research date: 2026-12-09. This document records observed interface patterns, not a feature-parity or licence claim. Reference screenshots and videos were inspected outside the source tree; no competitor asset, icon, colour palette, text, or source code is shipped by Termera.

## Evidence reviewed

| Product | Primary evidence | Source revision / limitation |
|---|---|---|
| uniTerm | [Official site](https://uniterm.net/), [product guide](https://uniterm.net/guide/zh/introduction), dark/light **New connection**, **Workspace**, **SFTP**, terminal and settings screenshots, and the [public source repository](https://github.com/ys-ll/uniterm) | Source snapshot `acbb8cb9b801adda981c11488d10d19741b627c4`. Screenshots were read directly from the official site and `docs/imgs`, not inferred from the feature list. |
| Motty | [Repository README](https://github.com/t8y2/motty), real-session `readme-hero`, host-list, light SFTP, transfer, monitor and terminal-colour screenshots, documentation and accessible source | Source snapshot `63275f0c4b25168ffa66c3c422bfa333f5e8c767`. The README explicitly captions these as real sessions. |
| Termius | [Official site](https://termius.com/), desktop host screenshot, cross-device imagery, [official documentation](https://docs.termius.com/) and its desktop/mobile screenshots, plus the public home-page video | The downloaded home-page video contains motion-background material rather than a legible product walkthrough, so it is not used as UI evidence. No closed-source implementation was inspected. |

## uniTerm

### Observed strengths

- The connection dialog separates resource families, exposes common SSH fields first, and keeps **Advanced** collapsed. SSH authentication choices and save/connect variants are visible without leaving the dialog.
- Workspace screenshots show terminal splits with their own target headers and a contextual side panel. Public documentation describes drag-based split arrangement and resizable panel edges.
- Terminal and AI/file tools retain the session target, which makes cross-tool workflows understandable.
- Dark and light variants are part of the product rather than a simple inversion.

### Weaknesses and risks

- Several tool strips, small icon buttons and panel headings compete with terminal rows, especially in the AI split screenshot.
- The connection dialog presents many protocols and authentication choices at once. This is powerful but can make a routine SSH connection feel like an administration console.
- Card-based resource launchers are useful for a small dashboard but do not scale as well as rows or a tree for hundreds of hosts.
- Feature breadth can obscure the distinction between global, tab and pane actions.

### Fit for Termera

Adopt progressive disclosure, explicit host trust/authentication grouping, target-aware splits and resizable auxiliary panels. Do not reproduce its dialog structure, blue accent, iconography or panel styling. Do not keep every integration visible beside the terminal.

## Motty

### Observed strengths

- Real-session screenshots demonstrate compact native desktop density: terminal, SFTP and assistant share a window without navigating away from the session.
- The host screen combines groups, account, endpoint, tags and connection state in rows. It supports both scanning and selection.
- The command palette and documented shortcuts make tabs, splits, SFTP and forwarding reachable without a mouse.
- Light SFTP and terminal-colour settings show that interface appearance and terminal colour schemes are related but distinct concerns.
- Transfer and monitor examples preserve concrete targets, progress and status instead of relying on decorative dashboard cards.

### Weaknesses and risks

- Simultaneously docked file and assistant panels leave a comparatively narrow terminal at the reference window size.
- Large numbers of small, unlabeled toolbar icons depend on prior knowledge or tooltips.
- Group colour washes and many host icons can increase visual noise in a large inventory.
- Its broad navigation model would add empty destinations if copied before Termera's corresponding service paths exist.

### Fit for Termera

Adopt dense grouped rows, current-target SFTP, keyboard commands, cancellable transfers and independent terminal palettes. Auxiliary panels must default to hidden and be collapsible. Do not permanently dock AI/monitoring or copy Motty's branding, purple colour accents, icons or source.

## Termius

### Observed strengths

- Official host screenshots show a clear distinction between global navigation, groups, host inventory and workspace actions.
- Names, accounts, tags and group counts establish a useful information hierarchy. Search and filters are visually prominent.
- Desktop and mobile documentation uses the same concepts while changing navigation and content density for the device.
- Settings and host creation favour recognizable forms and progressive disclosure over exposing every SSH option at once.

### Weaknesses and risks

- Large host/group cards and operating-system icons consume substantial space and are inefficient for very large inventories.
- Prominent rounded surfaces and generous spacing suit discovery but are less suitable for a dense, long-running operations terminal.
- Team/vault collaboration controls are important to Termius but are not a reason to introduce unavailable Termera workflows.

### Fit for Termera

Adopt its information hierarchy, restrained grouping, cross-platform conceptual consistency and progressive disclosure. Use dense rows instead of its cards. Do not copy its purple palette, brand assets, host icons, navigation labels or exact layouts.

## Resulting original design direction

Termera uses a **single workbench with an on-demand context panel**, not a permanent three-column dashboard:

1. Global navigation owns Connections, Workspace, Files, Activity and Settings. Hosts are grouped by persisted group metadata with protocol and recent filters, not by decorative colour blocks.
2. The terminal owns the remaining area. Its tab strip carries session actions; there is no duplicate Workspace page heading during active terminal work.
3. Hosts use searchable rows now and a grouped tree when group data is implemented. Selection is distinct from activation; Enter or double-click opens the default terminal.
4. Files open for the active target in a collapsible 340px dock beside the terminal, with icon actions and no redundant pane chrome. Credentials still open the full Files surface; transfers continue independently of view lifetime.
5. Global commands are searchable. Pane actions remain in the pane/workspace strip. Destructive actions name their target. Connection filters cover protocol and recents until groups/tags are modelled.
6. Neutral slate surfaces and a restrained teal focus/accent colour form Termera's own visual identity. Interface themes never rewrite terminal ANSI colours.

See [DESIGN_SYSTEM.md](DESIGN_SYSTEM.md) for binding layout and token rules and [UI_AUDIT.md](UI_AUDIT.md) for the implementation boundary.
