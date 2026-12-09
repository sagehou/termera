# Agent and contributor guidance

## Project rules

- Termera is an independent product. Do not copy another application's UI, branding, text, assets, or source code.
- Rust is the long-term application and business-logic language. Do not add Go as a permanent backend.
- Keep the core independent of Slint and Svelte. UI layers consume stable application services and domain types.
- Slint is the native UI for desktop and Android. Svelte is a separate Web client.
- Ghostty `libghostty-vt` is a candidate terminal state engine, not a complete terminal product. Validate required protocols and own the rendering/input integration.
- Never claim feature parity until the relevant acceptance tests pass on the target platforms.
- Prefer small, testable Rust crates and explicit capability interfaces over a monolith.
- Do not store secrets in plaintext. Do not log credentials, private keys, tokens, database passwords, or terminal content by default.
- Every network operation needs cancellation, timeout policy, and clear error mapping.
- Every long-lived task must be independent of a view's lifetime and have explicit shutdown semantics.
- Do not add dependencies before reviewing maintenance, license, platform support, and security posture.
- Use caret requirements for direct dependencies and let `Cargo.lock` pin the reviewed set. Prefer the latest stable release and never pin a pre-release or vendor a crate. See ADR-014.
- Termera source files use SPDX identifier `GPL-3.0-only` unless an explicit documented exception applies.
- Preserve all third-party licenses and notices; never assume every dependency is GPL-3.0-only.
- Before distributing binaries, provide the Corresponding Source as required by GPLv3 and include the required legal notices in interactive UIs.

## Workflow

1. Read the relevant product, architecture, decision, and parity documents.
2. Follow the P-number priorities and hard prerequisites in the [execution order](docs/EXECUTION_ORDER.md).
3. Add tests with every implementation change.
4. Run formatting, linting, unit tests, and platform-specific checks in GitHub Actions.
5. Update docs and the feature parity matrix when behavior or support changes.
6. Keep pull requests focused and link the issue they implement.

### Local checks

Install Rust with [rustup](https://rustup.rs/) and use a native linker and C compiler for your host. Linux builds need the development files for the system D-Bus library (`libdbus-1-dev` on Debian and Ubuntu). From the repository root, rustup selects the release, rustfmt, and Clippy specified in `rust-toolchain.toml`. Run the same checks as CI.

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

With Python 3, check the dependency graph, the locale catalogs and the third-party notices, with their policy tests.

```sh
python3 -B tools/check_workspace.py
python3 -B tools/check_locales.py
python3 -B tools/check_notices.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
python3 -B -m unittest discover -s scripts/test-build
```

`check_notices.py` resolves the release targets from `Cargo.lock` through `cargo metadata`, so it reads the registry cache but never builds. After changing a dependency, regenerate the inventory with `python3 -B tools/check_notices.py --write` and review the diff; an unreviewed license expression fails the check on purpose.

## UI and performance

- Avoid WebView in native application windows except for explicitly isolated compatibility surfaces where no practical native option exists.
- Use virtualized lists/tables for unbounded data.
- Avoid polling when event-driven updates are possible.
- Bound terminal scrollback, log buffers, query results, AI context, and caches.
- Measure the whole application process tree and GPU/native allocations, not only Rust heap usage.
- Never trade away protocol correctness, security, accessibility, or usability for a benchmark number.

## Compatibility

- Treat Windows, macOS, Linux, and Android as explicit build/test targets.
- Web deployment is a separate client using the shared Rust service layer.
- Platform-specific functionality must be capability-gated and documented rather than silently stubbed.
