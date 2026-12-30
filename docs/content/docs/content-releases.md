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
  and remove items they may edit, and preview them. An editor whose role is
  [limited](/docs/admin/#roles-limited-to-sections-or-languages) does so only
  for items inside the limits, sees the others by number, and can preview the
  release only if they may see all of it.
- **Admins and super-admins** schedule, unschedule and publish them. They
  hold no content rights (D039), so they cannot edit the items; the
  approval below is what lets them publish what editors prepared. No content
  role publishes, schedules or rolls back a release, limited or not, because
  that writes every item in it.

## Building a release

Add an item by its type and id or slug. The release takes the item's
**current draft** (its version) and remembers the published version it
replaces, if any. For a published item it takes the
[draft staged over the live page](/docs/admin/#a-draft-over-a-live-page),
which keeps serving until the release publishes; a published item without
one has nothing to release and cannot be added. An item can be in one open
release at a time.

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
- **The live page changed since this draft was made**: open the item,
  check the live version and save the staged draft over it, then take the
  new draft.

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

## Rolling back

An admin can **Roll back** a published release in one action, after the
publish re-check. Every item goes back to how it was before the release,
in one database transaction and one rebuild: an item that replaced a
published version gets that version back, published and at its old address
(a new version; the release's version stays in its history), and an item new in the release
goes back to draft, so its page, its feed entry and its sitemap entry
leave the site.

If someone edited an item after the release published it, the rollback
first shows a page listing those items. Rolling back anyway replaces
those edits too (they stay in each item's history). Items deleted since
are left as they are. A draft staged over an item after the release is
kept; as the live page has changed under it, it must be checked and saved
again before it can be published. The rollback is recorded in the audit
log.

A rolled-back release cannot be published again as it is. **Copy into a
new release** makes a new draft release with the same items, each at its
current draft, to review and publish again. A page the release had
replaced is live again, so what the release published there is staged over
it once more (or the newer staged draft is taken, if it has one). Other
items published since are left out.

## Scheduled unpublish

- **A release:** an admin sets **Unpublish at** (UTC). At that time every
  item of the release that is still published goes back to draft, in one
  transaction, and the release shows **Unpublished**. It can be copied
  like a rolled-back one.
- **One item:** anyone who may publish its type opens **Embargo and
  unpublish** on its edit page (`/admin/schedule/<type>/<id>/`) and sets
  **Unpublish at**.

Both run through the same job as scheduled publishing,
`engine.releases.due` (every minute, once across nodes: the row is claimed
in the unpublishing transaction). A failure keeps everything published,
clears the time and says why.

## Embargoes

An **embargo** holds an item, or every item of a release, until a time.
Before then it is never published, by anyone or any route, even if its
review approves it early:

- the content store refuses every save that would publish it (the admin,
  the API, the CLI, a workflow's last approval, a release), so it never
  reaches the pages, feeds, the sitemap or search;
- its webhook events are written to the delivery log but sent only once
  the embargo ends;
- previews of drafts exist only in the admin, behind the session.

Set an item's embargo on its **Embargo and unpublish** page (who may
publish its type; on a published item it holds the staged draft, so it
needs one), and a
release's under **Embargo and unpublish** on the release (admins). A
release cannot be scheduled, or published now, before its embargo ends;
a scheduled release whose time came during its embargo is published once
the embargo ends. Lifting an embargo early is allowed to the same people,
after the publish re-check, and audited; webhook events held by it are
still sent at the time it had.

## What is stored

`engine_releases` (name, state, time, who made and scheduled it, the last
error) and `engine_release_items` (type, id, the draft version it
publishes, the published version it replaces, the approved version) in the
site's own database, from the expand-only migration
`workflow/0003_releases`. They are this cell's editorial state, not site
data shared between sites (D040). `workflow/0004_rollback` adds the
version each item was published at, the unpublish and embargo times,
`engine_item_unpublish` (one item's unpublish time) and the
`unpublished` state. Embargoes are holds in `engine_publish_holds`
(`content/0005_holds`), which the content store reads whenever a save
would publish an item. `workflow/0006_staged` marks the members and
reviews that are about a staged draft; the drafts themselves are in
`engine_staged_drafts` (`content/0008_staged_drafts`). All are
expand-only.

## Checking it

```sh
scripts/check-campaign.sh
scripts/check-acceptance-v012.sh
```

The first runs a twenty-page campaign in two languages, embargoes and
scheduled unpublish, and a release of edits staged over live pages that
crosses the review workflow and the quality checks. At each stage it reads
the published pages, feed and sitemap, and for embargoes and staged edits
the search too.

The second runs that and the tests of every other editorial feature:
approvals, drafts over live pages, translation, the asset library, shared
content, environments and the quality checks. The steps run side by side
(`HAMMERWRIGHT_ACCEPTANCE_LANES` at once), and every failure is listed at
the end. The accessibility and phone checks follow, which take much longer;
in the host workflow, `acceptance-v012` runs it with `--in-host` and waits
for the jobs that run those. Both need Docker.
