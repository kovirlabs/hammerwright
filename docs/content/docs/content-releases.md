+++
title = "Content releases"
description = "A set of drafts across many items, previewed as the whole site and published together, now or at a set time."
weight = 11
+++

A **release** gathers drafts of many items (a launch: new pages, an
updated article, a new author) so they are seen together before they go
out, and go out together. Releases come with the `workflow` feature (in
the `cms` and `app` presets) and live under **Releases** in the admin
(`/admin/releases/`). Not to be confused with
[the engine's own releases](/docs/releases/).

## Who does what

- **Editors** (anyone who may edit a content type) create releases, add
  and remove items of types they may edit, and preview them.
- **Admins and super-admins** schedule, unschedule and publish them. They
  hold no content rights (D039), so they cannot edit the items; the
  approval below is what lets them publish what editors prepared.

## Building a release

Add an item by its type and id or slug. The release takes the item's
**current draft** (its version) and remembers the published version it
replaces, if any. An item can be in one open release at a time; releases
publish drafts, so an already published item cannot be added.

Each item shows where it stands:

- **Approved, ready to publish**: its draft cleared its approval.
- **Waiting in review**, or **Needs approval**: send it for review as
  usual ([Review workflows](/docs/workflow/)). When the last step approves
  an item that is in a release, the item is marked approved for the
  release instead of being published. An item no workflow covers is
  approved when someone who may publish its type adds it.
- **Changed since approval**: the item was edited after it was added or
  approved. The release shows the warning until the new draft is taken
  (**Take the new draft**, which needs approval again) or the edit is
  undone.

## Previewing the whole site

**Preview the whole site** opens the site's home page with every draft of
the release shown as published: lists, related items and pages link to
each other as they will after publishing, and links between pages stay
inside the preview (`/admin/releases/<id>/preview/…`).

The preview is served on the admin's origin only, to signed-in people who
may see releases, with `Cache-Control: no-store` and `X-Robots-Tag:
noindex`. It is rendered on request and never written to the published
files, a fragment cache or a CDN. Template queries the preview's
in-memory copy of the site cannot answer (a search) show the published
content.

## Scheduling and publishing

Once every item is approved and unchanged, an admin can **Publish now**
or **Schedule** a time (UTC). Both ask for the
[publish re-check](/docs/admin/) and are recorded in the audit log.

Publishing writes every item in **one database transaction**: each is the
same versioned save as publishing it on its own (hooks, checks, revision,
audit row, webhooks). If any item fails (it was edited after approval,
a check refuses it), nothing is published, the release is marked
**Failed** with the reason, and it can be fixed and scheduled again. The
changes reach the publish listener together, so the node that holds the
publish lock rebuilds them in one batch.

Scheduled releases are published by the built-in job
`engine.releases.due`, which looks every minute and runs once across
nodes; the release's row is claimed inside the publishing transaction, so
even two nodes running the job at once publish it once. If every node was
down at the set time, the release is published when the first one starts,
and the log says the time was missed:

```text
releases: release #4 missed its time 2026-12-24T09:00:00Z (no node was running); published 12 item(s) 600 s late
```

## What is stored

`engine_releases` (name, state, time, who made and scheduled it, the last
error) and `engine_release_items` (type, id, the draft version it
publishes, the published version it replaces, the approved version) in the
site's own database, from the expand-only migration
`workflow/0003_releases`. They are this cell's editorial state, not site
data shared between sites (D040). The `rolled_back` state is reserved for
rolling a published release back.
