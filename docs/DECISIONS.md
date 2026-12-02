# Architecture decisions

This document records decisions and their status. A decision marked "accepted" is the current direction; validation may refine implementation details without changing the product goal.

## ADR-001: Rust as the application and business-logic language

**Status:** Accepted

Rust is the long-term language for session management, protocol adapters, persistence, security, AI/MCP, and the server. No permanent Go backend is planned.

**Rationale:** Fine-grained resource ownership, no tracing garbage collector, memory-safe concurrency, and one shared core across native and Web deployments.

## ADR-002: Slint for native UI

**Status:** Accepted, subject to platform and licensing validation

Slint is the native UI framework for desktop and Android. It avoids a WebView application shell and provides a cross-platform declarative UI model.

Before production adoption, validate required widgets, accessibility, CJK text input/IME, drag-and-drop, window management, GPU fallbacks, Android integration, and the applicable license.

### Licensing decision required in M0

Slint publishes GPLv3, Royalty-Free Desktop/Mobile/Web, and paid commercial licensing options. The Royalty-Free license requires the prescribed Slint attribution (AboutSlint widget or public attribution badge) and excludes embedded systems. The pricing page also states that individual users involved in design, development, or testing need a license. Before adoption, obtain written clarification from Slint on how this applies to Termera's contributors, CI, external PR authors, and the Royalty-Free route. Record the chosen license, required notices, and developer-seat interpretation.

Official references:
- https://github.com/slint-ui/slint/blob/master/LICENSE.md
- https://slint.dev/agreements/slint-royalty-free-license.pdf
- https://slint.dev/pricing

## ADR-003: Separate Svelte Web client

**Status:** Accepted

The Web client is a separate Svelte application consuming the shared Rust service API. Do not force the native UI to compile into the browser or duplicate business logic.

## ADR-004: Ghostty libghostty-vt as terminal state engine

**Status:** Accepted for technical validation; production adoption conditional

Use a small, version-pinned adapter around libghostty-vt. The current upstream release is 1.0.2 (2026-11-24), MIT licensed, and the C ABI is stable across 1.x releases from 1.0. This removes the earlier concern that the released C ABI is still experimental; it does not remove the need to validate behavior and platform packaging.

M0 must validate required escape sequences, image protocols, Unicode, keyboard modes, clipboard, search, selection, shell integration, scrollback, recording, snapshot compatibility, and platform packaging. Keep a fallback option until the acceptance matrix passes.

Packaging constraints to account for:
- Linux has no official prebuilt package; build from source.
- The documented build requires a pinned Zig 0.17 toolchain.
- Windows x86_64 and ARM64 archives exist, but upstream notes that the ARM64 archive is built but not run at release.
- macOS ships an XCFramework; Android is listed as a supported/tested target, but Termera must prove its own build and runtime integration.
- Verify release signatures/checksums and pin a tagged release; never ship the moving tip build.

Official references:
- https://lib.ghostty.org/vt/
- https://lib.ghostty.org/vt/stability.html
- https://lib.ghostty.org/vt/installing.html
- https://lib.ghostty.org/vt/release-notes.html

## ADR-005: Tokio for asynchronous services

**Status:** Accepted

Tokio is the default async runtime for network sessions, server APIs, streaming, and background operations. Avoid blocking the async executor; use bounded blocking pools for unavoidable blocking APIs.

## ADR-006: SQLite for local persistence

**Status:** Accepted, implementation details pending

SQLite stores non-secret application data and versioned configuration. Secret values are held through platform secure storage or an encrypted vault with a documented key lifecycle.

## ADR-007: Native-first desktop and Android; server-backed Web

**Status:** Accepted

Desktop and Android use Slint. Docker Web uses Svelte and the shared Rust service layer. iOS and HarmonyOS remain future platform evaluations.

## ADR-008: Independent product design

**Status:** Accepted

Termera will establish its own information architecture, visual language, navigation, workflows, and component system. The reference application supplies capability requirements only.

## ADR-009: M0 is an evidence gate, not a demo milestone

**Status:** Accepted

M0 must produce reproducible build, licensing, platform, terminal, rendering, and performance evidence. A prototype that merely launches is not sufficient. Any unresolved critical blocker requires an explicit scope or architecture decision before M1.


## ADR-010: Shared internationalization and environment-aware locale selection

**Status:** Accepted

Termera uses BCP 47 locale identifiers and a shared locale service for native and Web clients. Resolution order is explicit user preference, native OS/browser preferred language list, then English. Users can select System default or a specific locale, and changes apply immediately.

Chinese locale matching must distinguish Simplified and Traditional scripts. Language is never inferred from IP/geolocation. UI translations use one canonical source with reproducible Rust/Slint and Svelte adapters. Initial complete UI locales are English and Simplified Chinese; the architecture supports additional locales.

Terminal output, remote host data, SQL content, paths, identifiers, and user-generated data are not automatically translated.

The translation resource format/toolchain is selected during #24 after a short compatibility proof against Slint and Svelte; it must not result in manually maintained duplicate translation catalogs.


## ADR-011: Apache-2.0 source license with Slint Royalty-free application license

**Status:** Accepted by repository owner; Slint written confirmation required before adding LICENSE or distributing builds

Recommendation:
- License Termera's own source code under Apache-2.0.
- Use Slint's Royalty-free Desktop, Mobile, and Web Applications License for distributed native and Web applications, with the attribution required by that license.
- Maintain third-party notices and a dependency/license inventory.

Rationale:
- Apache-2.0 is permissive, includes an express patent grant, and is suitable for downstream integrations.
- Slint's GPLv3 route requires distributed application binaries to be GPLv3. That would constrain the intended permissive distribution model.
- Slint's Royalty-free route is explicitly available for desktop, mobile, and Web applications, permits open-source or proprietary application source, and requires Slint attribution. Embedded systems are excluded and are not currently a target.

Before adding LICENSE:
1. Obtain written Slint clarification for the exact distribution model and the pricing page's individual-user licensing language (developers, designers, testers, external contributors, and CI).
2. Confirm required attribution placement for native and Web builds.
3. Complete the dependency inventory and review transitive/native dependencies and assets.
4. Confirm embedded deployment is not in scope under this license.

If Royalty-free terms are not acceptable, either distribute Termera under GPL-3.0-only with Slint GPLv3, or acquire a suitable commercial Slint license. Revisit the framework only if neither route is acceptable.

This is a technical licensing recommendation, not legal advice. The repository owner must approve the final license.

References:
- https://slint.dev/faqs
- https://github.com/slint-ui/slint/blob/master/LICENSE.md
- https://slint.dev/pricing
- https://www.apache.org/licenses/GPL-compatibility

## ADR-012: Platform-specific capability matrix

**Status:** Accepted

Termera targets Windows, macOS, Linux, Android, and server-backed Web, but individual capabilities are not assumed to be universally available. The platform capability matrix is authoritative for intended support and must be updated with evidence from technical proofs and implementation tests.
