# SPDX-License-Identifier: GPL-3.0-only

import unittest

from check_workspace import BOUNDARIES, violations


REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def graph():
    packages = [
        {"id": name, "name": f"termera-{name}", "source": None, "dependencies": []}
        for name in BOUNDARIES
    ]
    return {
        "packages": packages,
        "workspace_members": list(BOUNDARIES),
        "resolve": {"nodes": [{"id": name, "deps": []} for name in BOUNDARIES]},
    }


def edge(metadata, origin, target, kind=None):
    node = next(node for node in metadata["resolve"]["nodes"] if node["id"] == origin)
    node["deps"].append({"pkg": target, "dep_kinds": [{"kind": kind}]})


class WorkspacePolicyTests(unittest.TestCase):
    def test_native_and_web_share_core_with_test_only_fixtures(self):
        metadata = graph()
        edge(metadata, "native", "core")
        edge(metadata, "server", "core")
        edge(metadata, "core", "domain")
        edge(metadata, "core", "test-fixtures", "dev")
        edge(metadata, "test-fixtures", "server", "dev")
        self.assertEqual(list(violations(metadata)), [])

    def test_reverse_edge_or_production_fixture_is_rejected(self):
        metadata = graph()
        edge(metadata, "core", "native", "build")
        edge(metadata, "server", "test-fixtures")
        self.assertCountEqual(
            violations(metadata),
            ["termera-core cannot depend on termera-native",
             "termera-server cannot depend on termera-test-fixtures"],
        )

    def test_core_cannot_take_an_optional_external_ui_dependency(self):
        metadata = graph()
        domain = next(package for package in metadata["packages"] if package["id"] == "domain")
        domain["dependencies"].append({"name": "slint", "source": REGISTRY})
        self.assertIn("termera-domain cannot use external dependency slint", violations(metadata))

    def test_resolved_transitive_ui_dependency_is_rejected(self):
        metadata = graph()
        for name in ("tokio", "i-slint-core"):
            metadata["packages"].append({"id": name, "name": name, "source": REGISTRY, "dependencies": []})
            metadata["resolve"]["nodes"].append({"id": name, "deps": []})
        edge(metadata, "session", "tokio")
        edge(metadata, "tokio", "i-slint-core")
        self.assertIn(
            "termera-session resolves forbidden dependency i-slint-core", violations(metadata)
        )
