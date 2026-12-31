+++
title = "Shared content"
description = "Content kept once in a library site and used by the other sites of the same organisation on one host: signed bundles, opt-in on both sides, read-only copies with per-field overrides."
weight = 12
+++

Several sites of one organisation on one host often need the same
content: an address, a legal notice, the list of authors. One of them can
be the **library**: it keeps those items, and the other sites
**subscribe** to it and get their own copies.

No site ever reads another site's database, files or control socket. The
library makes a bundle of what it offers; the host's
[control room](/docs/control-room/) signs it and hands it to each
subscriber on that site's own control socket.

## Set it up

1. **The host's operator** records which organisation each site belongs
   to, in the control room:

   ```sh
   engine control-room site organisation www "Acme"
   engine control-room site organisation shop "Acme"
   ```

   (`site add … --organisation "Acme"` does it for a new site.) Sites
   share only within one organisation, compared as written, and a site
   without one shares nothing.
2. **The library's admin** opens **Shared content** (`/admin/sharing/`),
   adds a type (every published item of it) or one item by its slug, and
   chooses **Offer shared content**.
3. **The other site's admin** opens the same page there, sees the library
   and chooses **Subscribe**.

Nothing moves until both admins have chosen it. Both need the admin or
super-admin role and a passkey check within the last few minutes.

The control room makes a round every minute. `engine control-room share`,
run as the room's user, makes one now and prints what moved. Without a
control room on the host nothing is shared. A site whose database sleeps
is not woken for it; it gets its bundles after it wakes.

## What arrives

- Only **published** items, with their translations and the pictures in
  their media fields. Private and held files, and fields a type marks
  `sensitive`, never leave the library.
- They arrive as **drafts**, through this site's own
  [review workflow](/docs/workflow/) and quality checks. An update to a
  page that is published here is staged over it; the live page does not
  change until someone publishes the draft.
- Each site needs the type itself. Items of a type, in a language or with
  a field this site does not have are left out, and the page lists them
  as notes; so is an item whose address this site already uses for its
  own. After fixing the cause, choose **Fetch again**.
- An import is one transaction: all of the bundle, or nothing. If an item
  is not valid here (a shorter `max_length`, say), the page shows why and
  the last import stays as it was.
- When the library stops sharing an item, the copy here stays, marked as
  no longer shared. A copy deleted here stays deleted, and one in
  [the archive](/docs/admin/#the-archive) is left as it is; after it is
  restored, the library's next update brings what it missed.

## Overrides

A copy's fields from the library are **read-only**, in the admin, the API
and the command line. To change one, open the item from **Shared content**
(or from the notice on its edit page) and choose **Override**: that field
is now this site's own, and the library's updates leave it alone. The
other fields keep following the library.

If the library changes a field that is overridden here, the item is
flagged. The page shows both values, and you choose **Keep this site's**
or **Use the library's**, which saves the library's value into the draft
and ends the override. Overriding needs the right to edit the item.

The slug, the status and the publication dates are always this site's.

## How a bundle is checked

The control room makes one Ed25519 key per site ("cell") the first time
and keeps it in its own state folder; sites hold public keys only. The
signed envelope names the library, the organisation, a sequence number
and the bundle's SHA-256. When an admin subscribes, the library's key and
the organisation are recorded, and from then on a bundle is refused,
changing nothing, unless

- the site is subscribed to that library;
- the signature is by the recorded key;
- it is for the organisation the site was in when it subscribed, and is
  in now;
- it is newer than the last one; and
- its bytes match the signed hash.

If a library's key changes (its database was replaced, and the operator
ran `engine control-room site forget-cell`), nothing comes from it until
an admin subscribes again.

## Not yet

- Unsubscribing, and turning a copy into an item of this site.
- Shared components and themes.
- Pictures inside block fields and Markdown: only media fields are
  carried.
