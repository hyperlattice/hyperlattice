#!/usr/bin/env python3
"""Check that the slash-command documentation covers the built-in command table."""

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPOSER = ROOT / "crates/tui/src/composer/mod.rs"
DATA = ROOT / "docs/commands/commands.js"


def rust_pairs(source: str, constant: str) -> list[tuple[str, str]]:
    match = re.search(
        rf"const {constant}: &\[\(&str, &str\)\] = &\[(.*?)\n\];",
        source,
        re.S,
    )
    if not match:
        raise ValueError(f"could not find {constant}")
    return re.findall(r'\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*\)', match.group(1))


def js_value(source: str, name: str):
    prefix = f"window.{name} = "
    start = source.index(prefix) + len(prefix)
    value, end = json.JSONDecoder().raw_decode(source[start:])
    if not source[start + end :].lstrip().startswith(";"):
        raise ValueError(f"{name} is not terminated")
    return value


def fail(errors: list[str], message: str) -> None:
    errors.append(message)


def main() -> int:
    errors: list[str] = []
    composer = COMPOSER.read_text()
    slash_pairs = rust_pairs(composer, "SLASH_NAMES")
    alias_pairs = rust_pairs(composer, "SLASH_ALIASES")
    source_names = [name for name, _ in slash_pairs]
    canonical_by_target = {
        target: name
        for name, target in slash_pairs
    }
    source_aliases = {
        canonical_by_target[target]: sorted(
            alias for alias, alias_target in alias_pairs if alias_target == target
        )
        for _, target in slash_pairs
    }

    data_source = DATA.read_text()
    categories = js_value(data_source, "HYPERLATTICE_COMMAND_CATEGORIES")
    commands = js_value(data_source, "HYPERLATTICE_COMMANDS")
    category_ids = {category["id"] for category in categories}
    documented_names = [command.get("name") for command in commands]

    if len(documented_names) != len(set(documented_names)):
        fail(errors, "duplicate command names in documentation")
    missing = sorted(set(source_names) - set(documented_names))
    extra = sorted(set(documented_names) - set(source_names))
    if missing:
        fail(errors, "undocumented commands: " + ", ".join(missing))
    if extra:
        fail(errors, "documentation contains unknown commands: " + ", ".join(extra))

    for command in commands:
        name = command.get("name", "<missing>")
        if not command.get("description", "").strip():
            fail(errors, f"/{name} has no description")
        syntax = command.get("syntax", "")
        if not syntax.startswith(f"/{name}"):
            fail(errors, f"/{name} syntax does not start with the command name")
        if command.get("category") not in category_ids:
            fail(errors, f"/{name} uses unknown category {command.get('category')!r}")
        expected_aliases = source_aliases.get(name, [])
        actual_aliases = sorted(command.get("aliases", []))
        if actual_aliases != expected_aliases:
            fail(
                errors,
                f"/{name} aliases differ: docs {actual_aliases}, source {expected_aliases}",
            )
        for example in command.get("examples", []):
            if not example.startswith(f"/{name}"):
                fail(errors, f"/{name} example does not invoke itself: {example}")

    if errors:
        for error in errors:
            print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"ok: {len(commands)} commands, {sum(len(c.get('aliases', [])) for c in commands)} aliases")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
