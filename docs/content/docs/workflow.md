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
  whole type, write `path:/news/` for items whose address starts with
  `/news/`, or `term:Policy` for items tagged with the term *Policy*. A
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

## Going through the steps

When an item is sent for review, its first step starts: the step's people
are notified, and the item shows on their **Review** page. On the item's
edit page they see the steps, which one is current, who it is assigned to
and when it is due.

- **Approve this step** counts one approval. When the quorum is reached
  the next step starts: approvals are cleared, the new step's people are
  notified and a new due date is set. The person who sent the item cannot
  approve it.
- **Send back for changes** ends the review at any step. The author is
  told at which step, with the note.
- **Reassign** gives the current step to one of its people. That person is
  notified, and the item shows as *assigned to me* for them. Anyone of the
  step's people, or an admin, can reassign it.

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
| One-step review: an item is sent | everyone who may publish | `workflow_review` |

The due-soon and overdue notices come from the built-in job
`engine.workflow.due` (needs the `jobs` feature), which runs every 15
minutes, once across all nodes. Each notice goes out once per step.

A site overrides any of these templates in `templates/mail/`.

## What is stored

Workflows, steps, approvals, comments and the review history are tables of
the site's own database (`engine_workflow*`). They are this cell's
editorial state, not site data that is shared between sites (D040).
