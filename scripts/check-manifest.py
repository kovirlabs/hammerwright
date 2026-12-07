#!/usr/bin/env python3
"""Check that hammerwright.manifest.toml is in step with the repository.

    python3 scripts/check-manifest.py      # from the repository root

Fails (exit 1) when a version, licence, tag or stage in the manifest
disagrees with Cargo.toml, the crates' manifests or editor/package.json, or a
licence file is missing. Standard library only (Python 3.11+, for tomllib).
"""

import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
errors = []


def check(ok, msg):
    if not ok:
        errors.append(msg)


def load(path):
    with open(ROOT / path, "rb") as f:
        return tomllib.load(f)


def short_tag(version):
    """0.0.9-alpha -> v0.0.9a, 1.0.0-beta.2 -> v1.0.0b2, 1.0.0-rc.1 -> v1.0.0rc1."""
    v = re.sub(r"-alpha\.?", "a", version, count=1)
    v = re.sub(r"-beta\.?", "b", v, count=1)
    v = re.sub(r"-rc\.?", "rc", v, count=1)
    return "v" + v


def stage_of(version):
    m = re.search(r"-(alpha|beta|rc)", version)
    return m.group(1) if m else "stable"


manifest = load("hammerwright.manifest.toml")
cargo = load("Cargo.toml")
ws = cargo["workspace"]["package"]
version = ws["version"]
release = manifest["release"]
comps = manifest["components"]

check(release["version"] == version,
      f"[release] version {release['version']!r} != Cargo.toml workspace version {version!r}")
check(release["tag"] == short_tag(version),
      f"[release] tag {release['tag']!r} != {short_tag(version)!r} (from {version!r})")
check(release["stage"] == stage_of(version),
      f"[release] stage {release['stage']!r} != {stage_of(version)!r} (from {version!r})")

for name in ("engine", "edge", "ingotyard", "editor", "themes"):
    check(name in comps, f"component {name!r} is missing")
stages = {"planned", "alpha", "beta", "rc", "stable"}
for name, c in comps.items():
    for key in ("version", "license", "stage"):
        check(key in c, f"[components.{name}] has no {key}")
    check(c.get("stage") in stages, f"[components.{name}] stage {c.get('stage')!r} is not one of {sorted(stages)}")
    check(c.get("version") == version,
          f"[components.{name}] version {c.get('version')!r} != release version {version!r}")
    if "exception" in c:
        check((ROOT / c["exception"]).is_file(), f"[components.{name}] exception file {c['exception']} is missing")
    if "path" in c:
        check((ROOT / c["path"]).is_dir(), f"[components.{name}] path {c['path']} is missing")

# The engine: the workspace licence, and every member crate under crates/
# takes the workspace's version and licence.
engine = comps.get("engine", {})
check(engine.get("license") == ws["license"],
      f"[components.engine] license {engine.get('license')!r} != Cargo.toml {ws['license']!r}")
deps = cargo["workspace"].get("dependencies", {})
for member in cargo["workspace"]["members"]:
    pkg = load(f"{member}/Cargo.toml")["package"]
    if member.startswith("crates/"):
        check(pkg.get("version") == {"workspace": True}, f"{member}: version must be `version.workspace = true`")
        check(pkg.get("license") == {"workspace": True}, f"{member}: license must be `license.workspace = true`")
        dep = deps.get(pkg["name"])
        if isinstance(dep, dict) and "version" in dep:
            check(dep["version"] == version,
                  f"Cargo.toml [workspace.dependencies] {pkg['name']} version {dep['version']!r} != {version!r}")
    elif member.startswith("examples/"):
        check(pkg.get("license") == "MIT OR Apache-2.0",
              f"{member}: examples are MIT OR Apache-2.0 (LICENSE-EXCEPTION.md)")

# The editor's npm package.
pj = json.loads((ROOT / "editor/package.json").read_text())
editor = comps.get("editor", {})
check(pj.get("version") == editor.get("version"),
      f"editor/package.json version {pj.get('version')!r} != [components.editor] {editor.get('version')!r}")
check(pj.get("license") == editor.get("license"),
      f"editor/package.json license {pj.get('license')!r} != [components.editor] {editor.get('license')!r}")

# Licence texts named by the manifest.
for f in ("LICENSE", "LICENSE-EXCEPTION.md", "LICENSE-MIT", "LICENSE-APACHE"):
    check((ROOT / f).is_file(), f"{f} is missing")
check("GNU AFFERO GENERAL PUBLIC LICENSE" in (ROOT / "LICENSE").read_text(), "LICENSE is not the AGPL text")

if errors:
    for e in errors:
        print(f"check-manifest: {e}", file=sys.stderr)
    sys.exit(1)
print(f"check-manifest: ok ({len(comps)} components, {version}, tag {release['tag']})")
