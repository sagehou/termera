# SPDX-License-Identifier: GPL-3.0-only

"""Validate Cargo dependency boundaries, including optional and target-specific edges."""

import json
from pathlib import Path
import subprocess


ADAPTERS = {"ai", "containers", "databases", "files", "i18n", "ops", "protocols", "remote", "security", "session", "settings", "storage", "sync", "terminal"}
BOUNDARIES = {
    "ai": {"domain"},
    "containers": {"domain", "security"},
    "core": {"domain"},
    "databases": {"domain", "security"},
    "domain": set(),
    "files": {"domain"},
    "i18n": {"domain"},
    "native": {"core", "domain"} | ADAPTERS,
    "ops": {"domain"},
    "protocols": {"domain", "security", "session"},
    "remote": {"domain"},
    "security": {"domain"},
    "server": {"core", "domain"} | ADAPTERS,
    "session": {"domain"},
    "settings": {"domain"},
    "storage": {"domain", "security", "settings"},
    "sync": {"domain", "protocols", "security", "storage"},
    "terminal": {"domain", "session"},
    "test-fixtures": {"domain", "terminal"},
}
FOUNDATIONS = {
    "core": set(),
    "domain": set(),
    "session": {"tokio", "tokio-util"},
}
UI_OR_ENGINE = ("slint", "i-slint", "svelte", "ghostty", "libghostty")


def layer(package):
    return package["name"].removeprefix("termera-")


def violations(metadata):
    packages = {package["id"]: package for package in metadata["packages"]}
    members = {pid: packages[pid] for pid in metadata["workspace_members"]}
    member_layers = {layer(package) for package in members.values()}
    for missing in sorted(BOUNDARIES.keys() - member_layers):
        yield f"Missing workspace crate termera-{missing}"
    for package in members.values():
        source = layer(package)
        if package["name"] != f"termera-{source}" or source not in BOUNDARIES:
            yield f"Workspace crate {package['name']} needs a dependency boundary"
            continue

        # Inspect manifest declarations even if a feature has no enabled route.
        for dep in package["dependencies"]:
            if source in FOUNDATIONS and dep["source"] is not None:
                if dep["name"] not in FOUNDATIONS[source] or not dep["source"].startswith("registry+"):
                    yield f"{package['name']} cannot use external dependency {dep['name']}"

    nodes = {node["id"]: node["deps"] for node in metadata["resolve"]["nodes"]}
    for pid, package in members.items():
        source = layer(package)
        if source not in BOUNDARIES:
            continue
        for edge in nodes[pid]:
            target = packages[edge["pkg"]]
            if target["source"] is not None:
                continue
            dev_only = all(kind["kind"] == "dev" for kind in edge["dep_kinds"])
            target_layer = layer(target)
            allowed = target_layer in BOUNDARIES[source] or (
                dev_only and (source == "test-fixtures" or target_layer == "test-fixtures")
            )
            if target["id"] not in members or not allowed:
                yield f"{package['name']} cannot depend on {target['name']}"

    for pid, package in members.items():
        if layer(package) not in FOUNDATIONS:
            continue
        pending = [pid]
        visited = set()
        while pending:
            node = pending.pop()
            if node in visited:
                continue
            visited.add(node)
            candidate = packages[node]
            name = candidate["name"].lower()
            if name.startswith(UI_OR_ENGINE) or (candidate["source"] is None and node not in members):
                yield f"{package['name']} resolves forbidden dependency {candidate['name']}"
            pending.extend(
                edge["pkg"] for edge in nodes[node]
                if any(kind["kind"] != "dev" for kind in edge["dep_kinds"])
            )


def main():
    root = Path(__file__).resolve().parents[1]
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--all-features", "--format-version", "1"],
        cwd=root,
        timeout=60,
    )
    errors = list(violations(json.loads(metadata)))
    if errors:
        raise SystemExit("\n".join(errors))
    print("Workspace dependency boundaries passed")


if __name__ == "__main__":
    main()
