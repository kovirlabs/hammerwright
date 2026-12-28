+++
title = "Releases and verification"
description = "Prebuilt engine binaries for each preset, and how to check their checksums and signatures before running them."
weight = 51
+++

Each release has prebuilt `engine` binaries for Linux, one per preset and
processor:

```text
hammerwright-<version>-static-x86_64-unknown-linux-musl.tar.gz
hammerwright-<version>-cms-x86_64-unknown-linux-musl.tar.gz
hammerwright-<version>-app-x86_64-unknown-linux-musl.tar.gz
hammerwright-<version>-<preset>-aarch64-unknown-linux-musl.tar.gz   (Raspberry Pi 4/5, ARM servers)
hammerwright-<version>-<preset>-<target>.cdx.json              (what is in that binary, one per archive)
SHA256SUMS
*.sig                                                          (one signature per file)
```

Each archive holds the `engine` binary, the licences (`LICENSE`,
`LICENSE-EXCEPTION.md`, `LICENSE-MIT`, `LICENSE-APACHE`), the README and
`SECURITY.md`. The binaries are static (musl): they need no C library, no
dynamic loader and no other package, and run on any 64-bit Linux kernel
for their processor, whatever the distribution. For another feature set,
build from source (`cargo build --release --features ...`).

Their memory allocator is mimalloc: under load it is about a third faster
than musl's own and keeps less memory afterwards. It has defaults for a
small server, so there is nothing to set; mimalloc's `MIMALLOC_*`
environment variables still work, and `engine doctor` names the allocator
in use. A build from source for glibc uses glibc's. The ARM64 binaries are
built for kernels with 4 KiB and 16 KiB pages (Raspberry Pi 5), but have not
been run on 16 KiB ones yet; that run is one of the steps done by hand on the
[proving ground](/docs/proving-ground/#by-hand-on-the-test-host).

## Verifying a download

Releases are signed with an SSH key (`ssh-keygen -Y sign`), so checking
them needs only OpenSSH 8.1 or later, which every current Linux and macOS
has. The public key is in
[`release/allowed_signers`](https://github.com/kovirlabs/hammerwright/blob/main/release/allowed_signers)
in the repository; compare it with the copy on the project website before
you trust it the first time.

```sh
V=0.6.0 F=hammerwright-$V-cms-x86_64-unknown-linux-musl.tar.gz
# 1. The signature of the checksum file, then the checksum of your archive.
ssh-keygen -Y verify -f allowed_signers -I hammerwright-release -n hammerwright-release \
  -s SHA256SUMS.sig < SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
# 2. Or check the archive's own signature directly.
ssh-keygen -Y verify -f allowed_signers -I hammerwright-release -n hammerwright-release \
  -s "$F.sig" < "$F"
```

A good signature prints `Good "hammerwright-release" signature for
hammerwright-release with ED25519 key SHA256:...`; anything else means the file
is not the one the project released. Do not run it.

Then check that the binary is the static one you expect:

```sh
tar -xzf "$F" && cd "${F%.tar.gz}"
file engine    # ELF 64-bit LSB executable, x86-64, ..., statically linked, stripped
ldd engine     # not a dynamic executable
./engine --version
```

`ldd` must say `not a dynamic executable` (some versions say `statically
linked`); a list of libraries means it is not a release binary.

## What is in a binary (SBOM)

Beside each archive is its software bill of materials: the same name with
`.cdx.json`, in the [CycloneDX](https://cyclonedx.org) 1.6 JSON format. It
lists what is in that one binary, for its preset and processor:

- every Rust crate compiled for it: name, version, licence, download
  address and the checksum from `Cargo.lock`;
- the C code bundled in crates (mimalloc, libdeflate, brotli, and
  BoringSSL's code in `ring`, which has no version number of its own);
- musl, libunwind, Rust's standard library and the crates inside it;
- the JavaScript and CSS served from the binary, with each npm package in
  the visual editor's bundle.

Entries with `"scope": "excluded"` are not in the binary. They were used to
build it: build scripts, procedural macros and their dependencies, and the
compilers (rustc, zig, cargo-zigbuild). Test-only dependencies are left out.

`SHA256SUMS` covers the file and it has its own signature, so verify it like
an archive, with `F=hammerwright-$V-cms-x86_64-unknown-linux-musl.cdx.json`
in the commands above. It also names the binary it describes; these two must
print the same checksum:

```sh
jq -r '.metadata.component.hashes[0].content' "$F"
sha256sum engine    # the one from the archive
```

To look for known vulnerabilities, give the file to any scanner that reads
CycloneDX, for example one of:

```sh
osv-scanner scan -L "$F"
grype "sbom:$F"
trivy sbom "$F"
```

The SBOM doesn't change after the release but the vulnerability databases
do, so scan again from time to time. When reading the result:

- A finding says that a version is affected, not that Hammerwright uses the
  affected part. Check the entry's scope first: some scanners also report
  build-only entries, and others skip them.
- Scanners match Rust crates and npm packages well, and bundled C code less
  well. For musl, mimalloc, libdeflate, brotli and BoringSSL, also look at
  those projects' own advisories.
- Report a vulnerability that does affect Hammerwright as `SECURITY.md`
  describes.

## Rebuilding a release yourself

Release builds are reproducible: building the tagged commit gives the same
bytes as the published archive, so you can check a binary without trusting
the build machine. You need git, rustup (the toolchain in
`rust-toolchain.toml` is installed for you), Python 3 with `venv`, and GNU
tar and gzip.

```sh
git clone https://github.com/kovirlabs/hammerwright && cd hammerwright
git checkout v$V
scripts/release.sh --dry-run --skip-editor-check --presets cms \
  --targets x86_64-unknown-linux-musl --out /path/to/rebuild
sha256sum /path/to/rebuild/*.tar.gz /path/to/rebuild/*.cdx.json    # compare with the published SHA256SUMS
```

The dry run signs with a throwaway key, so only the checksums of the
archives and SBOMs are comparable, not the signatures. The script maps every build path (the
checkout, the cargo and rustup homes, the target folder) to a fixed name,
so where you clone does not matter.

## How releases are made

For contributors: a release is a tag `v<version>` matching the workspace
version in `Cargo.toml`, with a pre-release in short form (`0.0.9-alpha` is
tagged `v0.0.9a`); `hammerwright.manifest.toml` lists each component's
version and release stage. The release workflow
(`.github/workflows/release.yml`) runs `scripts/release.sh`, which builds
every preset for `x86_64-unknown-linux-musl` and
`aarch64-unknown-linux-musl` with cargo-zigbuild and a pinned zig
(`scripts/release-tools.sh`, exact versions and wheel hashes), refuses any
binary that `readelf` shows with a program interpreter, a dynamic section or
a `NEEDED` library, writes reproducible archives (remapped build paths,
fixed file order, modes, owners and times), an SBOM for each
(`scripts/sbom.py`), `SHA256SUMS`, and a signature for each file, then
verifies them against `release/allowed_signers`. `scripts/check-sbom.py`
then fails the run when an SBOM is missing, is not valid CycloneDX, or lists
other crates than `cargo tree` shows for the same features and target. A
new crate that compiles C code stops the build until `scripts/sbom.py` can
name that code. The private
key exists only as the CI secret `RELEASE_SIGNING_KEY`. On every pull
request, the ci job `reproducible` builds the static preset twice, from two
checkout paths into two target folders, and fails on any byte difference in
the binary, the archive or the SBOM.

Before the tag:

1. The `ci` and `host` workflows are green on the commit to be tagged.
   `host` includes the phone gate (`scripts/check-phone.sh`): tap targets,
   sideways scrolling, page sizes, slow 3G, right-to-left and an upload whose
   connection is cut, with
   screenshots in its `phone-check` artifact.
2. Spot check by hand on one cheap real Android phone, over HTTPS and the
   phone's own mobile connection: sign in with a passkey, open the
   dashboard, find an item in a content list, change and save it, retry a
   job, then switch the language to Arabic and look at the same pages. Type
   into a form with the on-screen keyboard open. Write the phone, its
   Android and browser versions and anything wrong in the release's notes
   for maintainers. CI does not run this step; it shows what an emulated
   phone can't (the real keyboard, touch, the passkey prompt).

What protects the key and the artefacts:

- The workflow runs only on a pushed `v*` tag (no manual runs), and the
  script refuses to sign without `HAMMERWRIGHT_RELEASE_TAG`. Only maintainers may
  push `v*` tags (protected tags). The secret sits in the `release`
  environment, with required reviewers and deployments limited to `v*`
  tags.
- Release builds restore no cache and start from an empty `target`
  folder, building with `--locked`, so nothing another branch wrote can end
  up in a signed binary.
- The release runner (`HAMMERWRIGHT_RELEASE_RUNNER`) is a clean, ephemeral
  machine that runs nothing else. It is never the host-mode runner that CI
  uses for its test containers (`HAMMERWRIGHT_DOCKER_RUNNER`, `host.yml`) and
  never a runner that takes pull-request jobs (`ci.yml`).

The settings that enforce this live in the forge and the runners, not in
the repository; `CONTRIBUTING.md` ("CI runners") lists what the owner must
configure.

To test the script locally without the real key:

```sh
scripts/release.sh --dry-run --presets static   # throwaway key, both targets
```

The output in `dist/` then carries a `DRY-RUN` file and the throwaway public
key; it must never be published.
