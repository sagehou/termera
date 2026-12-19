# Workspace and interaction specification

## P24 interaction priorities

These are design requirements. Apply the [release scope](PLATFORM_CAPABILITIES.md) before enabling the broader interactions below.

- Windows leads with keyboard-driven panes, visible focus, shortcut conflict handling and stable scaling across monitors.
- Web starts with authenticated connections and server-owned activity. Keep account administration separate from resource actions. After reload distinguish a live session, an expired login and a stopped server session.
- Android opens one active target with a thumb-accessible session switcher and modifier bar. Keep composition visible above the keyboard. The SSH prompt scrolls when the keyboard limits its height. First use requires explicit fingerprint confirmation and each connection requires a new password. Surface reconnect, transfer progress and permission recovery without requiring a second pane.

## Navigation

| Destination | What the user can do |
|---|---|
| Connections | Group and search saved profiles, create or edit one, and choose a capability on the selected host or service. |
| Workspace | Work in tabs. Each tab contains one pane or a tree of horizontal and vertical splits. A pane shows a terminal, file browser, database, infrastructure resource, remote desktop or AI conversation. |
| Activity | Find active or detached sessions, transfers, queries and tool executions. Select an item to inspect its target, return to its pane, reattach, or cancel an operation that supports cancellation. |
| Settings | Manage credential references, language, shortcuts, providers and tool permissions. |

The **Commands** button is available from every destination. Search results distinguish actions, saved profiles and running sessions. Each result shows its target. Choosing a profile opens its available capabilities. Choosing a running session focuses an attached pane or reattaches a detached session. Resource actions operate on the focused pane and name the target when an action affects anything outside it.

In the Web dock a model change applies to the selected chat on the next Send. The terminal, other chats and unsent drafts stay in place.

The [desktop AI panel](NATIVE_SHELL.md#desktop-ai-chat) keeps its SSH target when the active tab changes. A complete single-line shell suggestion has a separate command card. Insertion requires the bound terminal and leaves the command in an editable draft. Users can preview, edit, discard or send a bounded excerpt of the active terminal once. Gateway settings offer temporary use, explicit storage, loading and confirmed removal. A pending turn, retained message or draft locks gateway changes.

Connection groups organize profiles. A profile describes the target and offers the capabilities that its providers report. A workspace pane can show a live session or a saved resource such as a file path, query draft or AI conversation. Activity lists live and recently completed work by owner and target.

## Connect and establish trust

1. Choose **Create connection**, select a protocol and enter the endpoint and optional group. Field errors remain next to the field. Select a credential from the secure store, or choose to provide one at connect time. Save the profile independently of network availability.
2. Select the saved profile and choose **Open terminal** or another available capability. While connecting, show the endpoint and **Cancel connection**. Cancellation leaves the saved profile available for another attempt.
3. On first SSH use, show the host, port, key type and fingerprint. Offer **Trust this key** and **Cancel connection**. A changed key stops the connection before authentication. The user can inspect both fingerprints and explicitly replace the saved key after independent verification.
4. On success, focus the new pane. On failure, keep the target visible and offer the action that resolves the cause, such as **Choose credential** or **Retry connection**. Editing a saved profile applies to future connections. Existing sessions retain their original target.
5. For import, preview the profiles, groups and naming conflicts before applying selected changes. For export, list the selected profiles and fields. Credentials require a separately selected encrypted export supported by the secure store.

## Tabs, panes and session ownership

| Action or event | Result |
|---|---|
| Split right / Split below | Choose a resource for the new pane. Cancel returns to the original layout. Each pane can be split again. Keyboard actions can move or resize panes. |
| Close pane / Close tab | Remove the selected views and detach their subscriptions. The session manager keeps live sessions in Activity. Closing the last pane removes its tab and returns focus to the adjacent tab or empty workspace. |
| Connection drops | Keep the pane and show the reconnect state, attempt limit and cancellation action. Resume an existing session when the protocol supports it. A fresh connection has its own session identity. Discard locally unsent input on transport loss. |
| End session | Identify the target and any other attached panes or dependent jobs. Confirm when other work is affected. The manager cancels reconnects, shuts down its transport, and updates every attached view. The saved profile remains available. |
| Restore layout | Restore pane positions and resource references. Reattach to live sessions owned by the current user. A closed session gets a **Connect** action. Layout data contains no terminal contents, credentials or queued commands. |
| Send to multiple sessions | Select eligible live sessions explicitly, review their names and the command, then choose **Send to selected sessions**. Report success or failure per target. Clear the selection when leaving broadcast mode. |

Quick commands open in a local draft addressed to the focused terminal. Send the draft when the user confirms. A remote command whose outcome is unknown after disconnection stays marked **Outcome unknown** in any associated operation record.

## Resource workflows

| Surface | Interaction and recovery |
|---|---|
| Files | Select source and destination in two panes, review paths and queue the transfer. Conflicts offer skip, rename or replace for the named item. Preview opens read-only. Confirm deletion or replacement with the affected paths and item count. Activity retains progress after navigation. Cancellation or failure lists completed, partial and pending items. Retry applies to selected unfinished items. |
| Databases | Choose a connection and schema, open a query pane, then run or cancel the query. Page through bounded results. Stage row edits by stable identity. Confirm the database, table and affected rows before applying destructive edits. When a provider cannot identify a row safely, keep its result read-only. Show transaction outcome or uncertainty after a timeout. |
| Containers and Kubernetes | Choose the runtime or cluster and namespace, then a resource. Logs open a bounded stream and Exec opens a session for that resource. Confirm removal or restart with the exact context and resource name. Keep per-resource outcomes for batch actions. Permission errors preserve the selection. |
| AI and MCP | Select a provider and explicitly attach context to a conversation. Review the tool, target, arguments and permission requested before approving an operation that requires consent. Denial returns to the conversation. Activity records the tool, target and outcome with secrets redacted. Enable or revoke an MCP server in Settings. |
| Remote desktop | Connect to the named host, choose fit or actual size, and explicitly capture input. Expose **Release input** and clipboard direction controls. Release capture on focus loss or disconnect. Reconnect to the same target after checking session ownership and permissions. |
| Monitoring and network tools | Choose the local or remote target. Confirm the interface and duration before starting a privileged capture. Before applying a firewall change, show the proposed rule, target and effect for confirmation. Activity records the outcome. A permission error retains the draft and offers the platform access step where available. |

## Client behavior

| Client | Layout and input |
|---|---|
| Windows, macOS, Linux | Keep keyboard focus visible when resizing or moving a window. Recalculate display scale on monitor changes and restore windows inside the available display. Every drag operation has a menu or keyboard equivalent. Use platform editing shortcuts and show their local names. |
| Android | Below 720 dp of available width, show one pane at a time with a pane switcher. At wider sizes, show the split layout when each pane meets its minimum size. Keep interactive touch targets at least 48 dp. Preserve the selected pane across rotation and keep the active input above the IME. Back dismisses the keyboard, overlay or active view in that order. After foregrounding, read session state from the manager. If Android ended the process, present the saved layout with explicit reconnect actions. Use the system file picker and request permissions at the point of use. |
| Docker-hosted Web | Navigation and reload recover only resources belonging to the authenticated user and tenant. Reauthenticate after expiry before reattaching. Uploads use a browser picker and downloads use browser delivery. Clipboard access follows browser permissions. Present server-side resources under their server identity. |

Target availability and restrictions are tracked per capability and platform. The Slint, terminal, remote-desktop and dependency proofs supply evidence for changes to those claims. [Platform capability matrix](PLATFORM_CAPABILITIES.md) · [Feature parity matrix](FEATURE_PARITY.md)

## Keyboard, accessibility and UI text

- **Commands** opens with `Ctrl+Shift+P` on Windows/Linux and `⌘⇧P` on macOS when focus is in application controls. Web always exposes the button and respects browser shortcuts. Arrow keys navigate results, Enter selects and Escape returns focus to the invoker.
- Terminal and remote-desktop panes advertise their input-capture mode. Offer a keyboard-reachable **Capture input** control and show the remappable release shortcut before capture. The default local release chord is `Ctrl+Alt+Home`. Returning focus to the pane toolbar restores normal Tab navigation. Forward committed IME text only once.
- Each action has an accessible name. Announce connection state and transfer completion to assistive technology. Keep progress announcements bounded. Pair color with text or an icon. Dialogs name the target and return focus on dismissal. Touch and keyboard users can reach the same contextual actions.
- Use the heading as the sole introduction to each page or module. Label buttons with their action. Put explanatory text in a closed `ⓘ` popover accessible by focus, touch and keyboard. Show required errors, affected targets and consent choices at the point of action. Put any disclaimer and update time once in the page footer.
- Each empty state has one sentence and one primary action. An empty Connections view shows “No saved connections.” and **Create connection**. An empty workspace shows “No open panes.” and **Open connection**.
- Apply the shared catalog manifest from the first screen. **System default** follows the OS or browser; incomplete catalogs fall back per message to the configured fallback locale. A language change preserves the active pane, work in progress and focus. Keep commands, paths, remote output and user names verbatim. [Locale behavior](I18N.md)

## States for asynchronous work

| State | User-visible behavior |
|---|---|
| Loading | Keep the selected target and show a progress indicator. Offer cancellation while work can be cancelled. |
| Offline | Keep saved metadata and work in progress available. Give the affected operation a reconnect or retry action. |
| Permission denied | Identify the requested capability and target. Offer the applicable system permission control, credential selection or return action. |
| Partial failure | Preserve successful results, show the status of each failed item, and scope retries to the user's selected items. |
| Timeout or unknown outcome | Show the last confirmed state. Offer a status refresh before repeating a write or destructive operation. |

See [native behavior](NATIVE_SHELL.md), [Web provisioning](WEB_SERVICE.md) and [P24 acceptance](QUALITY.md#release-gate) for implementation limits and device checks.
