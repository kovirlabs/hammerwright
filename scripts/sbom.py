#!/usr/bin/env python3
"""Write the CycloneDX software bill of materials (SBOM) of one release binary.

scripts/release.sh runs this after each build; scripts/check-sbom.py checks
the result (DECISIONS.md, "A bill of materials with every release"). The
crates are the ones cargo reports as compiled for this binary, not the
workspace's: `cargo zigbuild --message-format=json-render-diagnostics` names
every unit it built or reused, and whether it was built for the target (in
the binary) or for the build machine (build scripts, procedural macros and
their dependencies: scope "excluded").

    scripts/sbom.py --messages FILE --preset cms --target x86_64-unknown-linux-musl \\
      --tag v0.1.0 --binary engine --out NAME.cdx.json

It stops on anything it cannot name: a crate that compiles C code and is
not in NATIVE below, an unknown crate source, an npm package whose version
differs from the lock file.

Reproducible: no time, serial number or local path, and a fixed order.
Standard library only (Python 3.11+, for tomllib).
"""

import argparse
import base64
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path
from urllib.parse import quote

ROOT = Path(__file__).resolve().parent.parent
REPO = "https://github.com/kovirlabs/hammerwright"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
PROP = "hammerwright:"


def die(msg):
    sys.exit(f"sbom: {msg}")


def run(*cmd):
    return subprocess.run(cmd, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout


def find(path, pattern):
    """The first match of `pattern` in a vendored header, or stop."""
    m = re.search(pattern, path.read_text(encoding="utf-8", errors="replace"), re.M)
    return m or die(f"no version in {path.name} (pattern {pattern!r})")


# C and assembly bundled in crates: crate -> f(crate folder, features) giving
# (name, version, licence, upstream). Versions are read from the sources that
# are compiled, never written here.
def libdeflate(d, _):
    v = find(d / "libdeflate/libdeflate.h", r'LIBDEFLATE_VERSION_STRING\s+"([^"]+)"')[1]
    return "libdeflate", v, "MIT", "https://github.com/ebiggers/libdeflate"


def mimalloc(d, features):
    line = "v2" if "v2" in features else "v3"
    h = d / "c_src/mimalloc" / line / "include/mimalloc.h"
    n = int(find(h, r"define MI_MALLOC_VERSION\s+(\d+)")[1])
    v = f"{n // 10000}.{n // 100 % 100}.{n % 100}"
    return "mimalloc", v, "MIT", "https://github.com/microsoft/mimalloc"


def brotli(d, _):
    h = d / "brotli/c/common/version.h"
    v = ".".join(
        find(h, rf"define BROTLI_VERSION_{p}\s+(\d+)")[1] for p in ("MAJOR", "MINOR", "PATCH")
    )
    return "brotli", v, "MIT", "https://github.com/google/brotli"


def boringssl(d, _):
    # ring's C and assembly come from BoringSSL, which has no versions; ring
    # does not record the commit either, so none is claimed.
    return "boringssl", None, "Apache-2.0 AND ISC", "https://boringssl.googlesource.com/boringssl"


NATIVE = {
    "libdeflate-sys": libdeflate,
    "libmimalloc-sys": mimalloc,
    "brotlic-sys": brotli,
    "ring": boringssl,
}
# Crates with a `links` key or a C compiler dependency that bundle no
# foreign code (the key only keeps two versions from being linked at once).
NO_NATIVE = {"rayon-core"}


def spdx(text):
    """Cargo's old `MIT/Apache-2.0` form as an SPDX expression."""
    return re.sub(r"\s*/\s*", " OR ", text)


def licences(text):
    return [{"expression": spdx(text)}]


def props(**kv):
    return [{"name": PROP + k.replace("_", "-"), "value": v} for k, v in sorted(kv.items())]


def crate_ref(name, version):
    return f"cargo:{name}@{version}"


def sri(integrity):
    alg, b64 = integrity.split("-", 1)
    alg = {"sha512": "SHA-512", "sha384": "SHA-384", "sha256": "SHA-256"}[alg]
    return {"alg": alg, "content": base64.b64decode(b64).hex()}


def npm(name, version, licence, integrity, tarball, **extra):
    return {
        "type": "library",
        "bom-ref": f"npm:{name}@{version}",
        "name": name,
        "version": version,
        "scope": "required",
        "hashes": [sri(integrity)],
        "licenses": licences(licence),
        "purl": f"pkg:npm/{quote(name, safe='/')}@{version}",
        "externalReferences": [{"type": "distribution", "url": tarball}],
        **extra,
    }


class Bom:
    def __init__(self):
        self.components = {}
        self.edges = {}

    def add(self, component, *parents):
        ref = component["bom-ref"]
        if ref in self.components:
            die(f"{ref} is listed twice")
        self.components[ref] = component
        for p in parents:
            self.edge(p, ref)
        return ref

    def edge(self, parent, child):
        self.edges.setdefault(parent, set()).add(child)


def compiled(messages, target):
    """{package id: {"runtime": bool, "features": set}} from cargo's messages."""
    units = {}
    for line in messages.read_text(encoding="utf-8").splitlines():
        m = json.loads(line) if line.startswith("{") else {}
        if m.get("reason") != "compiler-artifact":
            continue
        unit = units.setdefault(m["package_id"], {"runtime": False, "features": set()})
        # cargo keeps target and build-machine output in separate folders
        # whenever --target is given.
        if any(f"/{target}/release/" in f for f in m["filenames"]):
            unit["runtime"] = True
            unit["features"].update(m["features"])
    return units or die(f"{messages}: no compiler-artifact messages")


def add_crates(bom, units, target, tag):
    meta = json.loads(
        run("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target)
    )
    packages = {p["id"]: p for p in meta["packages"]}
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    sums = {(p["name"], p["version"], p.get("source")): p.get("checksum") for p in lock["package"]}
    by_name = {}
    for pid, unit in units.items():
        p = packages.get(pid) or die(f"cargo metadata does not know {pid}")
        name, version, source = p["name"], p["version"], p["source"]
        folder = Path(p["manifest_path"]).parent
        c = {
            "type": "library",
            "bom-ref": crate_ref(name, version),
            "name": name,
            "version": version,
            "scope": "required" if unit["runtime"] else "excluded",
        }
        if p["license"]:
            c["licenses"] = licences(p["license"])
        elif p["license_file"]:
            c["licenses"] = [{"license": {"name": f"see {Path(p['license_file']).name} in the crate"}}]
        else:
            die(f"{name} {version} has no licence")
        if source == CRATES_IO:
            checksum = sums.get((name, version, source)) or die(f"{name} {version}: no checksum in Cargo.lock")
            c["hashes"] = [{"alg": "SHA-256", "content": checksum}]
            c["purl"] = f"pkg:cargo/{name}@{quote(version, safe='')}"
            url = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
            c["externalReferences"] = [{"type": "distribution", "url": url}]
        elif source is None and folder.is_relative_to(ROOT):
            # Not `pkg:cargo`: these are not on crates.io, and a crate of the
            # same name there would be somebody else's.
            sub = folder.relative_to(ROOT).as_posix()
            c["purl"] = f"pkg:github/kovirlabs/hammerwright@{tag}#{sub}"
            c["externalReferences"] = [{"type": "vcs", "url": REPO}]
        else:
            die(f"{name} {version} comes from {source}: teach scripts/sbom.py that source")
        c["properties"] = props(used_for="runtime" if unit["runtime"] else "build")
        ref = bom.add(c)
        by_name.setdefault(name, []).append((ref, unit, folder))

        needs_cc = any(d["name"] in ("cc", "cmake") and d["kind"] == "build" for d in p["dependencies"])
        if unit["runtime"] and (needs_cc or p["links"]) and name not in NO_NATIVE:
            describe = NATIVE.get(name) or die(
                f"{name} {version} builds or links native code: add it to NATIVE in scripts/sbom.py"
            )
            cname, cversion, licence, url = describe(folder, unit["features"])
            native = {
                "type": "library",
                "bom-ref": f"native:{cname}@{cversion or f'{name}-{version}'}",
                "name": cname,
                "scope": "required",
                "licenses": licences(licence),
                "externalReferences": [{"type": "website", "url": url}],
                "properties": props(bundled_in=f"{name} {version}", language="c"),
            }
            if cversion:
                native["version"] = cversion
                native["purl"] = f"pkg:generic/{cname}@{cversion}"
            bom.add(native, ref)
    return by_name


def add_crate_edges(bom, preset, target):
    """Which crate uses which, as cargo resolves it for this build."""
    features = [] if preset == "static" else ["--features", preset]
    tree = run(
        "cargo", "tree", "--locked", "-p", "engine-cli", "--target", target, *features,
        "-e", "normal,build", "--prefix", "depth", "-f", " {p}",
    )  # fmt: skip
    stack = []
    for line in tree.splitlines():
        depth, name, version = line.split()[:3]
        ref = crate_ref(name, version.removeprefix("v"))
        if ref not in bom.components:
            die(f"cargo tree shows {name} {version}, but the build did not compile it")
        del stack[int(depth) :]
        if stack:
            bom.edge(stack[-1], ref)
        stack.append(ref)


def add_toolchain(bom, root, target):
    """The C runtime, Rust's standard library and the tools that built them."""
    rustc = dict(l.split(": ", 1) for l in run("rustc", "-vV").splitlines() if ": " in l)
    rust = rustc["release"]
    import ziglang  # the pinned wheel (scripts/release-tools.sh)

    zig_dir = Path(ziglang.__file__).parent
    zig = run(sys.executable, "-m", "ziglang", "version").strip()
    clang = re.search(r"clang version (\S+)", run(sys.executable, "-m", "ziglang", "cc", "--version"))[1]
    zigbuild = run("cargo-zigbuild", "--version").split()[1]
    cargo = run("cargo", "--version").split()[1]
    musl = find(zig_dir / "lib/libc/musl/src/internal/version.h", r'VERSION "([^"]+)"')[1]

    def lib(name, version, licence, url, **kv):
        return {
            "type": "library",
            "bom-ref": f"toolchain:{name}@{version}",
            "name": name,
            "version": version,
            "scope": "required",
            "licenses": licences(licence),
            "purl": f"pkg:generic/{name}@{version}",
            "externalReferences": [{"type": "website", "url": url}],
            "properties": props(**kv),
        }

    # cargo-zigbuild links zig's musl, compiler-rt and libunwind, not the
    # copies rustup ships for the target.
    c = lib("musl", musl, "MIT", "https://musl.libc.org", bundled_in=f"zig {zig}", language="c")
    c["cpe"] = f"cpe:2.3:a:musl-libc:musl:{musl}:*:*:*:*:*:*:*"
    bom.add(c, root)
    llvm = "Apache-2.0 WITH LLVM-exception"
    bom.add(lib("libunwind", clang, llvm, "https://llvm.org", bundled_in=f"zig {zig}", language="c"), root)
    bom.add(lib("zig-compiler-rt", zig, "MIT", "https://ziglang.org", bundled_in=f"zig {zig}"), root)

    c = lib("rust-std", rust, "MIT OR Apache-2.0", "https://www.rust-lang.org", commit=rustc["commit-hash"])
    c["cpe"] = f"cpe:2.3:a:rust-lang:rust:{rust}:*:*:*:*:*:*:*"
    std = bom.add(c, root)
    # The crates.io crates inside the precompiled standard library: what std
    # needs in its own lock file and the target's folder has compiled.
    lib_dir = Path(run("rustc", "--print", "sysroot").strip()) / "lib/rustlib"
    src = lib_dir / "src/rust/library"
    if not (src / "Cargo.lock").is_file():
        die("the rust-src component is needed (rust-toolchain.toml)")
    rlibs = {
        f.name.removeprefix("lib").rsplit("-", 1)[0] for f in (lib_dir / target / "lib").glob("*.rlib")
    }
    if "std" not in rlibs:
        die(f"no standard library for {target}: rustup target add {target}")
    locked = {p["name"]: p for p in tomllib.loads((src / "Cargo.lock").read_text())["package"]}
    todo, seen = ["std"], set()
    while todo:
        name = todo.pop()
        if name in seen or name.replace("-", "_") not in rlibs:
            continue
        seen.add(name)
        todo += [d.split()[0] for d in locked[name].get("dependencies", [])]
    for name in sorted(seen):
        p = locked[name]
        if "checksum" not in p:
            continue  # std's own crates
        v = p["version"]
        manifest = tomllib.loads((src / "vendor" / f"{name}-{v}" / "Cargo.toml").read_text(encoding="utf-8"))
        bom.add(
            {
                "type": "library",
                "bom-ref": f"rust-std:{name}@{v}",
                "name": name,
                "version": v,
                "scope": "required",
                "hashes": [{"alg": "SHA-256", "content": p["checksum"]}],
                "licenses": licences(manifest["package"]["license"]),
                "purl": f"pkg:cargo/{name}@{quote(v, safe='')}",
                "properties": props(bundled_in=f"rust-std {rust}"),
            },
            std,
        )

    def tool(name, version, licence, url, **kv):
        c = lib(name, version, licence, url, used_for="build", **kv)
        c["type"] = "application"
        c["scope"] = "excluded"
        bom.add(c)

    tool("rustc", rust, "MIT OR Apache-2.0", "https://www.rust-lang.org", commit=rustc["commit-hash"], llvm=rustc["LLVM version"])
    tool("cargo", cargo, "MIT OR Apache-2.0", "https://www.rust-lang.org")
    tool("zig", zig, "MIT", "https://ziglang.org", clang=clang)
    tool("cargo-zigbuild", zigbuild, "MIT", "https://github.com/rust-cross/cargo-zigbuild")


def add_frontend(bom, by_name):
    """JavaScript and CSS inside the binary: vendored files, the editor."""
    for crate in ("engine-core", "engine-admin"):
        for ref, _, folder in by_name.get(crate, []):
            vendor = tomllib.loads((folder / "vendor/VENDOR.toml").read_text(encoding="utf-8"))
            for p in vendor["package"]:
                where = props(bundled_in=crate, file=p["file"], file_sha256=p["sha256"])
                bom.add(
                    npm(p["name"], p["version"], p["license"], p["npm_integrity"], p["tarball"], properties=where),
                    ref,
                )
    for ref, unit, folder in by_name.get("engine-admin", []):
        if "visual-editor" not in unit["features"]:
            continue
        editor = json.loads((ROOT / "editor/package.json").read_text(encoding="utf-8"))
        lock = json.loads((ROOT / "editor/package-lock.json").read_text(encoding="utf-8"))["packages"]
        bundle = folder / "editor-dist"
        name = "hammerwright-visual-editor"
        digest = hashlib.sha256((bundle / "editor.mjs").read_bytes()).hexdigest()
        top = bom.add(
            {
                "type": "library",
                "bom-ref": f"editor:{name}@{editor['version']}",
                "name": name,
                "version": editor["version"],
                "scope": "required",
                "licenses": licences(editor["license"]),
                "externalReferences": [{"type": "vcs", "url": REPO}],
                "properties": props(bundled_in="engine-admin", file="editor-dist/editor.mjs", file_sha256=digest),
            },
            ref,
        )
        # The bundler itself lists the packages whose code it kept
        # (editor/vite.config.ts), after a line of 72 equals signs.
        text = (bundle / "editor-licenses.txt").read_text(encoding="utf-8")
        shipped = re.findall(r"^={72}\n(\S+) (\S+) \((.+)\)\n={72}$", text, re.M)
        if not shipped:
            die("editor-licenses.txt lists no package")
        refs = {}
        for pkg, version, licence in shipped:
            locked = lock.get(f"node_modules/{pkg}") or die(f"{pkg} is not in editor/package-lock.json")
            if locked["version"] != version:
                die(f"{pkg}: the bundle has {version}, the lock file {locked['version']}")
            c = npm(pkg, version, licence, locked["integrity"], locked["resolved"], properties=props(bundled_in=name))
            refs[pkg] = bom.add(c, top)
        for pkg, r in refs.items():
            for dep in lock[f"node_modules/{pkg}"].get("dependencies", {}):
                if dep in refs:
                    bom.edge(r, refs[dep])


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    for a in ("messages", "preset", "target", "tag", "binary", "out"):
        ap.add_argument(f"--{a}", required=True)
    a = ap.parse_args()

    bom = Bom()
    units = compiled(Path(a.messages), a.target)
    by_name = add_crates(bom, units, a.target, a.tag)
    add_crate_edges(bom, a.preset, a.target)
    cli, _, _ = by_name["engine-cli"][0]
    version = bom.components[cli]["version"]
    root = f"hammerwright@{version}"
    bom.edge(root, cli)
    add_toolchain(bom, root, a.target)
    add_frontend(bom, by_name)

    doc = {
        "$schema": "http://cyclonedx.org/schema/bom-1.6.schema.json",
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "version": 1,
        "metadata": {
            "lifecycles": [{"phase": "build"}],
            "component": {
                "type": "application",
                "bom-ref": root,
                "name": "hammerwright",
                "version": version,
                # The `engine` file in the archive this SBOM goes with.
                "hashes": [{"alg": "SHA-256", "content": hashlib.sha256(Path(a.binary).read_bytes()).hexdigest()}],
                "licenses": bom.components[cli]["licenses"],
                "purl": f"pkg:github/kovirlabs/hammerwright@{a.tag}",
                "externalReferences": [{"type": "vcs", "url": REPO}],
                "properties": props(preset=a.preset, target=a.target),
            },
        },
        "components": [bom.components[r] for r in sorted(bom.components)],
        "dependencies": [
            {"ref": r, **({"dependsOn": sorted(bom.edges[r])} if r in bom.edges else {})}
            for r in sorted([root, *bom.components])
        ],
    }
    Path(a.out).write_text(json.dumps(doc, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    runtime = sum(u["runtime"] for u in units.values())
    print(f"   sbom: {runtime} crates in the binary, {len(units) - runtime} build-only, {len(bom.components)} components")


main()
