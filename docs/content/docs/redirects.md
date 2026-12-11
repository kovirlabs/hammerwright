+++
title = "Redirects"
description = "The redirects manager: 301, 302 and 410 answered from the published output with no database query, loops and unsafe targets refused, a redirect when a slug changes, CSV import and export."
weight = 31
+++

Addresses change: a page is renamed, a section moves, a campaign link
needs a short form. The redirects manager keeps the old addresses
working.

## Where redirects live and how they are answered

- **Kept** in the site's database (`engine_redirects`), edited in the
  admin (**Redirects**, administrators), with `engine redirects`, or by
  importing a CSV file.
- **Published:** every change writes the list into the output folder as
  `.engine-redirects`, through the publisher's change feed (so a change
  made by any process reaches the server that serves the site) and at
  once by the admin that made it. `engine build` writes it too.
- **Answered from memory:** the file server reads that file into memory
  and looks again at most once a second. A request whose path has a file
  is served as before and never looks at redirects; a request for a path
  with no file is answered from the table: no database query, before any
  page would be rendered for it.
- **Behind Caddy:** the shipped front door (`deploy/hammerwright-site.caddy`)
  sends every miss to `engine serve`, so redirects work there with no
  change to its configuration. The file is a dotfile, which the front
  door never serves by name.
- **A page wins:** a redirect only applies where the site has no page.
  When an item is published at an address, a redirect from that address
  is removed.

## What a redirect may be

- **Statuses:** `301` (moved for good; browsers may keep it for an hour),
  `302` (moved for now) and `410` (gone; the site's 404 page with status
  410).
- **From:** a path of this site starting with one `/`. Not the home page,
  not a path with `?`, `#`, spaces, quotes or `..`, and never one of the
  engine's own paths (`/admin/`, `/_engine/`, `/account/`, `/api/`,
  `/media/`). Either spelling of a trailing slash matches.
- **To:** a path of this site (starting with one `/`), or a full
  `http://` or `https://` address with a host and no user name. Never
  `javascript:`, `data:` or a protocol-relative `//host`: a redirect cannot
  send visitors anywhere an administrator did not write down, and nothing
  in a request chooses the target (no open redirect).
- **Query strings:** the request's query string is kept when the target
  has none of its own (`/promo/?utm_source=mail` keeps its campaign).

## Loops and chains

- A redirect that would lead back to itself, directly or through others,
  is refused with the chain it would make
  (`/a/ → /b/ → /a/`).
- A chain longer than five redirects is refused too: each hop is a round
  trip for the visitor.
- Saves take a lock, so two editors cannot each make half of a loop.

## When a slug changes

- When a published item's slug changes, a `301` from its old address to
  its new one is added in the same transaction as the save (the admin,
  the API, the console, an import: every save).
- Redirects that led to the old address now lead to the new one, so no
  chain grows.
- These redirects are marked "added when the slug changed" and can be
  edited or deleted like any other.

## CSV

- **Export:** `/admin/redirects/export.csv` or `engine redirects export`:
  `from,to,status,note`.
- **Import:** `/admin/redirects/import/` or
  `engine redirects import FILE [--dry-run]`. Each row is checked like a
  form (and against the redirects before it, for loops). A dry run saves
  nothing and reports every row; a real import saves the good rows and
  lists each failed one with its line and reason. A source that already
  has a redirect is changed.

## Commands

```sh
engine redirects list
engine redirects set /old-page/ /new-page/          # 301
engine redirects set /promo/ /winter/ --status 302
engine redirects set /gone/ --status 410
engine redirects remove /promo/
engine redirects export > redirects.csv
engine redirects import redirects.csv --dry-run
```

## Audit and failure

- Every change is in the [audit log](/docs/model-lifecycle/) (`source`
  `redirect`); an import's rows share one batch id.
- Writing the file belongs to the `sharing`
  [compartment](/docs/compartments/): if it fails, the file it had
  stays, and the file server keeps the table it had read. A file that
  cannot be read keeps the old table too, and a line that fails the checks
  is skipped (and logged), never served.
