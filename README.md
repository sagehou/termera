# Termera

**A cross-platform infrastructure workstation.**

Termera is building a native Windows workstation, an Android operations companion and an independent Docker-hosted Web workstation on a shared Rust core.

> **Not production-ready.** P24 [#79](https://github.com/sagehou/termera/issues/79) tracks the first production release. [Main audit](docs/evidence/p24/README.md) · [Feature status](docs/FEATURE_PARITY.md)

## Product goals

- Native, resource-efficient desktop and mobile applications.
- A shared Rust core for sessions, protocols, storage, security, automation, and integrations.
- A purpose-designed Slint interface for desktop and Android.
- A separate Svelte web client backed by the same Rust service layer.
- Independent design and evidence-backed support for each workflow.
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

1. **Windows x64** leads delivery with native terminals, files, data, infrastructure, monitoring and AI.
2. **Docker Web** provides a multi-user remote workstation on Linux with independent browser workflows.
3. **Android ARM64** prioritizes touch-first SSH, reconnect, scoped SFTP and AI assistance.

macOS, Linux desktop and Windows ARM64 retain compatibility paths outside the release gate. iOS and HarmonyOS remain future evaluations.

## Documentation

- [Product definition and scope](docs/PRODUCT.md)
- [License strategy](docs/LICENSE_STRATEGY.md)
- [Platform capability matrix](docs/PLATFORM_CAPABILITIES.md)
- [Workspace and interaction specification](docs/PRODUCT_UX.md)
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

The candidate has a Slint shell, integrated desktop file operations, [Android SSH and scoped SFTP transfers](docs/FILES.md#android-scoped-browsing) and a [Docker Web client](docs/WEB_SERVICE.md) with personal profiles for approved SSH destinations, tenant permissions, interactive terminals and SFTP transfers limited to 4 MiB per file. The Windows terminal build connects saved SSH profiles and runs PowerShell and CMD through ConPTY. [Windows acceptance](docs/evidence/p24/README.md#p24b-windows-workstation) remains open. Database, infrastructure and AI services still need product views. [Evaluation builds](docs/RELEASE.md#test-builds) are for testing only.

Start with [contributor checks](AGENTS.md#local-checks) and the [P24 dependency map](docs/EXECUTION_ORDER.md).

## License

Termera is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See the [LICENSE](LICENSE) file and the generated [third-party notices](THIRD_PARTY_NOTICES.md).

Slint is used under its GPLv3 licensing option. Third-party dependencies, fonts, icons, and other assets retain their own licenses and notices; compatibility and attribution are reviewed in [LICENSE_STRATEGY.md](docs/LICENSE_STRATEGY.md) and issue [#2](https://github.com/sagehou/termera/issues/2). No release has been published; [RELEASE.md](docs/RELEASE.md) records what a distribution must carry.
