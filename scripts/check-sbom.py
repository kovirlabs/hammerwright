#!/usr/bin/env python3
"""Check the SBOMs in a folder made by scripts/release.sh.

    "$(scripts/release-tools.sh)/python3" scripts/check-sbom.py dist
    ... scripts/check-sbom.py --self-test dist   # also: does it refuse bad ones?

release.sh runs this on every run, the dry runs in CI included. It fails
when an archive has no SBOM (or an SBOM no archive, or SHA256SUMS lacks it),
when one is not valid CycloneDX 1.6 (the official schema, from the wheel
pinned in scripts/release-tools.sh) or has something that changes between
builds, and when it does not match the binary: the crates must be exactly
those `cargo tree` shows for the same features and target, with the same
split between the binary and the build, and Cargo.lock's checksums.
Shares no code with scripts/sbom.py on purpose.
"""

import copy
import hashlib
import importlib.metadata
import json
import re
import subprocess
import sys
import tarfile
import tomllib
from functools import cache
from pathlib import Path

import fastjsonschema

ROOT = Path(__file__).resolve().parent.parent
NAME = re.compile(r"hammerwright-(.+)-(static|cms|app)-((?:x86_64|aarch64)-unknown-linux-musl)")


@cache
def validator():
    files = importlib.metadata.distribution("cyclonedx-python-lib")

    def load(uri):
        """A schema by its address, from the wheel; never the network."""
        stem = uri.rsplit("/", 1)[-1].removesuffix(".schema.json").removesuffix(".SNAPSHOT")
        path = files.locate_file(f"cyclonedx/schema/_res/{stem}.SNAPSHOT.schema.json")
        return json.loads(Path(path).read_text(encoding="utf-8"))

    return fastjsonschema.compile(load("bom-1.6.schema.json"), handlers={"http": load, "https": load})


@cache
def tree(preset, target, edges):
    """{(name, version)} of `cargo tree`."""
    features = [] if preset == "static" else ["--features", preset]
    cmd = ["cargo", "tree", "--locked", "-p", "engine-cli", "--target", target, *features]
    cmd += ["-e", edges, "--prefix", "none", "-f", "{p}"]
    out = subprocess.run(cmd, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout
    return {(n, v.removeprefix("v")) for n, v in (line.split()[:2] for line in out.splitlines() if line)}


@cache
def checksums():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    return {(p["name"], p["version"]): p.get("checksum") for p in lock["package"]}


def names(crates):
    return ", ".join(f"{n} {v}" for n, v in sorted(crates)[:10])


def problems(doc, preset, target, engine_sha):
    """What is wrong with one SBOM, as a list of sentences."""
    try:
        validator()(doc)
    except fastjsonschema.JsonSchemaValueException as e:
        return [f"not valid CycloneDX 1.6: {e.message[:300]}"]
    out = []
    if doc.get("specVersion") != "1.6":
        out.append("not CycloneDX 1.6")
    if "serialNumber" in doc or "timestamp" in doc.get("metadata", {}):
        out.append("has a serial number or a time, which differ between builds")
    text = json.dumps(doc, ensure_ascii=False)
    for s in (str(ROOT), "file:/", "/home/", "/root/", "/Users/", "/tmp/"):
        if s in text:
            out.append(f"has a local path ({s})")

    main = doc.get("metadata", {}).get("component", {})
    comps = doc.get("components", [])
    refs = [c.get("bom-ref") for c in comps]
    if refs != sorted(set(refs), key=str):
        out.append("components are not in order, or one is listed twice")
    known = {main.get("bom-ref"), *refs}
    deps = {d["ref"]: set(d.get("dependsOn", [])) for d in doc.get("dependencies", [])}
    if set(deps) != known or any(not d <= known for d in deps.values()):
        out.append("the dependency list names other components than the component list")
    if {"alg": "SHA-256", "content": engine_sha} not in main.get("hashes", []):
        out.append("describes another binary (the SHA-256 of `engine` differs)")

    crates = {(c["name"], c["version"]): c for c in comps if c["bom-ref"].startswith("cargo:")}
    want = tree(preset, target, "normal,build")
    if missing := want - set(crates):
        out.append(f"lacks crates that cargo tree shows: {names(missing)}")
    if extra := set(crates) - want:
        out.append(f"lists crates that cargo tree does not show: {names(extra)}")
    runtime = {k for k, c in crates.items() if c.get("scope") == "required"}
    if wrong := runtime ^ tree(preset, target, "normal,no-proc-macro"):
        out.append(f"crates marked build-only that are in the binary, or the reverse: {names(wrong)}")
    for key, c in sorted(crates.items()):
        have = [h["content"] for h in c.get("hashes", [])]
        sum_ = checksums().get(key)
        if have != ([sum_] if sum_ else []):
            out.append(f"{names([key])}: the checksum is not Cargo.lock's")
        if not c.get("licenses") or not c.get("purl"):
            out.append(f"{names([key])}: no licence or no package address")
        uses_cc = any(d.startswith("cargo:cc@") for d in deps.get(c["bom-ref"], ()))
        if uses_cc and key in runtime and not any(d.startswith("native:") for d in deps[c["bom-ref"]]):
            out.append(f"{names([key])}: compiles C code that is not listed")

    for ref in ("musl", "libunwind", "rust-std", "rustc", "zig", "cargo-zigbuild"):
        if not any(str(r).startswith(f"toolchain:{ref}@") for r in refs):
            out.append(f"lacks {ref}")
    if preset != "static":
        listed = (ROOT / "crates/engine-admin/editor-dist/editor-licenses.txt").read_text(encoding="utf-8")
        shipped = {"@".join(m) for m in re.findall(r"^={72}\n(\S+) (\S+) \(", listed, re.M)}
        if not shipped or (gone := {f"npm:{p}" for p in shipped} - set(refs)):
            out.append(f"lacks packages of the editor bundle: {', '.join(sorted(gone)[:10]) if shipped else 'all'}")
    return out


def engine_sha(archive):
    with tarfile.open(archive) as t:
        f = t.extractfile(archive.name.removesuffix(".tar.gz") + "/engine")
        return hashlib.file_digest(f, "sha256").hexdigest()


def check_folder(folder):
    bad, good = [], []
    archives = {f.name.removesuffix(".tar.gz") for f in folder.glob("*.tar.gz")}
    sboms = {f.name.removesuffix(".cdx.json") for f in folder.glob("*.cdx.json")}
    if not archives:
        bad.append(f"no release archive in {folder}")
    bad += [f"{n}.tar.gz has no SBOM" for n in sorted(archives - sboms)]
    bad += [f"{n}.cdx.json has no archive" for n in sorted(sboms - archives)]
    sums = (folder / "SHA256SUMS").read_text().split()[1::2]
    bad += [f"SHA256SUMS lacks {n}.cdx.json" for n in sorted(sboms) if f"{n}.cdx.json" not in sums]
    for n in sorted(archives & sboms):
        m = NAME.fullmatch(n)
        if not m:
            bad.append(f"{n}: not a release archive name")
            continue
        try:
            doc = json.loads((folder / f"{n}.cdx.json").read_text(encoding="utf-8"))
        except ValueError as e:
            bad.append(f"{n}.cdx.json is not JSON: {e}")
            continue
        args = (doc, m[2], m[3], engine_sha(folder / f"{n}.tar.gz"))
        found = problems(*args)
        bad += [f"{n}.cdx.json {p}" for p in found]
        if not found:
            good.append(args)
    return bad, good


def self_test(doc, *args):
    """Each damaged copy of a good SBOM must be refused, for its own reason."""

    def crate(d, name):
        return next(c for c in d["components"] if c["bom-ref"].startswith(f"cargo:{name}@"))

    def drop(d, prefix):
        gone = {c["bom-ref"] for c in d["components"] if c["bom-ref"].startswith(prefix)}
        assert gone, prefix
        d["components"] = [c for c in d["components"] if c["bom-ref"] not in gone]
        d["dependencies"] = [x for x in d["dependencies"] if x["ref"] not in gone]
        for x in d["dependencies"]:
            if "dependsOn" in x:
                x["dependsOn"] = [r for r in x["dependsOn"] if r not in gone]

    cases = {
        "not valid": lambda d: d["components"][0].pop("name"),
        "not valid CycloneDX": lambda d: d.update(made_up=1),
        "lacks crates": lambda d: drop(d, "cargo:tokio@"),
        "marked build-only": lambda d: crate(d, "tokio").update(scope="excluded"),
        "checksum is not": lambda d: crate(d, "tokio")["hashes"][0].update(content="0" * 64),
        "compiles C code": lambda d: drop(d, "native:mimalloc"),
        "lacks musl": lambda d: drop(d, "toolchain:musl@"),
        "another binary": lambda d: d["metadata"]["component"].pop("hashes"),
        "serial number": lambda d: d["metadata"].update(timestamp="2026-01-01T00:00:00Z"),
        "local path": lambda d: d["components"][0].update(description="/home/someone/x"),
        "not in order": lambda d: d["components"].reverse(),
        "dependency list": lambda d: d["dependencies"].pop(),
    }
    bad = []
    for expect, damage in cases.items():
        d = copy.deepcopy(doc)
        damage(d)
        found = problems(d, *args)
        if not any(expect in p for p in found):
            bad.append(f"self-test: a bad SBOM passed or failed for another reason ({expect}: {found})")
    return bad, len(cases)


def main():
    args = sys.argv[1:]
    test = "--self-test" in args
    args = [a for a in args if a != "--self-test"]
    if len(args) != 1:
        sys.exit("usage: check-sbom.py [--self-test] FOLDER")
    bad, good = check_folder(Path(args[0]))
    tested = 0
    if test and good:
        more, tested = self_test(*good[0])
        bad += more
    if bad:
        sys.exit("\n".join(f"check-sbom: {b}" for b in bad))
    print(f"check-sbom: {len(good)} SBOMs match their binaries" + (f"; {tested} damaged copies refused" if tested else ""))


main()
