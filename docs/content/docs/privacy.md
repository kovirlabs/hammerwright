+++
title = "Privacy: export and erasure"
description = "Give a person a copy of everything a site holds about them, or erase it: what is deleted, unlinked and kept, legal holds, the audit log, and what to do after restoring a backup."
weight = 12
+++

People may ask for a copy of what a site holds about them, or ask for it to
be erased. Both cover every table of the engine: accounts and sign-in data,
organisations and invitations, form submissions, mail received, orders,
donations and subscriptions, review comments, API tokens, apps and jobs.

You decide whether a request is justified and who is asking. The engine finds
the data and does the work.

## Who may do it

- **Administrators and super-administrators**, under *Personal data* in the
  admin. Each step needs a passkey (or a recovery code) used in the last few
  minutes. The rules for changing an account hold here too: an
  administrator's data is a super-administrator's to export or erase, and
  nobody erases their own account.
- **On the server**, with [`engine privacy`](#on-the-command-line).
- **People themselves** can make a copy of their own data under *Your data*
  on their account page, three times a day at most. They can't erase it there.

An export shows an administrator what somebody sent in, which their role alone
does not. Asking for one and downloading it are both in the audit log.

## Exporting

Enter the person's email address, with an account or not. A background job
makes a zip: a JSON file for each kind of data, and `index.html`, which says
what each file is and what is held but left out.

- The zip can be downloaded for 24 hours, then it is deleted. It is kept in
  the site's database, sealed with the site's key if there is one.
- It holds no secrets, no fingerprints of them and nothing about other
  people. A queued message is listed without its text, which can hold a
  sign-in link.
- Files sent with a form are named in the form's data but are not in the zip.
- At most 50,000 rows of each kind are included; the index says when there
  are more.

**Only the address you enter, and the account that has it, are looked for.**
Repeat it for each other address the person used. In a form submission the
address must be the whole answer to a question: one mentioned in a message is
not found, since the message may be somebody else's.

## Erasing

Ask for a check first. It changes nothing and lists what would be:

- **deleted**: the account with its sessions, passkeys, tokens and data key,
  the person's form submissions and their files,
  [consent records](/docs/forms/#consent-records), mail received from them,
  jobs and invitations;
- **kept without the name**: orders and subscriptions, versions of content,
  review comments, files in the media library;
- **kept**, each with the reason.

Erase from the check's page. The job writes the person to
[the list of erased people](#after-restoring-a-backup), blocks the account,
deletes the rows and deletes the account last. If it stops half way it is
tried again and goes on; the account stays blocked meanwhile.

### What stays, and why

| What | Why |
| --- | --- |
| Anything under a [legal hold](/docs/retention/#legal-holds) | A hold always wins. The report counts what it kept. Erase again when it is lifted |
| Orders, donations, payment messages | Accounting, tax and refunds. The link to the account is removed; a donation keeps the giver's details |
| The audit log | It can't be changed. Its rows about the person, with their address, go when [its retention](/docs/model-lifecycle/) removes them. The erasure's own entry has the account's number and how many consent records were deleted, not the address |
| Operator alerts | The security record. They are removed by age |
| A stop on mail after a complaint, or set by hand | Without it the address would be written to again |
| The list of erased people | Account numbers and keyed hashes, no address |

Also outside the erasure's reach: earlier [backups](/docs/backups/), copies
sent on to other services (webhooks, the payment provider, an audit export)
and what is written in the text of your content.

### When it is refused

- The person is the last super-administrator (or administrator).
- A subscription is still running. Cancel it first, or the provider goes on
  charging.
- An organisation would be left with members but no owner.

## On the command line

```sh
engine privacy export --email ada@example.org --out ada.zip
engine privacy erase --email ada@example.org          # the check
engine privacy erase --email ada@example.org --yes    # erase
engine privacy reapply                                # after a restore
engine privacy erased > erased.jsonl                  # the list
```

`--account <number>` names an account instead of an address. If `erase --yes`
stops half way, run it again with `--email`: once the account is gone, its
number finds nobody.

## After restoring a backup

A restore brings back everybody who was erased since the backup was made. Run
this before the site serves again:

```sh
engine privacy reapply
```

It reads the list of erased people and erases again whoever is back. Only
what is older than the erasure goes, so somebody who signed up again
afterwards keeps their account.

The list must not come from the restored database alone, which is as old as
the backup:

- With `[backup]` set, each entry is also written to `erasures/` in the backup
  target, before anything is erased. If it can't be written, nothing is
  erased. `engine backup prune` never removes these files. They are
  [encrypted](/docs/backups/#encryption) when the backups are; one that is not,
  from before, is taken only with `--allow-plain`.
- With backups of your own, save `engine privacy erased` with them and pass it
  as `engine privacy reapply --list erased.jsonl`.

Accounts are found by number and by the address's hash; people without an
account by the hash alone. The hash needs the site's address key: if that key
was replaced after the backup, or the site has none, the command says how many
entries it could not look for. Erase those by address.

## Tables of your own

The report names every table of [your own code](/docs/app-crates/) that nobody
described. Say what it holds with `App::personal_data`, and it is exported and
erased like the engine's:

```rust
use engine_db::privacy::{Erase, Part, Personal};

const MINE: Part = Part {
    personal: &[Personal {
        table: "app_signups",
        what: "Newsletter sign-ups",
        // $1 is the account's id, $2 the addresses in lower case.
        find: "lower(t.email) = ANY($2)",
        export: "t.email, t.created_at",
        erase: Erase::Delete,
        at: "created_at",
        addresses: "t.email",
        ..Personal::SITE
    }],
    none: &[("app_prices", "prices, nothing about people")],
};
```

A column with an account's id should also be declared with
[`engine_user_ref`](/docs/databases/#a-users-database-of-its-own), so it is
cleaned up however the account is deleted.
