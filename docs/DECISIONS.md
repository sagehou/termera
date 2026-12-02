# Architecture decisions

This document records decisions and their status. A decision marked "accepted" is the current direction; validation may refine implementation details without changing the product goal.

## ADR-001: Rust as the application and business-logic language

**Status:** Accepted

Rust is the long-term language for session management, protocol adapters, persistence, security, AI/MCP, and the server. No permanent Go backend is planned.

**Rationale:** Fine-grained resource ownership, no tracing garbage collector, memory-safe concurrency, and one shared core across native and Web deployments.

## ADR-002: Slint for native UI

**Status:** Accepted, subject to platform and licensing validation

Slint is the native UI framework for desktop and Android. It avoids a WebView application shell and provides a cross-platform declarative UI model.

Before shipping, validate required widgets, accessibility, text input/IME, drag-and-drop, window management, GPU fallbacks, Android integration, and the applicable commercial/open-source license terms.

## ADR-003: Separate Svelte Web client

**Status:** Accepted

The Web client is a separate Svelte application consuming the shared Rust service API. Do not force the native UI to compile into the browser or duplicate business logic.

## ADR-004: Ghostty libghostty-vt as terminal state engine

**Status:** Accepted for technical validation; production adoption conditional

Use a small, version-pinned adapter around libghostty-vt. Validate required escape sequences, image protocols, Unicode, IME, keyboard modes, clipboard, search, selection, shell integration, scrollback, recording, and platform packaging. Keep a fallback option until the acceptance matrix passes.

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
