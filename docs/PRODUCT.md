# Product definition

## Product

Termera is a cross-platform infrastructure workstation for engineers and operators. It unifies remote access, terminals, file operations, remote desktops, databases, containers, Kubernetes, network tools, monitoring, and AI-assisted operations.

It is not merely an SSH client and is not a visual clone of any existing product.

## Internationalization and language behavior

- The application is localized from the first user-facing screen, including onboarding, menus, settings, dialogs, notifications, validation, accessibility labels, and errors.
- On first launch, use the operating system's preferred language list on native clients and the browser's preferred language list on Web.
- Locale resolution order: explicit user choice > system/browser preferred languages > English fallback.
- Provide a visible language setting with a `System default` option. An explicit choice persists and overrides environment detection; choosing System default clears the override and re-detects the environment.
- Apply language changes immediately without restarting the application.
- Use BCP 47 language tags and script-aware matching. Do not infer language from IP address or geolocation.
- Initial complete UI locales: English and Simplified Chinese. The architecture must support adding Traditional Chinese, Japanese, Korean, German, French, Spanish, Portuguese, and Russian without redesign.
- Never translate terminal output, remote host messages, SQL results/errors, command text, paths, connection names, or other user/server data automatically.

## Platform scope

Windows x64 is the lead desktop workstation. Docker Web is a complete remote workstation with server-enforced user isolation on Linux. Android ARM64 is a mobile companion for connection management, SSH, recovery, SFTP and AI. Preserve macOS, Linux desktop and Windows ARM64 compatibility without making their distribution or devices P24 gates. iOS has no scheduled development.

The [platform matrix](PLATFORM_CAPABILITIES.md) defines the release minimum. The [integration audit](FEATURE_PARITY.md#p24-integration-audit) records what exists. Share Rust services and provider capabilities across independent interfaces. Expose only operations supported for the target, permissions and current session.

## Product principles

1. **One workspace, many operational contexts.** Users can move between connections, terminals, files, databases, infrastructure resources, and AI assistance without juggling unrelated tools.
2. **Native-first.** Desktop and mobile interfaces use native rendering, not a browser runtime as the application shell.
3. **Local-first security.** Connection definitions and user data remain under user control. Secrets use platform secure storage where available.
4. **Predictable resource use.** Long-running sessions, terminal buffers, logs, query results, and caches have explicit limits and lifecycles.
5. **Operational safety.** Destructive actions are visible, auditable, and protected by configurable confirmation policies.
6. **Extensible protocols.** Protocol implementations sit behind capability interfaces and do not leak UI assumptions into the core.
7. **Consistent cross-platform behavior.** Shared domain behavior with platform-specific adapters where necessary.

## Primary users

- System administrators and infrastructure engineers.
- Developers working across remote hosts and environments.
- Database and container operators.
- Platform engineers using Kubernetes and cloud services.
- Engineers using AI agents to assist with operational workflows.

## Product areas

- Connection and credential management.
- Terminal sessions and multi-pane workspaces.
- File browsing and transfer.
- Remote desktop.
- Database clients.
- Container and Kubernetes management.
- Host monitoring and network toolbox.
- AI assistant, tool execution, Skills, and MCP.
- Secure sync, import/export, themes, localization, and automation.

## Non-goals

- Copying the layout, visual design, wording, icons, or interaction details of uniTerm or any other application.
- Building a general-purpose web browser.
- Bundling database servers, SSH servers, or cloud infrastructure.
- Running privileged or destructive operations without explicit user policy.
- Promising feature parity for platforms or protocols before technical validation.

## Success criteria

- Every P0 workflow passes on its named target with linked evidence. Later targets remain visible without a support claim.
- Core sessions remain stable when views are switched, hidden, or destroyed.
- Resource budgets follow repeatable measurements on each target under the [quality protocol](QUALITY.md).
- Desktop and Android use the shared Rust core.
- Web uses the same domain services without sharing native UI rendering code.
- Upgrade and recovery preserve data. Test import/export before advertising any format.
