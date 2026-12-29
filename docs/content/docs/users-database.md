+++
title = "Move accounts to a users database"
description = "Upgrade a site that keeps everything in one database: make the users database, move the accounts with engine db split, restart, and go back if you must."
weight = 16
+++

A new site keeps its accounts, sessions and API tokens in
[a users database of its own](/docs/databases/#a-users-database-of-its-own).
A site made before that keeps working with one database, and an upgrade
doesn't change it. `engine doctor` suggests the move; `engine db split`
makes it.

While the accounts are copied, nobody can sign in or change an account.
Published pages keep serving, and whoever is signed in stays signed in.
Passwords, passkeys, sessions and API tokens work afterwards as before.

## Before you start

- **Upgrade every node** to this release and run `engine migrate`.
- **Take a backup** (`engine backup run`).
- **Free space:** the database server needs about three times the size of the
  account tables for the copy. The command shows how much that is.
- **Tables of your own** that reference `engine_users` can't keep that foreign
  key. Drop it in a migration and declare the column with
  [`engine_user_ref`](/docs/databases/#a-users-database-of-its-own). The
  command lists the keys in the way.

## Move

1. **Make the users database** and its two logins, on the same PostgreSQL
   server, then set the two passwords:

   ```sh
   engine migrate roles --name blog --users-only | sudo -u postgres psql -v ON_ERROR_STOP=1
   sudo -u postgres psql -c '\password blog_users_owner' -c '\password blog_users_app'
   ```

2. **Try it.** Give the new URLs to this command only. Don't put them in the
   site's settings yet: a node that restarts with them before the move
   refuses to start.

   ```sh
   export ENGINE_DATABASE_USERS_URL=postgres://blog_users_app:...@localhost/blog_users
   export ENGINE_DATABASE_USERS_OWNER_URL=postgres://blog_users_owner:...@localhost/blog_users
   engine db split --dry-run
   ```

   The command also needs the site's own `ENGINE_DATABASE_URL` and
   `ENGINE_DATABASE_OWNER_URL`. The dry run checks the logins, the free space
   and the migrations, and counts the rows. It changes nothing.

3. **Move the accounts:**

   ```sh
   engine db split
   ```

   It pauses account changes on every node, copies, compares the rows and a
   checksum of each table, and then closes the old tables.

4. **Restart with the new settings.** Put `ENGINE_DATABASE_USERS_URL` in every
   node's environment (`/etc/hammerwright/sites/blog.env`) and
   `ENGINE_DATABASE_USERS_OWNER_URL` beside the owner's URL
   (`blog.owner.env`), then restart the nodes one by one. Until a node is
   restarted, it serves published pages and answers sign-in, the admin and the
   JSON API with a maintenance message (503).

If the command stops halfway, or is killed, account changes work again at once
and the site goes on with its accounts where they were. Run it again. Once it
has said that the accounts are in the users database, running it again changes
nothing.

## Go back

The old tables stay in the site's database, as they were at the move, in a
schema the site's login can't read. To use them again:

```sh
engine db unsplit --yes
```

Then remove both `USERS` settings, run `engine migrate` and restart every node.

**Every account change made after the move is lost by going back**: new
accounts, changed passwords, passkeys, roles, API tokens and sign-ins. A
session or token that was revoked after the move works again until you revoke
it again, and an account deleted after the move is back.

To move again after going back, add `--replace`: it deletes the accounts the
users database still has and copies the site's.

## Drop the old tables

When you no longer need the way back:

```sh
engine db drop-old-accounts --yes
```

Until then, the old tables hold personal data and password hashes as they were
at the move, and a backup holds them too. An account deleted since the move is
still in them.
