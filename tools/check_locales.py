# SPDX-License-Identifier: GPL-3.0-only

"""Validate the shared Fluent catalog manifest and catalogs."""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

SPDX = "# SPDX-License-Identifier: GPL-3.0-only"
MESSAGE = re.compile(r"^([a-z0-9-]+)\s*=")
VARIABLE = re.compile(r"\$([A-Za-z][A-Za-z0-9_]*)")
TAG = re.compile(r"^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*$")


class Catalog:
    def __init__(self, tag: str, file: str, label: str, complete: bool):
        self.tag = tag
        self.file = file
        self.label = label
        self.complete = complete
        self.keys: dict[str, set[str]] = {}


def read_manifest(root: Path) -> list[Catalog]:
    try:
        manifest = json.loads((root / "catalog.json").read_text())
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError(f"catalog.json is unreadable: {error}") from error
    if not isinstance(manifest, dict):
        raise ValueError("catalog.json must be an object")
    catalogs = manifest.get("catalogs")
    fallback = manifest.get("fallback")
    if not isinstance(catalogs, list) or not catalogs:
        raise ValueError("catalog.json needs a non-empty catalogs array")
    if not isinstance(fallback, str) or not fallback:
        raise ValueError("catalog.json needs a fallback tag")
    result = []
    tags = set()
    for entry in catalogs:
        if not isinstance(entry, dict):
            raise ValueError("every catalog entry must be an object")
        tag = entry.get("tag")
        file = entry.get("file")
        label = entry.get("label")
        complete = entry.get("complete")
        if not isinstance(tag, str) or not TAG.match(tag) or len(tag) > 35:
            raise ValueError(f"invalid catalog tag: {tag!r}")
        if tag in tags:
            raise ValueError(f"duplicate catalog tag: {tag}")
        tags.add(tag)
        if (
            not isinstance(file, str)
            or not file.endswith(".ftl")
            or "/" in file
            or "\\" in file
            or file.startswith(".")
        ):
            raise ValueError(f"invalid catalog file for {tag}: {file!r}")
        if not isinstance(label, str) or not label.strip():
            raise ValueError(f"catalog {tag} needs a label")
        if not isinstance(complete, bool):
            raise ValueError(f"catalog {tag} needs a boolean complete flag")
        result.append(Catalog(tag, file, label, complete))
    if fallback not in tags:
        raise ValueError(f"fallback tag {fallback!r} has no catalog")
    return result


def parse_catalog(path: Path) -> dict[str, set[str]]:
    text = path.read_text()
    if not text.startswith(SPDX):
        raise ValueError(f"{path.name} needs the GPL-3.0-only SPDX header")
    messages: dict[str, set[str]] = {}
    current: str | None = None
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("#"):
            continue
        match = MESSAGE.match(line)
        if match:
            current = match.group(1)
            if current in messages:
                raise ValueError(f"{path.name} repeats message {current}")
            messages[current] = set()
            line = line[match.end():]
        if current is not None:
            messages[current].update(VARIABLE.findall(line))
    if not messages:
        raise ValueError(f"{path.name} has no messages")
    return messages


def validate(root: Path) -> list[str]:
    errors = []
    try:
        catalogs = read_manifest(root)
    except ValueError as error:
        return [str(error)]
    english = None
    parsed = {}
    for catalog in catalogs:
        path = root / catalog.file
        if not path.is_file():
            errors.append(f"missing catalog file: {catalog.file}")
            continue
        try:
            keys = parse_catalog(path)
        except ValueError as error:
            errors.append(str(error))
            continue
        parsed[catalog.tag] = keys
        if catalog.tag == "en":
            english = keys
    if english is None:
        errors.append("no English catalog")
        return errors
    for catalog in catalogs:
        keys = parsed.get(catalog.tag)
        if keys is None:
            continue
        unknown = sorted(set(keys) - set(english))
        if unknown:
            errors.append(f"{catalog.tag} has unknown messages: {unknown[:5]}")
        if catalog.complete and set(keys) != set(english):
            missing = sorted(set(english) - set(keys))
            errors.append(f"{catalog.tag} is marked complete but misses {missing[:5]}")
        for key, variables in keys.items():
            if key in english:
                unknown = sorted(variables - english[key])
                if unknown:
                    errors.append(
                        f"{catalog.tag} has unknown variables for {key}: {unknown}"
                    )
    return errors


def coverage(root: Path) -> list[tuple[str, int, int, bool]]:
    catalogs = read_manifest(root)
    english = parse_catalog(root / "en.ftl")
    rows = []
    for catalog in catalogs:
        keys = parse_catalog(root / catalog.file)
        rows.append((catalog.tag, len(keys), len(english), catalog.complete))
    return rows


def main() -> int:
    root = Path(__file__).resolve().parents[1] / "locales"
    errors = validate(root)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    for tag, translated, total, complete in coverage(root):
        suffix = " complete" if complete else ""
        print(f"{tag}: {translated}/{total} messages{suffix}")
    print("Locale catalogs passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
