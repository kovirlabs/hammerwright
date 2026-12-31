+++
title = "Environments"
description = "Moving configuration and content between a site's development, staging and production copies with versioned bundles: export, a dry-run diff, and an apply in one transaction."
weight = 12
+++

A site often runs as several copies: development on a laptop, staging for
review, production for the public. Each copy has its own database, its
own accounts and its own secrets. An **environment bundle** moves
configuration and content from one copy to another in a controlled way:
you export it from one copy, look at what it would change on the other,
and apply it there.

Nothing reads another copy's database. The bundle is a file that you (or
your deploy pipeline) carry between them, and each side runs with its
own login and database only.

## What a bundle carries

A bundle is a zip file with a `manifest.json`. The manifest names the
bundle format and its version, the engine that made it, the migrations
applied on the source, and a SHA-256 for every other entry. An import
refuses a bundle whose entries do not match their hashes, that holds
anything the manifest does not list, or that has a path outside the
bundle's own parts.

| Part | What | Who may apply it |
| --- | --- | --- |
| Build | `types/`, `components/`, `templates/`, `forms/` and `static/css/` files; the `[ui]` tables of `site.toml` (design tokens); forms made in the admin | developer, admin, super-admin |
| Configuration | feature flags; hand-made redirects; workflow definitions | admin, super-admin |
| Content | chosen items or a release's items, with their translations; media files by hash | anyone who may create and edit each type in it |

**Never in a bundle:** credentials, secrets, sessions, users, the audit
log and form submissions. A site's secrets stay in that site. Fields a
type marks `sensitive = true` are left out of the export. An import
refuses:

- an entry under a name such as `secrets`, `users`, `sessions`, `audit` or
  `submissions`, and key or certificate files;
- a configuration entry with a key that looks like a secret (`secret`,
  `password`, `token`, `api_key`, `client_secret`, `*_secret` and so on);
- a value for a field the target's type marks `sensitive`.

A workflow step that names one account is carried as "one account". The
target keeps its own account for that step, since accounts are never
carried.

## Exporting

```sh
# Everything configurable:
engine env export --config --out config.zip
# Only the build parts (for a developer to hand over), or only flags,
# redirects and workflows:
engine env export --config build --out build.zip
engine env export --config operate --out operate.zip
# Content: a whole type, chosen items by slug, or a release:
engine env export --content article --content author --out content.zip
engine env export --content article:spring-sale,opening-hours --out two.zip
engine env export --content release:12 --out release.zip
```

Content items carry their translations (the whole language group) and
their media files, which are matched by SHA-256 on the target. A file that is
new there brings its description, title, caption, credit, keywords, rights and
focal point, but not its folder; one the target already has keeps its own. A relation
to another item is carried by that item's slug. Export the related type
too (`--content author`), or make sure it already exists on the target.

## The dry run

```sh
engine env import bundle.zip --dry-run
```

This prints one line per change and a summary, and changes nothing:

```text
+ added       build   templates/promo.html
~ changed     build   types/article.toml  (restart the site to load it)
- removed     config  redirect /old-offer/
+ added       content article/spring-sale (en)  (as a draft)
! conflicting content article/opening-hours  (edited here after the bundle's copy: this site's edit wins (overwrite to replace it))
1 added, 1 changed, 1 removed, 1 conflicting
```

- **Added** and **changed** are applied.
  A change to an item that is published here is staged as a
  [draft over it](/docs/admin/#a-draft-over-a-live-page); the live page
  does not change. A release bundle's new release takes that draft.
- **Removed**: the configuration a full export carries (files, flags,
  hand-made redirects, forms made in the admin) is the source's whole
  set, so what only this copy has is removed. Content is never removed.
- **Conflicting** is left as it is:
  - an item edited here after the bundle's copy (this site's newer edit
    wins, unless `--overwrite`);
  - an item in this site's [archive](/docs/admin/#the-archive), also with
    `--overwrite` (restore it first);
  - a workflow definition only this copy has (items may be in review
    under it; remove it in the admin);
  - content of a type this copy does not have yet.

## Applying

```sh
engine env import bundle.zip --apply [--overwrite]
```

The import first checks that every migration the source had is applied
here. If one is missing, run `engine migrate` with the same engine first.
Then it applies the whole diff in **one transaction**: either all of it is
kept, or none of it. Site files are written next to their place and moved
in once the transaction is kept. One audit entry records the import, and
each saved item has its own revision and audit row as usual.

Imported content **lands as drafts, never published**, so the
[quality checks](/docs/workflow/#quality-checks-before-publish) and the
[review workflow](/docs/workflow/) still apply. A bundle made from a
release becomes a new draft release named "<name> (imported)" holding the
imported items, ready to be approved and published as a whole
([content releases](/docs/content-releases/)).

New types, forms and design tokens are read when the site starts. The
import tells you when to restart it. Run `engine types sync` and `engine
migrate` for a changed type as usual ([content types](/docs/content-types/)),
then import content of that type.

## In the admin

**Environments** (`/admin/environments/`) does the same from a phone:
upload a bundle, read the diff (one card per change, its kind in words),
and apply it. The page, the upload and the apply each ask for a fresh
passkey check when the last one is more than a few minutes old. Which parts
you may apply follows your role, as in the table above. A bundle with a
part your role does not cover shows the diff and says which part, but
cannot be applied by you. The checked bundle is kept for your account for
a day, so applying it needs no second upload. It is applied once.
An account has one bundle waiting; a new upload replaces it.

The import checks what it carries as the admin does: redirects and form
definitions by the same rules, the design tokens as `[ui]` tables and
nothing else of `site.toml`, and content field by field against your
role. A private file stays private on the target.

To keep one item in several different sites, use [shared
content](/docs/shared-content/) instead: a bundle is a copy made once.

## Limits

A bundle may be up to sixteen times this machine's CSV import size (at
least 16 MiB, at most 256 MiB), and twice that once unpacked, with at
most 20,000 entries. Encrypted and zip64 entries are refused.
