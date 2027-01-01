+++
title = "Proving ground"
description = "What the v0.1.0 prep acceptance checks, and the steps a maintainer takes by hand on the test host before v0.1.0."
weight = 53
+++

v0.1.0 puts several sites on a test host, deployed and run by Ingotyard, and
sends scripted visitors at them. Before that, the work that prepares it
(roadmap item 13) is checked in one run:

```sh
scripts/check-acceptance-v010-prep.sh
```

It runs, or names the `host` workflow job that runs, each part:

| Part | How it is checked |
| --- | --- |
| Static musl binaries for x86-64 and ARM64, with mimalloc ([Releases](/docs/releases/)) | `scripts/release.sh --dry-run` twice, from two checkouts into two target folders: static (readelf), byte-identical binaries and archives, mimalloc linked |
| The idle memory limit on the musl binary (6,144 KiB anonymous memory) | `scripts/check-memory.sh` on the x86-64 release binary |
| The sites' slice, host reserve, storage floor and each site's memory ceiling ([Deployment](/docs/deployment/#many-sites-on-one-host)) | the units and plans in tests; `scripts/check-slice.sh`, one site taking every resource while its neighbour keeps answering (root on a throwaway machine, so the `slice` job) |
| Uniform refusals on account pages, with their timing | `scripts/check-refusals.sh` |
| The speed budget per layer ([Benchmarks](/docs/benchmarks/)) | `scripts/check-layers.sh` |
| The phone release gates: 360 and 390 px, Arabic (right to left), slow 3G, page sizes | `scripts/check-phone.sh` |
| Uploads that continue, and photos made smaller on the phone ([Media](/docs/media/)) | engine and media tests; the cut, reloaded and cancelled upload in `scripts/check-phone.sh` |
| The host-shell code for a single administrator ([Admin](/docs/admin/)) | engine test `role_code` |
| DKIM signing ([Jobs and mail](/docs/jobs-and-mail/)) | mail and engine tests |
| Swahili, Hindi and Bengali, and shaped social cards ([Languages](/docs/languages/), [SEO and sharing](/docs/seo/)) | engine tests |
| Ingotyard's role and cloud-init ([Deployment](/docs/deployment/#with-ansible-or-cloud-init-ingotyard)) | `scripts/check-ingotyard.sh` in an Ubuntu 26.04, a Debian 13 and a Rocky Linux 10 container: also the sites' slice and the supervisor the role installs |
| The load generator (`bench/proving-ground/`) | `bench/proving-ground/smoke.sh`: all four run shapes against a local engine |

It needs Docker. The `host` workflow's job `acceptance-v010-prep` runs it
with `--in-host`: the slice, refusals, layer, phone and Ingotyard checks then
run once, in their own jobs, which this one waits for.

## By hand, on the test host

These steps change a real machine, use a real account or need hardware CI
doesn't have, so no check runs them. A maintainer does them once before
v0.1.0 and writes down what they saw in the release's notes for maintainers.

1. **LXD.** On the test host, run `lxd init` yourself and choose its
   storage pool and network. The scripts never run it: it changes the
   host's network and disks.
2. **Names and certificates.** Give each test site a `.test` name in the
   hosts file of every machine that sends visitors, and trust the front
   door's local root certificate there (or give it to the load generator as
   `ca` in its targets file). The load generator refuses anything but
   loopback, private addresses and `.test` names.
3. **Payment sandbox.** Put the payment provider's sandbox credentials in
   the test site's environment (never in a file in the repository), then
   take one payment, one donation, one subscription and one refund through
   the sandbox. CI uses only the fake provider.
4. **One cheap Android phone.** The spot check in
   [Releases](/docs/releases/#how-releases-are-made): sign in with a passkey,
   edit and save an item, retry a job, switch to Arabic, type with the
   on-screen keyboard open, over the phone's own mobile connection.
5. **A Raspberry Pi 5 (16 KiB pages).** Copy the ARM64 release binary to a
   Pi 5 running a kernel with 16 KiB pages, check `getconf PAGESIZE` says
   16384, and run `scripts/check-memory.sh PATH` against it. The binaries
   are built for 16 KiB pages but CI runs only 4 KiB ones.

A Proxmox VE server for the test host can be made with OpenTofu
(`deploy/ingotyard/tofu/proxmox/`, see [Deployment](/docs/deployment/#with-ansible-or-cloud-init-ingotyard));
it needs the maintainer's own Proxmox host with KVM.
