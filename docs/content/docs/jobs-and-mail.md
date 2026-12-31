+++
title = "Jobs and mail"
description = "Background jobs on PostgreSQL with retries and schedules, and email sent through them."
weight = 13
+++

The `jobs` feature runs work outside the request that asked for it; `mail`
(which needs `jobs`) sends email through it. Both are in the `app` preset and
run on the site's PostgreSQL (`FOR UPDATE SKIP LOCKED` and `LISTEN/NOTIFY`;
see [databases](/docs/databases/)). Administrators watch the queue, and retry or
delete failed jobs, under **Jobs** in [the admin](/docs/admin/#jobs).

## Jobs

Jobs live in the database, in `engine_jobs`. Workers claim them with
`FOR UPDATE SKIP LOCKED`, so any number of workers, in one process or many,
share the queue and never run the same job twice.

`engine serve` runs workers next to the web server. To run them elsewhere
(another machine, another container), start the server with
`--no-workers` and run `engine jobs work` there.

| Situation | What happens |
| --- | --- |
| A job fails (error or panic) | Retried after a growing pause (10 s, 20 s, 40 s... with some jitter, at most an hour) |
| It keeps failing | After `max_attempts` (5) it is `dead`: kept, shown by `engine jobs list --status dead`, retried by hand with `engine jobs retry <id>` |
| Its worker dies mid-job | The worker renews a lease while it runs; once the lease runs out, another worker takes the job (that counts as an attempt) |
| The server stops | Workers take no new jobs, let running ones finish for `shutdown_grace_seconds`, then put the rest back in the queue |

Delivery is *at least once*: a worker cut off from the database can have its
job run again elsewhere after the lease. Jobs should be safe to repeat.

```toml
[jobs]
workers = 4                  # jobs at the same time, per process (unset: CPUs, 2 to 16)
poll_seconds = 2             # new jobs also wake workers at once (NOTIFY)
lease_seconds = 60
shutdown_grace_seconds = 30
retry_base_seconds = 10
retry_max_seconds = 3600

[[jobs.schedule]]
name = "nightly-report"
job = "site.report"
every = "24h"                # s, m, h or d
payload = { to = "office@example.org" }
```

A schedule enqueues its job once per interval, however many processes run.
The engine schedules `engine.cleanup` hourly: it deletes finished jobs after
a week, dead ones after a month, old form events, and what the [retention
rules](/docs/retention/) say: it archives and deletes content, and deletes form
submissions.

## Mail

```toml
[mail]
from = "Example <hello@example.org>"
reply_to = "office@example.org"     # optional
max_attempts = 8
timeout_seconds = 20
```

The SMTP server comes from `ENGINE_SMTP_URL` (or `[mail] smtp_url`; keep
passwords out of the site folder):

| URL | Means |
| --- | --- |
| `smtp://127.0.0.1:1025` | no TLS; for a local relay or test sink only |
| `smtp://user:password@mail.example.org:587?tls=required` | STARTTLS |
| `smtps://user:password@mail.example.org:465` | TLS |

Without a server the engine says so at start; account messages go to its
log, and queued mail waits.

Messages are templates: `templates/mail/<name>.txt` with a `subject` and a
`body` block, and optionally `templates/mail/<name>.html` for the HTML part.
A site's file replaces the built-in one. Templates get the message's data
plus `site_name`, `site_url` and `to_name`.

```jinja
{% block subject %}Your order {{ number }}{% endblock %}
{% block body %}
Hello {{ to_name }},

thank you for your order.
{% endblock %}
```

| Built-in template | Sent when |
| --- | --- |
| `password_reset` | someone asks for a reset link |
| `welcome` | an account is registered |
| `already_registered` | someone registers with the address of an account (`[auth] verify_email` on) |
| `form_receipt` / `form_notification` | a form with `[receipt]` / `[notify]` is sent |
| `workflow_review` / `workflow_decision` | a draft is sent for review / approved or sent back |

A message is rendered when it is asked for (so a template error shows up in
the request that caused it), then queued as a `mail.send` job; a worker
hands it to the SMTP server. After delivery the job keeps no copy of the
text, so reset links do not linger in the database.

## Received mail

Mail your provider receives for the site's domain comes in through its
inbound webhook, `POST /_engine/mail/inbound/`, and is handed to a job:

```toml
[mail.inbound]
max_bytes = 10485760            # the largest message accepted

[[mail.inbound.routes]]
address = "support@example.org"
job = "support.ticket"          # a job kind your site registers

[[mail.inbound.routes]]
address = "reply+*@example.org" # one `*` matches anything
job = "comments.reply"
```

The message is stored and the job gets `{"inbound_id": ..}`; read it with
`engine_mail::inbound::get` (subject, sender, `text()`, and
`attachments()`). Attachments get the same content check as uploads: only
images and PDFs, judged by their bytes, reach a handler. Mail that no
route matches is not kept.

## Bounces, complaints and the suppression list

`POST /_engine/mail/events/` takes the provider's delivery reports. A
permanent bounce or a spam complaint puts the address on the site's
suppression list, and nothing is sent to it again until it is removed:

```sh
engine mail suppressed                 # the list
engine mail unsuppress someone@example.net
```

Both webhooks need `ENGINE_MAIL_WEBHOOK_SECRET` (16+ characters) and the
header `Hammerwright-Signature: t=<unix time>,v1=<hex HMAC-SHA256 of
"<t>.<body>">`, the same scheme as the shop's payment webhooks. A
provider with its own format needs a small adapter in front.

## The DNS records

`engine doctor` looks up the sending domain's SPF, DKIM and DMARC records
(the domain of `[mail] from`) and prints exactly which TXT record to add
or fix.

## Signing mail (DKIM)

A DKIM signature lets receivers check that a message comes from your domain
and was not changed on the way. Large mailbox providers expect one. The site
signs its own mail with an RSA key you make:

1. Pick a selector, a short name for the key, and set it in `site.toml`:

   ```toml
   [mail]
   from = "Example <noreply@example.org>"
   dkim_selector = "hw1"
   ```

2. Make the key and import it. Hammerwright never makes keys itself;
   `engine mail dkim-key` without a file prints these commands.

   ```sh
   openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out dkim.pem
   engine mail dkim-key dkim.pem
   ```

   The key is stored with the site's
   [encrypted credentials](/docs/operations/#credentials), so the site key
   must be set. RSA keys of 2048 to 4096 bits are accepted, as PKCS#8 or
   PKCS#1 PEM without a passphrase.

3. Publish the TXT record the command prints
   (`hw1._domainkey.example.org`), and run `engine doctor` until it finds
   the record. It also says when the published key differs from the stored
   one.

4. Restart the server, and any `engine jobs work` process. Delete
   `dkim.pem`, or keep it offline.

| `dkim_selector` | Key | Mail |
| --- | --- | --- |
| not set | any | goes out unsigned |
| set | stored | is signed |
| set | none | goes out unsigned; start-up and `engine doctor` warn |
| set | stored, but damaged | is not sent: its job is retried, then kept as `dead`; start-up warns |

If your mail provider signs for you, set `dkim_selector` to the provider's
selector and import nothing. `engine doctor` then checks that its key is
published, and you can ignore the warning about the missing key.

### Changing the key

Give the new key a second selector, so mail signed with the old key still
verifies while it is on its way:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out dkim.pem
engine mail dkim-key --selector hw2 dkim.pem
```

Publish the new record and wait until it is visible. Then set
`dkim_selector = "hw2"` and restart. After a week, remove the old DNS record
and the old key (`engine credentials remove mail.dkim.hw1`).

## A local mail sink

`deploy/compose.mailpit.yml` runs Mailpit, which accepts every message and
delivers none:

```sh
docker compose -f deploy/compose.mailpit.yml up -d --wait
export ENGINE_SMTP_URL=smtp://127.0.0.1:51025
# messages: http://127.0.0.1:58025/
```
