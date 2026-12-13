#!/bin/sh
# Install the release cross-compiling toolchain: zig and cargo-zigbuild,
# pinned to exact versions and wheel hashes, in a Python virtual environment
# outside the repository (DECISIONS.md, "Static musl release binaries").
# scripts/release.sh and the ci `reproducible` job use it; nothing else
# does. The Rust musl targets come from rustup (release.sh adds them).
#
#   scripts/release-tools.sh            # installs, prints the bin folder
#   export PATH="$(scripts/release-tools.sh):$PATH"
#
# HAMMERWRIGHT_RELEASE_TOOLS  where to install (default
#                             ~/.cache/hammerwright-release-tools)
# In GitHub Actions the bin folder is also added to GITHUB_PATH.
#
# Raise a version on purpose, in its own commit, with the new wheels'
# SHA-256 from PyPI, and check that two builds still match (ci.yml
# `reproducible`).
set -eu

ZIG_VERSION=0.16.0
ZIGBUILD_VERSION=0.24.1
DIR="${HAMMERWRIGHT_RELEASE_TOOLS:-$HOME/.cache/hammerwright-release-tools}"

die() { echo "release-tools: $*" >&2; exit 1; }
command -v python3 >/dev/null || die "python3 (with venv) is needed"

# Wheels per host architecture (the tools run on the build machine; both
# targets are cross-compiled from either).
case "$(uname -m)" in
  x86_64)
    ZIG_SHA=9fcda73f62b851dd72a54b710ad40a209896db14cfb13649e62191243556342b
    ZIGBUILD_SHA=238a1ab54a95053a4eadc34775c81f795a8ad75f80bfed63f3f445f518102375 ;;
  aarch64)
    ZIG_SHA=e27d409812b11e0fb89ed0200cf2e55b6464d43f9461553104e4a4f9a94a1fd5
    ZIGBUILD_SHA=07c5e3dcddf208500462ec927c556bb306cca2b533b0abe29446bffb63767b85 ;;
  *) die "no pinned wheels for $(uname -m)" ;;
esac

if [ ! -x "$DIR/bin/cargo-zigbuild" ] \
  || [ "$("$DIR/bin/cargo-zigbuild" --version 2>/dev/null)" != "cargo-zigbuild $ZIGBUILD_VERSION" ] \
  || [ "$("$DIR/bin/python" -m ziglang version 2>/dev/null)" != "$ZIG_VERSION" ]; then
  rm -rf "$DIR"
  python3 -m venv "$DIR" >&2 || die "python3 -m venv failed (Debian/Ubuntu: install python3-venv)"
  REQ="$DIR/requirements.txt"
  printf 'ziglang==%s --hash=sha256:%s\ncargo-zigbuild==%s --hash=sha256:%s\n' \
    "$ZIG_VERSION" "$ZIG_SHA" "$ZIGBUILD_VERSION" "$ZIGBUILD_SHA" > "$REQ"
  "$DIR/bin/python" -m pip install -q --disable-pip-version-check --no-deps \
    --only-binary :all: --require-hashes -r "$REQ" >&2
fi

# cargo-zigbuild finds zig through `python3 -m ziglang`; the venv's python3
# comes first on PATH.
if [ -n "${GITHUB_PATH:-}" ]; then
  echo "$DIR/bin" >> "$GITHUB_PATH"
fi
echo "$DIR/bin"
