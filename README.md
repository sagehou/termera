# Termera

**A cross-platform infrastructure workstation.**

Termera brings remote access, terminals, file transfer, databases, containers, infrastructure operations, and AI-assisted workflows into one native workspace.

The project is a clean-room product implementation. Existing products are used as feature references only; Termera will have its own information architecture, interaction model, visual language, and implementation.

> Status: architecture and technical validation. Not production-ready.

## Product goals

- Native, resource-efficient desktop and mobile applications.
- A shared Rust core for sessions, protocols, storage, security, automation, and integrations.
- A purpose-designed Slint interface for desktop and Android.
- A separate Svelte web client backed by the same Rust service layer.
- Full feature coverage for the published uniTerm capability set, subject to explicit compatibility validation.
- Strong local-first security, predictable resource use, and reliable long-running sessions.
- Environment-aware internationalization with automatic OS/browser language detection, persistent user override, and runtime language switching.

## Technology direction

| Area | Direction |
|---|---|
| Core language | Rust |
| Native UI | Slint |
| Terminal state engine | Ghostty `libghostty-vt` through a small, audited C-ABI adapter |
| Async runtime | Tokio |
| Web client | Svelte + TypeScript |
| Web/server API | Rust service with HTTP and WebSocket interfaces |
| Local persistence | SQLite, with encrypted secret handling |
| CI | GitHub Actions |

The terminal engine and terminal renderer are separate concerns: `libghostty-vt` maintains terminal state; Termera owns the Slint rendering, input, selection, and workspace integration.

## Target platforms

- Windows (x64 / ARM64)
- macOS (Apple Silicon / Intel)
- Linux (x64 / ARM64)
- Android
- Docker-hosted Web deployment

iOS and HarmonyOS are future evaluation targets, not initial parity commitments.

## Documentation

- [Product definition and scope](docs/PRODUCT.md)
- [License strategy](docs/LICENSE_STRATEGY.md)
- [Platform capability matrix](docs/PLATFORM_CAPABILITIES.md)
- [Workspace and interaction specification](docs/PRODUCT_UX.md)
- [UI redesign standard and acceptance checklist](docs/design/UI_STANDARD.md)
- [Localization and locale architecture](docs/PRODUCT.md#internationalization-and-language-behavior)
- [Architecture](docs/ARCHITECTURE.md)
- [Web service deployment](docs/WEB_SERVICE.md)
- [Shared Rust service and API contract](docs/CORE_API.md)
- [Feature parity matrix](docs/FEATURE_PARITY.md)
- [Database providers](docs/DATABASES.md)
- [Architecture decisions](docs/DECISIONS.md)
- [Roadmap](docs/ROADMAP.md)
- [Execution order and dependencies](docs/EXECUTION_ORDER.md)
- [Performance and quality gates](docs/QUALITY.md)
- [Release procedure](docs/RELEASE.md)
- [Third-party notices](THIRD_PARTY_NOTICES.md)
- [Agent and contributor guidance](AGENTS.md)

## Development status

M0 establishes a reproducible Rust build and collects evidence for the native UI, terminal engine, cross-platform packaging, licensing, and performance. UI-independent core development can begin as soon as the toolchain baseline is available.

Start with the [local contributor checks](AGENTS.md#local-checks). The [execution order](docs/EXECUTION_ORDER.md) lists the P-number priority and hard prerequisites for each GitHub issue. P01 engineering bootstrap and P10B product UX start together.

## License

Termera is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See the [LICENSE](LICENSE) file and the generated [third-party notices](THIRD_PARTY_NOTICES.md).

Slint is used under its GPLv3 licensing option. Third-party dependencies, fonts, icons, and other assets retain their own licenses and notices; compatibility and attribution are reviewed in [LICENSE_STRATEGY.md](docs/LICENSE_STRATEGY.md) and issue [#2](https://github.com/sagehou/termera/issues/2). No release has been published; [RELEASE.md](docs/RELEASE.md) records what a distribution must carry.
