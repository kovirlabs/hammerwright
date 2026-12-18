#!/bin/sh
# Build signed release archives of the `engine` binary for the presets
# (static, cms, app) and targets, with SHA-256 checksums and SSH signatures
# (`ssh-keygen -Y sign`, OpenSSH 8.1 or later; no other signing tool).
# Writes only to the output folder; never tags, uploads or publishes.
#
#   scripts/release.sh --dry-run                     # throwaway key, all presets
#   scripts/release.sh --dry-run --presets static    # quicker local test
#   HAMMERWRIGHT_RELEASE_TAG=v0.0.9a HAMMERWRIGHT_SIGNING_KEY="$(cat key)" \
#     scripts/release.sh                             # a real release (CI)
#
# Options:
#   --dry-run          sign with a key made for this run in a temporary
#                      folder and deleted afterwards; the output gets a
#                      DRY-RUN file and must never be published
#   --presets "..."    default "static cms app"
#   --targets "..."    default: HAMMERWRIGHT_RELEASE_TARGETS, else both
#                      x86_64-unknown-linux-musl and
#                      aarch64-unknown-linux-musl (the only targets a release
#                      ships: static binaries with no runtime dependencies)
#   --out DIR          default dist/ (git-ignored); emptied first
#   --skip-editor-check  dry runs only: skip the editor bundle rebuild (the
#                      ci `reproducible` job; `editor-bundle` checks it)
#
# Toolchain (DECISIONS.md, "Static musl release binaries"): cargo-zigbuild
# with a pinned zig cross-compiles both targets and the C dependencies (ring,
# libdeflate, bundled SQLite) from any Linux host. scripts/release-tools.sh
# installs both (exact versions and wheel hashes) outside the repository;
# this script runs it first, so it needs only python3 with venv.
# Each binary is checked with readelf (no program interpreter, no dynamic
# section or NEEDED entry, the right machine); the run fails otherwise.
# Builds are reproducible: paths are remapped (--remap-path-prefix,
# -ffile-prefix-map) and archives use SOURCE_DATE_EPOCH, so two clean builds
# of one commit give byte-identical binaries and archives.
#
# Environment (never put the key in a file inside the repository):
#   HAMMERWRIGHT_SIGNING_KEY       the private key (OpenSSH format), e.g. from a
#                             CI secret; written to a 0600 file in a
#                             temporary folder for the run and removed after
#   HAMMERWRIGHT_SIGNING_KEY_FILE  or a path to the private key, or to a public
#                             key whose private half is in ssh-agent
#   HAMMERWRIGHT_ALLOWED_SIGNERS   allowed-signers file to verify the result with
#                             (default release/allowed_signers); a real run
#                             fails unless the key it signed with is listed
#   HAMMERWRIGHT_RELEASE_TAG       the pushed tag (CI); required for a real
#                             (signed) run and must be v<workspace version>,
#                             pre-releases in short form (0.0.9-alpha: v0.0.9a)
#
# Output, per target and preset: hammerwright-<version>-<preset>-<target>.tar.gz
# (engine, licences, README, SECURITY.md), its software bill of materials
# (the same name with .cdx.json: CycloneDX, scripts/sbom.py, checked by
# scripts/check-sbom.py) and a .sig for each, plus SHA256SUMS and
# SHA256SUMS.sig. Users verify with (docs/content/docs/releases.md):
#   sha256sum -c --ignore-missing SHA256SUMS
#   ssh-keygen -Y verify -f allowed_signers -I hammerwright-release \
#     -n hammerwright-release -s FILE.sig < FILE
set -eu
cd "$(dirname "$0")/.."

NAMESPACE=hammerwright-release
PRINCIPAL=hammerwright-release
DRY_RUN=0
PRESETS="static cms app"
TARGETS="${HAMMERWRIGHT_RELEASE_TARGETS:-}"
OUT=dist
SKIP_EDITOR=0

while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) DRY_RUN=1 ;;
    --presets) PRESETS="$2"; shift ;;
    --targets) TARGETS="$2"; shift ;;
    --out) OUT="$2"; shift ;;
    --skip-editor-check) SKIP_EDITOR=1 ;;
    -h|--help) sed -n '2,56p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

die() { echo "release: $*" >&2; exit 1; }

command -v ssh-keygen >/dev/null || die "ssh-keygen (OpenSSH 8.1+) is needed"
command -v sha256sum >/dev/null || die "sha256sum is needed"
command -v cargo >/dev/null || die "cargo is needed (rustup: https://rustup.rs)"
command -v readelf >/dev/null || die "readelf (binutils) is needed to check the binaries are static"
TOOLS_BIN=$(scripts/release-tools.sh) || die "cannot install the release toolchain (scripts/release-tools.sh)"
PATH="$TOOLS_BIN:$PATH"
export PATH
[ "$SKIP_EDITOR" = 0 ] || [ "$DRY_RUN" = 1 ] || die "--skip-editor-check is for dry runs only"

VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
[ -n "$VERSION" ] || die "cannot read the workspace version from Cargo.toml"
# Release tags use the short pre-release form (DECISIONS.md, "Licence and
# version"): 0.0.9-alpha is tagged v0.0.9a, 1.0.0-beta.2 v1.0.0b2, 1.0.0-rc.1
# v1.0.0rc1; a plain version is tagged v<version>.
TAG_VERSION=$(printf '%s\n' "$VERSION" | sed -e 's/-alpha\.\{0,1\}/a/' -e 's/-beta\.\{0,1\}/b/' -e 's/-rc\.\{0,1\}/rc/')
if [ -n "${HAMMERWRIGHT_RELEASE_TAG:-}" ] && [ "$HAMMERWRIGHT_RELEASE_TAG" != "v$TAG_VERSION" ]; then
  die "tag $HAMMERWRIGHT_RELEASE_TAG does not match the workspace version $VERSION (expected v$TAG_VERSION)"
fi

TARGETS="${TARGETS:-x86_64-unknown-linux-musl aarch64-unknown-linux-musl}"
for t in $TARGETS; do
  case "$t" in
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl) ;;
    *) die "unsupported target $t: releases are static musl binaries (x86_64/aarch64-unknown-linux-musl)" ;;
  esac
done

for p in $PRESETS; do
  case "$p" in static|cms|app) ;; *) die "unknown preset: $p" ;; esac
done

# A temporary folder for the key; removed however the script ends.
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT INT TERM
umask 077

ALLOWED="${HAMMERWRIGHT_ALLOWED_SIGNERS:-release/allowed_signers}"
if [ "$DRY_RUN" = 1 ]; then
  KEY="$WORK/dry-run-key"
  ssh-keygen -q -t ed25519 -N "" -C "hammerwright dry-run $(date -u +%Y-%m-%dT%H:%M:%SZ)" -f "$KEY"
  ALLOWED="$WORK/allowed_signers"
  printf '%s namespaces="%s" %s\n' "$PRINCIPAL" "$NAMESPACE" "$(cut -d' ' -f1,2 "$KEY.pub")" > "$ALLOWED"
  echo "release: DRY RUN, signing with a throwaway key (deleted at exit)"
elif [ -z "${HAMMERWRIGHT_RELEASE_TAG:-}" ]; then
  # A real signature only for a tagged release: a branch or manual run
  # must never produce artefacts signed with the release key.
  die "a signed release needs HAMMERWRIGHT_RELEASE_TAG (the pushed v<version> tag); use --dry-run otherwise"
elif [ -n "${HAMMERWRIGHT_SIGNING_KEY:-}" ]; then
  KEY="$WORK/signing-key"
  printf '%s\n' "$HAMMERWRIGHT_SIGNING_KEY" > "$KEY"
  chmod 600 "$KEY"
elif [ -n "${HAMMERWRIGHT_SIGNING_KEY_FILE:-}" ]; then
  KEY="$HAMMERWRIGHT_SIGNING_KEY_FILE"
  [ -r "$KEY" ] || die "cannot read HAMMERWRIGHT_SIGNING_KEY_FILE"
else
  die "no signing key: set HAMMERWRIGHT_SIGNING_KEY or HAMMERWRIGHT_SIGNING_KEY_FILE, or use --dry-run"
fi
[ -r "$ALLOWED" ] || die "no allowed-signers file at $ALLOWED"
grep -q "^$PRINCIPAL " "$ALLOWED" || die "$ALLOWED lists no '$PRINCIPAL' key yet (see release/allowed_signers)"
umask 022

# The visual editor's bundle is committed (building the engine needs no
# Node); a release rebuilds it from the locked packages and refuses to
# ship when the committed one differs.
if [ "$SKIP_EDITOR" = 1 ]; then
  echo "release: skipping the editor bundle check (dry run, --skip-editor-check)"
elif command -v npm >/dev/null; then
  echo "== checking the visual editor bundle against editor/"
  scripts/build-editor.sh --check
elif [ "$DRY_RUN" = 1 ]; then
  echo "release: npm not found; skipping the editor bundle check (dry run only)"
else
  die "a release rebuilds the visual editor bundle to check it: install Node.js and npm"
fi

# Reproducible archives: fixed order, owners and times (the last commit's).
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || date +%s)}"
export SOURCE_DATE_EPOCH

# Reproducible binaries: no build path may reach the output. rustc remaps
# the workspace, cargo and rustup homes (and a target folder outside the
# workspace) in panic locations and debug info; the C compilers get the
# same maps for __FILE__. Two checkouts at different paths, with different
# target folders, give byte-identical binaries (ci.yml `reproducible`).
ROOT=$(pwd -P)
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
mkdir -p "$TARGET_DIR"
TARGET_ABS=$(cd "$TARGET_DIR" && pwd -P)
CARGO_HOME_ABS=$(cd "${CARGO_HOME:-$HOME/.cargo}" 2>/dev/null && pwd -P || echo "${CARGO_HOME:-$HOME/.cargo}")
RUSTUP_HOME_ABS=$(cd "${RUSTUP_HOME:-$HOME/.rustup}" 2>/dev/null && pwd -P || echo "${RUSTUP_HOME:-$HOME/.rustup}")
# Last matching map wins: the more specific target folder goes last.
MAPS="$CARGO_HOME_ABS=/cargo $RUSTUP_HOME_ABS=/rustup $ROOT=/hammerwright $TARGET_ABS=/target"
RUSTFLAGS=""
CMAPS=""
for m in $MAPS; do
  RUSTFLAGS="$RUSTFLAGS --remap-path-prefix=$m"
  CMAPS="$CMAPS -ffile-prefix-map=$m"
done
RUSTFLAGS="${RUSTFLAGS# }"
# __DATE__ and __TIME__ (mimalloc's verbose messages print them) as flags:
# zig's clang takes them from SOURCE_DATE_EPOCH, but zig's global cache of C
# objects is keyed on the flags and not that variable, so a build could get
# an object compiled at an earlier commit, with its time. In the flags they
# are part of the key. Spaces are written \040: CFLAGS are split on them.
C_DATE=$(date -u -d "@$SOURCE_DATE_EPOCH" '+%b %e %Y' | sed 's/ /\\040/g')
C_TIME=$(date -u -d "@$SOURCE_DATE_EPOCH" '+%H:%M:%S')
CMAPS="$CMAPS -Wno-builtin-macro-redefined -D__DATE__=\"$C_DATE\" -D__TIME__=\"$C_TIME\""
export RUSTFLAGS
# The build itself must not differ by machine: no incremental state, and
# cargo's own fingerprints stay inside the target folder.
export CARGO_INCREMENTAL=0

# A release binary must run with nothing else installed: no program
# interpreter (dynamic loader), no dynamic section or NEEDED libraries,
# and the machine the target names.
check_static() { # file target
  hdr=$(readelf -hW "$1") || die "$1 is not an ELF file"
  case "$2" in
    x86_64-*) want="Advanced Micro Devices X86-64" ;;
    aarch64-*) want="AArch64" ;;
  esac
  printf '%s\n' "$hdr" | grep -q "Machine: *$want" || die "$1 is not built for $2"
  readelf -lW "$1" | grep -q 'INTERP' && die "$1 asks for a program interpreter (not static)"
  readelf -dW "$1" | grep -q 'NEEDED' && die "$1 needs shared libraries (not static)"
  readelf -lW "$1" | grep -q 'DYNAMIC' && die "$1 has a dynamic section (not static)"
  if command -v file >/dev/null; then
    file -b "$1" | grep -q 'statically linked' || die "$1: file(1) does not report it statically linked"
  fi
  echo "   static: no interpreter, no dynamic section, $want"
}

rm -rf "$OUT"
mkdir -p "$OUT"
STAGE="$WORK/stage"

for target in $TARGETS; do
  if command -v rustup >/dev/null; then
    rustup target add "$target" >/dev/null 2>&1 || true
  fi
  tvar=$(printf '%s' "$target" | tr '-' '_')
  cflags="$CMAPS"
  # zig's clang turns evex512 off for a baseline x86-64 CPU, which breaks
  # libdeflate's runtime-selected AVX-512 functions; it only affects
  # functions that ask for AVX-512 in their target attribute, so the binary
  # still runs on any x86-64.
  case "$target" in x86_64-*) cflags="-mevex512$cflags" ;; esac
  eval "export CFLAGS_$tvar=\"\$cflags\""
  for preset in $PRESETS; do
    echo "== building $preset for $target"
    # cargo's messages name every crate it compiles, for the SBOM.
    set -- --release --locked -p engine-cli --target "$target" --message-format=json-render-diagnostics
    [ "$preset" = static ] || set -- "$@" --features "$preset"
    cargo zigbuild "$@" > "$WORK/messages.json"
    name="hammerwright-$VERSION-$preset-$target"
    rm -rf "$STAGE"
    mkdir -p "$STAGE/$name"
    check_static "$TARGET_DIR/$target/release/engine" "$target"
    cp "$TARGET_DIR/$target/release/engine" "$STAGE/$name/engine"
    cp LICENSE LICENSE-EXCEPTION.md LICENSE-MIT LICENSE-APACHE README.md SECURITY.md "$STAGE/$name/"
    # Modes from the checkout depend on the umask; fix them.
    chmod 0755 "$STAGE/$name" "$STAGE/$name/engine"
    chmod 0644 "$STAGE/$name/LICENSE" "$STAGE/$name/LICENSE-EXCEPTION.md" \
      "$STAGE/$name/LICENSE-MIT" "$STAGE/$name/LICENSE-APACHE" \
      "$STAGE/$name/README.md" "$STAGE/$name/SECURITY.md"
    printf 'Hammerwright %s, preset %s, target %s\n' "$VERSION" "$preset" "$target" > "$STAGE/$name/BUILD.txt"
    chmod 0644 "$STAGE/$name/BUILD.txt"
    find "$STAGE/$name" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
    tar -C "$STAGE" --sort=name --owner=0 --group=0 --numeric-owner \
      --mtime="@$SOURCE_DATE_EPOCH" -cf - "$name" | gzip -n -9 > "$OUT/$name.tar.gz"
    python3 scripts/sbom.py --messages "$WORK/messages.json" --preset "$preset" --target "$target" \
      --tag "v$TAG_VERSION" --binary "$STAGE/$name/engine" --out "$OUT/$name.cdx.json"
  done
done

echo "== checksums and signatures"
(cd "$OUT" && sha256sum -- *.tar.gz *.cdx.json > SHA256SUMS)
for f in "$OUT"/*.tar.gz "$OUT"/*.cdx.json "$OUT/SHA256SUMS"; do
  ssh-keygen -q -Y sign -f "$KEY" -n "$NAMESPACE" "$f"
done

echo "== verifying"
(cd "$OUT" && sha256sum -c --quiet SHA256SUMS)
for f in "$OUT"/*.tar.gz "$OUT"/*.cdx.json "$OUT/SHA256SUMS"; do
  ssh-keygen -Y verify -f "$ALLOWED" -I "$PRINCIPAL" -n "$NAMESPACE" -s "$f.sig" < "$f" >/dev/null \
    || die "signature check failed for $f"
done
python3 scripts/check-sbom.py --self-test "$OUT" || die "the SBOM check failed"

if [ "$DRY_RUN" = 1 ]; then
  cat > "$OUT/DRY-RUN" <<EOF
These files were signed with a throwaway key that no longer exists.
They are for testing scripts/release.sh only. Never publish them.
EOF
  cp "$ALLOWED" "$OUT/allowed_signers.dry-run"
  chmod 644 "$OUT/allowed_signers.dry-run"
fi

echo "release: done, $(ls "$OUT" | wc -l) files in $OUT/"
ls -l "$OUT"
