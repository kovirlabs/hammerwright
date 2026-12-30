+++
title = "Review workflows"
description = "Configurable approvals: multi-step review per content type and section, roles or named reviewers, quorums, assignments, due dates, threaded comments and notifications."
weight = 10
+++

Engines with the `workflow` feature (in the `cms` and `app` presets) let
people who may edit a type but not publish it send a draft for review. With
no workflow defined, review has one step: everyone who may publish the type
is notified, and one of them approves (the item is published) or sends it
back. See [the admin](/docs/admin/#review-before-publishing).

A **workflow** gives the items of a content type, or of one section of it,
several review steps in order.

## Defining a workflow

Admins and super-admins define workflows under **Workflows**
(`/admin/workflows/`). Each workflow has:

- **A content type**, and optionally **a section**: leave it empty for the
  whole type, write `path:/news-` for items whose slug starts with
  `news-`, or `term:Policy` for items tagged with the term *Policy*. A
  workflow for a section is used before the one for the whole type.
- **Ordered steps.** Each step has a name and names either **a role** or
  **one person** (by email). The role is matched by name: `editor`, or a
  role made under **Roles**. Developers, admins and super-admins hold no
  content rights (D039), so they are not offered.
- **A quorum** per step: how many different people must approve it before
  it moves on (1 by default; always 1 for a step of one person).
- **Hours the step may take** (72 by default), from which its due date is
  set when the step starts.

The last step's approval publishes the item, so its people must be allowed
to publish the type. Approving the last step publishes through the normal
versioned save (if someone saved the item meanwhile, nothing is published)
and asks a privileged account to confirm it is still them, as every
publish does.

Saving a workflow replaces its steps. Items already in review keep their
step number (cut back to the last step if there are fewer now). Deleting a
workflow leaves its items in review with the one-step review. Items sent
before a workflow existed finish the review they started with.

## People and limits

A role can be [limited to sections or
languages](/docs/admin/#roles-limited-to-sections-or-languages). A person can
then decide a step only for items inside those limits, also when the step names
their role or their account. Both the live version and the draft in review must
be inside. Items outside don't show on their Review page, they can't be
assigned to them, and they get no notices about them. If a step's assignee can
no longer act on the item, its notices go to everybody else who can.

The Workflows page warns when **nobody can complete this step**: fewer active
accounts than its quorum hold a role that may act on it, counting each role's
rights and whether its limits can meet the workflow's section. It can't tell
whether a term's items also fall in another section, so it doesn't warn there.

## Going through the steps

When an item is sent for review, its first step starts: the step's people
are notified, and the item shows on their **Review** page. On the item's
edit page they see the steps, which one is current, who it is assigned to
and when it is due.

- **Approve this step** counts one approval. When the quorum is reached
  the next step starts: approvals are cleared, the new step's people are
  notified and a new due date is set. The person who sent the item cannot
  approve it.
- **An edit starts the steps again.** An approval is of the text the
  approver saw. When the draft is saved after a step was approved, the
  review goes back to its first step, the approvals given so far no longer
  count, and the first step's people are notified. An approval sent from a
  page opened before the edit is refused.
- **Send back for changes** ends the review at any step. The author is
  told at which step, with the note.
- **Reassign** gives the current step to one of its people. That person is
  notified, and the item shows as *assigned to me* for them. Anyone of the
  step's people, or an admin, can reassign it.

## Quality checks before publish

The last step's approval (**Approve and publish**) and every release
publish first check the page as the public would see it: the draft
rendered by the site's own templates, signed out. The checks read the
page's `<main>` (the content; the theme's header and footer are the
theme's to fix) and its `<title>`, description and `lang`:

| Check | Fails when | Default |
| --- | --- | --- |
| Broken internal link | a link to a page of the site that is neither published nor a draft of the same release, and has no redirect to another address (`410 Gone` counts as broken) | blocks |
| Image without alt text | an `<img>` with no or empty `alt` | blocks |
| Heading level skipped | a heading more than one level below the one before (h2, then h4) | warns |
| Title missing or too long | no `<title>`, or more than 60 characters | warns |
| Description missing or too long | no description, or more than 160 characters | warns |
| Language not set | `<html>` without `lang` | warns |

External links are listed under the results, never fetched. Links to
files, the admin and other schemes (`mailto:`) are not checked.

Each workflow sets each check to **Blocks** or **Warns** for its type and
section (the *Quality checks before publish* fields of its form); types
without a workflow use the defaults.

- **A block** refuses publishing, and nobody can waive it: fix the page
  and approve again. Admins, super-admins and developers hold no content
  rights and cannot waive anything either.
- **A warning** needs a reason from the person approving the last step
  (who must be allowed to publish the type). The reason and the warnings
  are kept in the audit log.

The results panel is on the item's edit page for the last step's
reviewers, with each finding's label, its severity in words and what to
do. A draft that belongs to an open release is checked against the
release's whole site, so links to the release's other drafts count.

A release is checked as a whole site when it is published, now or at
its time. A block refuses it: the release is marked **Failed** with the
findings, and nothing is published. A scheduled release that fails is
held the same way and the people who made and scheduled it are told
(`release_held`). Warnings do not stop a release (each member's warnings
were accepted with a reason at its last approval); they are noted in the
publish's audit entry. **Run the quality checks** on the release page
shows the panel at any time.

The pages are rendered by a server: a worker started with `engine jobs
work` (no server) leaves due releases to a server's worker.

## The Review page

`/admin/review/` shows cards, one column on a phone:

- **Assigned to me:** steps assigned to you, or naming you.
- **My team:** steps your role may act on.
- **Overdue:** steps of yours or your team's past their due date.
- **Sent by me:** your own requests.

Every action is a labelled button or link; nothing needs hovering.

## Comments

Everyone who may edit or publish the type can comment on an item, and
reply to a comment; replies are shown under what they answer. A comment
has up to 4000 characters. Comments stay after the item is published. Each
one is in the item's review history and in the audit log (who and when;
the text stays with the item).

## Notifications

With `mail` they are emails; without an SMTP server they go to the server
log:

| When | To | Template |
| --- | --- | --- |
| A step starts, or is reassigned | its people (or the assignee) | `workflow_assigned` |
| A step is due within 24 hours | its people (or the assignee) | `workflow_due` |
| A step is past its due date | its people (or the assignee) | `workflow_due` |
| The item is sent back or published | the author | `workflow_decision` |
| One-step review: an item is sent | everyone who may publish it | `workflow_review` |

The due-soon and overdue notices come from the built-in job
`engine.workflow.due` (needs the `jobs` feature), which runs every 15
minutes, once across all nodes. Each notice goes out once per step.

A site overrides any of these templates in `templates/mail/`.

## Edits to published pages

A [draft staged over a live page](/docs/admin/#a-draft-over-a-live-page)
goes through the same review. The steps, the preview and the quality
checks are about the draft; the live page keeps serving until the last
approval publishes the draft (or clears it for its release). If the live
page changed meanwhile, the approval is refused until the draft is saved
over the new version. Publishing or discarding the draft by other means
ends the review.

## What is stored

Workflows, steps, approvals, comments and the review history are tables of
the site's own database (`engine_workflow*`). They are this cell's
editorial state, not site data that is shared between sites (D040).
