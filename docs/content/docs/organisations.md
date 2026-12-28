+++
title = "Organisations and teams"
description = "Accounts that belong to organisations: roles per organisation, invitations by email, the owner hand-over, and the hook subscriptions will use."
weight = 21
+++

The `organisations` feature is the base an app sells from: accounts belong
to organisations, each with a role there; people are invited by email; the
owner can hand the organisation over. It builds on accounts and roles
(`auth`, `roles`), sends its messages with `mail`, and is in no preset:

```sh
engine generate app --organisations    # an app crate with it (and mail), plus a test
cargo build -p engine-cli --features app,organisations   # or the stock binary with it
```

## Roles

Every organisation has exactly one **owner**. **Admins** manage members and
invitations. The other roles are the site's: `roles` below, `member` by
default. They mean what the site's code makes of them; ask with
`auth.org_role(org_id, user_id)` (`None` for a non-member).

| Who | May |
|---|---|
| owner | everything an admin may; make and unmake admins; offer a hand-over |
| admin | invite (the site's roles), withdraw invitations, change and remove members who are not admins, rename |
| others | see the members; leave |

The owner can't leave or be removed: they hand the organisation over first.
Organisation roles give no rights in the admin; they are separate from the
site's roles.

## Invitations

An invitation is a link to one address, single use, valid for
`invitation_days`; only its SHA-256 is stored. Inviting an address again
replaces its open invitation, and an admin can withdraw one. The link opens
`/account/invitation/`:

- signed in with the invited address: a **Join** button;
- signed in as someone else: it says whose invitation it is;
- signed out, the address has an account: a sign-in link that comes back;
- signed out, no account: a name and password make the account there (with
  registration closed too: the link is the permission). The link proves the
  address, so it counts as verified. New accounts get `[auth]
  default_roles`.

An organisation sends at most `max_invitations_per_hour` invitations.

## The hand-over

The owner picks a member and offers them the organisation; they get the
`org_handover` message and accept or decline on the organisation's page
within 7 days. Accepting makes them the owner and the old owner an admin,
in one transaction. An offer lapses when its member leaves.

## An organisation's own data

PostgreSQL row-level security is the second lock behind the site's own
checks: a query that forgets its `WHERE org_id = ...` still sees only the
current organisation's rows. A table with an `org_id` column becomes
organisation-owned with one line in the site's migration:

```sql
CREATE TABLE projects (
    id bigserial PRIMARY KEY,
    org_id bigint NOT NULL,
    name text NOT NULL
);
CREATE INDEX projects_org ON projects (org_id);
SELECT engine_org_rows('projects');
```

`org_id` has no foreign key, because organisations are with the accounts,
which may be in a [users database of their
own](/docs/databases/#a-users-database-of-its-own).

Then read and write it in a transaction keyed to the organisation.
`auth.in_organisation(org_id, &user)` checks that the account is a
member and returns that transaction with the member's role:

```rust
let (mut tx, role) = auth.in_organisation(org_id, &user).await?;
let names: Vec<String> = query("SELECT name FROM projects ORDER BY name")
    .scalars(&mut tx)
    .await?;
tx.commit().await?;
```

The key is `SET LOCAL` in the transaction's `BEGIN` (no extra round trip)
and ends with it, so a pooled connection never carries it to the next
request. Without a key, or with another organisation's, the table shows
no rows and refuses rows for another organisation. The engine's own
member and invitation tables are filtered the same way (an account also
sees its own memberships; an invitation link its own invitation).

Row-level security filters the request login (`<site>_app`, see
[Databases](@/docs/databases.md), "Two logins"). The owner login, which runs the
migrations, is not filtered; with one login for both (development) the
policies are there but nothing is filtered.

## Subscriptions

`orgs::Subscriber` is who a subscription belongs to: a person
(`Subscriber::Person(user_id)`) or an organisation
(`Subscriber::Organisation(org_id)`). `auth.may_manage_subscription(&user,
subscriber)` says who may change it: a person their own, an organisation's
only its owner. Plans and payments use this when they arrive.

## Settings

```toml
[auth.organisations]
creation = "anyone"          # or "staff": only site administrators create organisations
roles = ["member"]           # the site's roles besides owner and admin; the first is the default
invitation_days = 7
max_invitations_per_hour = 20   # per organisation
max_per_account = 10         # organisations one account may create
```

## Pages and mail

| Path | What |
|---|---|
| `/account/organisations/` | your organisations; create one |
| `/account/organisations/{id}/` | members, roles, invitations, rename, hand-over, leave (a non-member gets 404) |
| `/account/invitation/?token=` | accept an invitation |

The pages are plain forms (no JavaScript) in the account area, in the
sign-in compartment. Each form has an `id` (`org-invite`, `org-role-<user>`,
`org-handover`...) for tests. The messages are `org_invitation` and
`org_handover` (`templates/mail/`, overridable like the others).
