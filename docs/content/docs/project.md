+++
title = "The project"
description = "Where Hammerwright lives, how to contribute, how decisions are made, and how to report a security problem."
weight = 52
+++

Hammerwright is open source, part of Kovir Labs. The engine is under the GNU
Affero General Public License, version 3 or later, with an exception (a draft,
pending legal review) for what you build on top of it: App crates using the
documented `App` registration API, WebAssembly plugins, themes, templates,
content and configuration, and programs that talk to a site over HTTP, the
API or MCP stay under terms of your choice. The editor's sources, the themes
and the examples are MIT OR Apache-2.0. See `LICENSE-EXCEPTION.md`. The
repository is on GitHub,
[github.com/kovirlabs/hammerwright](https://github.com/kovirlabs/hammerwright).

- **Contributing:** how work flows, the checks to run, the project rules
  (feature discipline, the statement catalogue, the decision log) and the
  issue labels, including `good first issue` per crate:
  [`CONTRIBUTING.md`](https://github.com/kovirlabs/hammerwright/blob/main/CONTRIBUTING.md).
- **Governance:** a single project lead for now, a small maintainer team
  once there are regular contributors, and how that change happens:
  [`GOVERNANCE.md`](https://github.com/kovirlabs/hammerwright/blob/main/GOVERNANCE.md).
- **Security:** report problems privately, never in a public issue:
  [`SECURITY.md`](https://github.com/kovirlabs/hammerwright/blob/main/SECURITY.md).
  Release binaries are signed; see [releases](/docs/releases/).
- **How it works:** the [architecture guide](/docs/architecture/), and the
  reasons behind each design choice in
  [`DECISIONS.md`](https://github.com/kovirlabs/hammerwright/blob/main/DECISIONS.md).
- **What changed:**
  [`CHANGELOG.md`](https://github.com/kovirlabs/hammerwright/blob/main/CHANGELOG.md).
