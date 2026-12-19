# Security policy

## Supported versions

Hammerwright is pre-1.0. Security fixes go into the latest release only; there
are no backports to earlier 0.x lines. Upgrade to the newest 0.x release to
receive fixes.

| Version | Supported |
| --- | --- |
| Latest 0.x release | Yes |
| Older 0.x releases | No |
| Unreleased `main` | Fixed as part of normal development |

From 1.0 on, the latest minor release of the current major version will be
supported, and this table will say for how long the previous major gets
security fixes.

## Reporting a vulnerability

**Please do not report security problems in public issues, pull requests,
chat rooms or the Fediverse.**

Report it privately through GitHub's private vulnerability reporting:

    https://github.com/kovirlabs/hammerwright/security/advisories/new

(or the **Report a vulnerability** button on the repository's **Security**
tab). Only the maintainers see the report, and the fix can be prepared in
a private fork attached to it.

Include as much as you can:

- the Hammerwright version or commit, and the features it was built with
  (`static`, `cms`, `app`, or the feature list);
- the PostgreSQL version if it matters;
- what an attacker can do, and what they need first (an account, a role,
  local access, a crafted upload ...);
- steps to reproduce, ideally a minimal site folder or a request sequence;
- whether you would like to be credited, and under which name.

If you cannot use GitHub, open a public issue that says only that you have
a security report and need another way to send it, with no details; a
maintainer will answer with one.

## What happens next

- We acknowledge your report within **5 working days**.
- We confirm or rule out the problem and tell you our assessment and a
  planned fix date, normally within **14 days**.
- We prepare the fix in private, then publish a release, an advisory in the
  release notes and `CHANGELOG.md`, and (for crates on crates.io) a
  [RustSec](https://rustsec.org/) advisory.
- We aim to publish within **90 days** of the report, sooner for problems
  that are easy to exploit. If a fix needs longer we agree a date with you.
- Reporters are credited unless they ask not to be.

Hammerwright is a small project led by one maintainer (see
[GOVERNANCE.md](GOVERNANCE.md)); these are targets, not a paid service
level.

## Safe harbour

We will not take legal action against, or ask a host or law enforcement to
act against, anyone who researches and reports a vulnerability in good
faith under this policy. Good faith means that you:

- test only against your own installation, a site you are allowed to test,
  or a local build; never against sites run by other people without their
  permission;
- do not read, change or keep other people's data beyond the least needed
  to show the problem, and delete what you saw once it is reported;
- do not degrade a service (no denial of service, spam or social
  engineering of people);
- give us a reasonable time to fix the problem before you publish it, as
  described above.

If you followed this policy and someone else makes a complaint about your
research, we will say publicly that your work was authorised by this
policy. If in doubt whether something is allowed, ask first through the
private reporting form.

This policy covers the Hammerwright project. Each site built with
Hammerwright is run by its own operator: its `/.well-known/security.txt`
names that operator's contact and policy, and testing a live site needs the
operator's permission.

## Scope

In scope: the `engine` binary and every crate in this repository, the
bundled templates and components, the example sites as shipped, the release
binaries and their signatures, and the deployment files in `deploy/`.

Out of scope: problems that need a malicious site developer (templates,
`site.toml` and Markdown files are trusted code, like any static site
generator's); vulnerabilities in a dependency that do not affect Hammerwright
(report those upstream; we track RustSec advisories with `cargo audit` and
`cargo deny` in CI); denial of service by sheer request volume, which belongs
to the front web server or CDN.

The security baseline Hammerwright aims for (auto-escaping, CSRF on every form,
`__Host-` cookies, Argon2id, rate limits, features not compiled in have no
routes) is described in the
[documentation](docs/content/docs/architecture.md#security) and in
[DECISIONS.md](DECISIONS.md). A way around any of it is a vulnerability.

## Security questionnaires

The [security overview](docs/content/docs/security-overview.md) answers the
questions customers usually ask, gaps included, and the
[accessibility conformance report](docs/content/docs/accessibility-conformance.md)
covers WCAG 2.2 A and AA.

## Verifying release binaries

Release binaries come with SHA-256 checksums and SSH signatures. How to
check them is described in
[docs/content/docs/releases.md](docs/content/docs/releases.md).
