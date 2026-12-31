+++
title = "Lists, bulk actions and CSV"
description = "The admin's contrib set: list filters kept in the URL, bulk actions, editing in place, CSV export and import of content and app models, object-level permissions and flash messages."
weight = 32
+++

The admin's tools for working with many items at once, and with single
items more finely. Every save here goes through the same path as the
edit form ([model lifecycle](/docs/model-lifecycle/)): validation rules,
hooks, the audit log and outbound webhooks apply to each item.

## List filters

- **Filters:** a type's list filters by title, status, who created the
  item, and by fields: those with a short list of choices (`select`,
  `boolean`, `relation`) and the type's list columns. Text fields match
  when they contain the value (ignoring case); every other kind must be
  equal.
- **In the URL:** `?q=&status=draft&author=ann@example.org&f.price=12`,
  so a filtered list can be bookmarked, shared and reloaded, and the
  pages of a filtered list keep the filter. With JavaScript, the list
  follows each change at once (htmx) and the address bar follows too.
- **Columns:** a type file names the fields shown as columns:

  ```toml
  # types/product.toml
  [admin]
  list = ["price", "in_stock"]
  ```

## Bulk actions

Tick items in a list, then choose:

- **Publish** or **unpublish** (needs the right to publish). Publishing a
  published item publishes the draft staged over it;
- **Set a field** to one value (a simple field: text, number, yes/no,
  choice, date, link). On a published item the change is staged
  ([a draft over a live page](/docs/admin/#a-draft-over-a-live-page));
- **Archive**, or **Restore from the archive** in a list filtered to
  *Archived* (needs the right to publish; [the archive](/docs/admin/#the-archive)).
  An item in an open release or in review is not archived, with the reason;
- **Delete** (asks once more, listing the items).

What happens:

- **One item at a time:** each item is saved through the content store
  with the version it had, so validation, hooks, its own audit row and its
  own webhook event apply exactly as for a single save.
- **One batch:** every audit row and webhook event of the action carries
  the same `batch` id (`b-` and twelve hex digits). The result screen
  links the audit log filtered to that batch.
- **Failures stay alone:** an item that fails (not valid, changed by
  someone meanwhile, deleted, not allowed) is left as it was and listed
  with the reason; the others are saved. An item already in the asked
  state is left alone and listed as such.
- **At most 500 items** per action.

## Editing in place

- A list column of a simple field has an **Edit** link in each row.
- With JavaScript the cell becomes a small form; saving puts the new
  value back in the cell and the message in the page's live region.
  Without JavaScript the link opens a one-field form that saves and goes
  back to the list.
- On a published item the form opens the staged draft if there is one, and
  saving stages the change; the cell then says *staged, not live yet*.
- The save carries the version it was shown with: a change made by
  someone else meanwhile is a conflict, never an overwrite.

## CSV export and import

**Content types:**

- **Export:** *Export as CSV* on a list exports the items that match the
  list's filters, with the fields the user may see: `id`, `slug`,
  `status`, then the fields. `terms` are names separated by commas,
  relations and media are ids, `blocks` their JSON.
- **Import:** *Import from CSV*. A row with an `id` changes that item,
  one without creates one. A column that is there sets its field (an
  empty cell empties it); a column that is not leaves the field alone.
- **Published items:** a row that changes one is staged as a draft over it,
  also when its `status` column says `published` (an export writes that
  for every live item). `status` = `draft` unpublishes it. Publish the
  staged changes in bulk from the list, or import with `--publish`.
- **Commands:** `engine content export TYPE [--published] [--out FILE]`
  and `engine content import TYPE FILE [--dry-run] [--publish]`.

**App models** (administrators, **App models** in the admin):

- **Export:** each model's rows, every column except secrets (named like
  one or declared sensitive).
- **Import:** a row with the key column updates that row, one without
  creates one; an empty cell is `NULL`, the database converts the rest
  to each column's type. Rows go through the model's rules and hooks.

**Both:**

- **Preview and dry run:** an import checks every row first, with the
  same rules a save uses, and reports each row: *would create*, *would
  update*, or *failed* with the reasons. A dry run saves nothing. A real
  import saves the rows that pass, one at a time, each audited, all
  sharing one batch id; a failed row never stops the others.
- **Formula injection:** a cell that starts with `=`, `+`, `-`, `@`, a tab
  or a carriage return is exported with a `'` in front, so a spreadsheet
  shows it as text and never runs it as a formula. Import takes that `'`
  off again, so an export imports back unchanged.
- **Limits sized from the machine:** an import takes a file of up to
  1/128 of memory (1 to 64 MiB) and one row per 128 bytes of that (at
  most a million); `[limits] csv_import_mb` changes it, and
  `engine doctor` shows the values. The limit is checked while the file
  is read, before anything is parsed.
- **Rights:** importing creates only with the right to create, changes
  only items the user may edit, and changes status only with the right to
  publish.

## Object-level permissions

Roles give rights on a whole content type. An item's **Who may work on
it** page (for those who manage accounts, `roles` feature) adds rights on
that one item:

- **For** a role, or one account (by email).
- **Rights:** see, edit, publish, delete. Every right includes seeing.
  Creating is a right on a type, never on one item.
- **Only adds:** a grant never takes away what a role allows.
- **Everywhere:** the admin (lists, the edit form, history, delete,
  editing in place), bulk actions (checked per item), CSV (export of
  what the user may see, import per row), the JSON API and the console
  (`engine console --as EMAIL`).
- **Cheap:** a session carries a summary of its account's grants per type
  (one query when it is read), so menus and type checks cost nothing more.
  A list of a type the roles do not open is filtered in SQL: no query per
  row. A page about one item, or a bulk action on many, reads exactly
  those items' grants in one query.
- **Audited:** each grant and removal is in the audit log (`source`
  `grant`). Deleting an item removes its grants.

### The console as an account

`engine console --as ann@example.org` checks every `\content` command
against that account's roles, their limits and its object grants (a list shows what it may
see; a change it may not make is refused). Raw SQL and named queries are
refused in that mode: they would bypass both. Without `--as`, the console
is the site's owner at a shell, as before.

## Flash messages

- After an action that moves to another page (a save, a delete, a bulk
  action, a redirect added), the next page shows one short message:
  "Saved.", "Redirect from /promo/ added.".
- It travels in a cookie that lives a minute (`__Host-hammerwright_flash`,
  `HttpOnly`, `SameSite=Lax`): the address stays clean, and reloading the
  page does not show it again.
- **Accessible:** it is printed in a polite live region
  (`role="status"`), which a screen reader announces without moving
  focus; nothing takes the keyboard away from where the person was. The
  region is always in the admin's pages, so a message swapped into it by
  htmx (editing in place) is announced too.
- **Visitors:** a [form](/docs/forms/) whose `redirect` sends visitors to
  another page carries its success message there as a flash message,
  which the built-in layout shows on pages rendered per request. A page
  that shows one is never cached.
