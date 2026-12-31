+++
title = "Apps that act for an account (OAuth 2.1)"
description = "Let other apps use the JSON API for a person who allows it: registered apps, a consent page, short-lived tokens and revocation."
weight = 23
+++

With the `oauth` feature a site is an OAuth 2.1 authorisation server. A person
allows an app on a page of the site; the app then gets a short-lived token for
the [JSON API](/docs/api/) and never sees how the person signs in.

It follows the OAuth 2.1 draft (`draft-ietf-oauth-v2-1-18`) and RFCs 7636
(PKCE), 7009 (revocation), 7591 (registration), 8414 and 9728 (metadata), 8707
(resource), 9207 (issuer) and 9700 (security practice).

## Turning it on

Build with `oauth` (it is in no preset), run `engine migrate`, and set:

```toml
[api.oauth]
enabled = true
access_minutes = 15            # an access token, 1 to 60
refresh_days = 30              # an unused refresh token, 1 to 90
requests_per_minute = 120      # per client address, for each endpoint
bad_requests_per_minute = 30   # per client address: wrong codes, tokens, secrets
registrations_per_hour = 10    # per client address: apps that register themselves
```

The site's public address must be `https://` without a path (`http://` works on
this machine only); otherwise the server doesn't start. The limits are counted
in memory by each `engine serve` process. Codes, tokens and revocation are in
the users database, so they hold across nodes at once.

## Registering an app

Administrators do it at `/admin/apps/`, with a passkey used in the last five
minutes. Every change is in the audit log.

- **Public** apps run on people's phones or computers and have no secret.
  **Confidential** apps run on a server; their secret is shown once and stored
  as a SHA-256. The kind can't change later.
- **Addresses to return to** must match byte for byte. Allowed are `https://`,
  an app's own scheme with a dot in it (`com.example.app:/done`), and `http://`
  for `127.0.0.1`, `[::1]` and `localhost`. Only on those three may the port
  differ from the registered one.
- **Scopes** are the most the app may ask for, written as for
  [API tokens](/docs/api/#tokens): `read`, `write`, `read:article`,
  `write:article`. Taking one away also takes it from tokens in use.

**Blocking** an app ends all access through it at once and lets it ask for no
more; approving it again lets it ask, but revives nothing. Removing an app also
ends all access through it.

## Apps that register themselves

Some tools, such as remote MCP clients, register on their own (RFC 7591). This
is off until a super-admin turns it on at `/admin/security/`, with a passkey
used in the last five minutes. Turning it off stops new registrations; apps
already here stay. Both are in the audit log.

While it is on, anyone can register an app. It gets nothing until a person
allows it, and:

- The consent page says that nobody has checked it and shows where the answer
  goes. Its name is plain text; logos and links it sends are ignored.
- It is a public app, without a secret. Its addresses are `https://`, or
  `http://` on `127.0.0.1`, `[::1]` or `localhost`. An app's own scheme takes an
  administrator, since other apps can claim the same one.
- When it makes a mistake, the browser never goes to its address by itself.
- At most 100 apps wait for their first use; then registration answers `503`.
  One that nobody allows is removed after a day, and one last allowed more than
  180 days ago once it has no access left.

They are listed apart at `/admin/apps/`, where an administrator approves (with a
passkey), blocks or removes them. The consent page of an approved app no longer
says that nobody has checked it.

An app sends JSON of at most 16 KB:

```sh
curl https://example.org/_engine/oauth/register \
    -H "Content-Type: application/json" \
    -d '{"client_name": "Notes", "redirect_uris": ["http://127.0.0.1/done"],
         "token_endpoint_auth_method": "none", "scope": "read"}'
```

The answer (`201`) has its `client_id`. `scope` is the most it may ask for,
`read` if left out. It can't change its registration later; it registers again.

## The flow, for app developers

Everything is listed at `/.well-known/oauth-authorization-server`, with
`registration_endpoint` while apps may register themselves. An app that knows
only the API finds the way there: a `401` names the API's own metadata
(`resource_metadata` in `WWW-Authenticate`, RFC 9728), at
`/.well-known/oauth-protected-resource/api/v1/`, which names this server.

Tokens are for this site only. `resource` may be the site's address or that of
its API (`https://example.org/api/v1/`); any other is refused, here and by the
API.

1. Send the person's browser to `/_engine/oauth/authorize` with
   `response_type=code`, `client_id`, `redirect_uri`, `code_challenge`,
   `code_challenge_method=S256` and, if you like, `scope`, `state` and
   `resource`. Without `scope` the app asks for all it may.
2. The person signs in if needed and chooses Allow or Deny. The browser returns
   with `code` (or `error`), your `state`, and `iss`: check that it is this
   site's address.
3. Within a minute, exchange the code:

```sh
curl https://example.org/_engine/oauth/token \
    -d grant_type=authorization_code -d client_id="$CLIENT_ID" \
    -d code="$CODE" -d code_verifier="$VERIFIER"
```

Confidential apps add their secret, as `client_secret` in the form or with HTTP
Basic. The answer has an `access_token`, its `expires_in`, the `scope` and a
`refresh_token`. Renew with `grant_type=refresh_token`; **each refresh token
works once**, so store the new one before using it, and never renew twice at the
same time. After 180 days the person is asked again.

`POST /_engine/oauth/revoke` with `token` ends an access token, or with a
refresh token everything from that consent.

There is no implicit, password or client-credentials grant, and `plain` PKCE is
refused. No CORS headers are sent, so an app that runs only in another site's
page can't use it.

## What an app can do

An access token works on `/api/v1/` and nowhere else: not in the admin, on
account pages or for [SCIM](/docs/provisioning/). Each request has the account's
rights at that moment, with its limits to sections and languages, cut down by
the token's scopes. The audit log names the account and the app.

Administrators, super-admins and developers confirm with their passkey right
before they allow an app. A recovery code is not enough.

## When access ends

- The person ends it at `/account/apps/`, which lists the apps they allowed, what
  each may do and when it was last used.
- The app revokes it, or an administrator blocks or removes the app.
- **Blocking an account** ends its apps' access and its API tokens. Unblocking
  brings neither back.
- **An administrator ending a session of an account**, one or all, ends its
  apps' access. Its API tokens stay. So does the "not me" link in the mail
  about a new sign-in.
- A code or refresh token used twice ends everything from that consent, since
  someone else may have a copy. This is in the audit log.
- The control room's "revoke all" ends it for everyone.

Signing out, or ending your own sessions, doesn't end apps' access; `/account/apps/` does.
