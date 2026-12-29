+++
title = "Single sign-on (SAML)"
description = "Sign in with a SAML 2.0 identity provider (Shibboleth, Entra ID, Okta, ADFS, Keycloak...): setup, settings, what is checked and what is not supported."
weight = 21
+++

The `saml` feature lets people sign in with a SAML 2.0 identity provider: a
university's Shibboleth, Microsoft Entra ID or ADFS, Okta, Keycloak and
others. If your provider also speaks OpenID Connect, that is simpler to set
up: see [Single sign-on (OpenID Connect)](/docs/oidc/). Both can be used
together. `saml` builds on accounts (`auth`) and is in no preset:

```sh
cargo build --release -p engine-cli --features cms,saml   # or app,saml
```

A provider adds a **Sign in with ...** button to the sign-in pages and the
`login_form` component, and a *Sign-in providers* section to
`/account/profile/`. Without the feature there are no `/account/saml/`
routes, and `[[auth.saml]]` in `site.toml` is refused.

## Setting up a provider

1. Take these from the identity provider's metadata: its `entityID`, the
   `SingleSignOnService` location with the `HTTP-Redirect` binding, and its
   signing certificate. Add them to `site.toml`:

   ```toml
   [[auth.saml]]
   name = "campus"                   # a-z, 0-9, _: in URLs
   label = "Campus account"          # the button says "Sign in with Campus account"
   entity_id = "https://idp.example.edu/idp/shibboleth"
   sso_url = "https://idp.example.edu/idp/profile/SAML2/Redirect/SSO"
   certificates = ["""
   -----BEGIN CERTIFICATE-----
   MIID...
   -----END CERTIFICATE-----
   """]
   ```

2. Give the provider this site's metadata, which the running site serves at
   `https://example.org/account/saml/metadata/`. That address is also the
   site's entity id. If the provider wants the values by hand:

   | Asked for | Value |
   | --- | --- |
   | Entity id, audience | `https://example.org/account/saml/metadata/` |
   | Assertion consumer service (ACS), reply URL | `https://example.org/account/saml/acs/` (HTTP-POST) |
   | Name ID format | `urn:oasis:names:tc:SAML:2.0:nameid-format:persistent` |

   They are made from the site's public address (`[auth] public_url`, else
   `ENGINE_PUBLIC_URL`, else `[site] base_url`). Changing that address
   changes them, and the provider must be told.

3. Set the provider to:
   * **sign assertions** (signing only the response is not enough) with
     SHA-256 or stronger;
   * **not encrypt assertions** for this site;
   * send a **persistent NameID**;
   * send the email address and display name as attributes, if new accounts
     should be made.

There is no secret to keep: certificates are public.

| Key | Default | Meaning |
| --- | --- | --- |
| `name` | (required) | Short name: `/account/saml/<name>/...`. |
| `label` | (required) | Shown on buttons and messages. |
| `entity_id` | (required) | The provider's entity id, exactly as in its metadata. |
| `sso_url` | (required) | Its sign-on address for the HTTP-Redirect binding: `https://`, or `http://` to this machine. |
| `certificates` | (required) | Its signing certificates, 1 to 8: PEM, or the base64 from its metadata. RSA (2048 to 8192 bits) or ECDSA (P-256, P-384). |
| `create_accounts` | `false` | Make an account for someone who signs in and has none here. Needs `roles`. |
| `email_attribute` | `urn:oid:0.9.2342.19200300.100.1.3` (`mail`) | The `Name` of the attribute with the email address. |
| `name_attribute` | `urn:oid:2.16.840.1.113730.3.1.241` (`displayName`) | The `Name` of the attribute with the display name. |

Entra ID and ADFS name them
`http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress` and
`http://schemas.microsoft.com/identity/claims/displayname`.

### When the provider changes its key

List the new certificate beside the old one before the provider switches,
and restart. Take the old one out afterwards. An answer signed with either is
accepted. The dates in a certificate are not checked: it counts for as long
as it is in `site.toml`, so take one out as soon as it should not.

## Who gets in

The rules are those of [OpenID Connect](/docs/oidc/#who-gets-in): an identity
signs in to the account it is linked to, and never to an account that only has
the same email address. People link and unlink providers on their profile page.
Blocked accounts are refused, and failures count towards
`max_failures_per_address`. A super-admin, administrator or developer must also
use their passkey or a recovery code, whatever the provider checked.

Two things differ:

* **The identity is the provider's entity id and the persistent NameID.** A
  transient NameID is a new one each time, and an email address can change
  hands, so neither is accepted.
* **`create_accounts` is off unless you set it**, even with `registration =
  "open"`. SAML has no way to say that an address was checked. Turn it on
  only for a provider whose addresses you trust, such as your own
  organisation's: a new account's address counts as confirmed.

## What is checked

* The button is a form with the sign-in page's CSRF token. The request has a
  random ID, kept for ten minutes with the SHA-256 of a token in a
  `__Host-hammerwright_saml` cookie (HttpOnly, Secure, SameSite=Lax).
* The provider's answer is posted from its site, so it comes without cookies
  and signs nobody in by itself. It is checked, kept with the request it
  answers (encrypted, so the database does not show who it is about), and the
  browser goes on to `/account/saml/finish/` with a one-time ticket. Only the
  browser with both the ticket and that request's cookie is signed in, so an
  answer someone got for their own account is of no use in yours.
* The assertion must have one signature of its own, by a configured
  certificate, over that assertion as a whole. RSA or ECDSA with SHA-256 or
  stronger; SHA-1 is refused. Everything about the person is read from the
  signed text only.
* The issuer, the audience, the address it was sent to (`Destination`,
  `Recipient`), the request it answers and its times must all fit, with a
  minute's allowance for clocks. An assertion works once, on every node of
  the site.
* XML with a DTD, an entity of its own, a comment, a processing instruction
  or CDATA is refused, as is a document over 256 KiB.
* The sign-in and profile pages let forms lead to the origin of `sso_url`
  (`form-action`). If your own pages set a CSP and show the `login_form`
  component, add that origin to theirs.

When a sign-in is refused, the page says what to do and the server's log says
why, in a line starting `saml:`.

## Limits

* **Sign-ins start on this site.** One started at the provider (a tile on
  its portal, "IdP-initiated") answers no request, so it can't be told from
  one an attacker sends, and is refused. Point the portal's tile at the site's
  `/account/login/` instead.
* **Encrypted assertions are refused.** The connection is encrypted already.
* Requests are not signed. A provider that insists on signed requests can't
  be used.
* Only exclusive canonicalisation without comments, which SAML software uses
  by default.
* No single logout, no artifact binding, and no provider's metadata read from
  a URL: a new certificate goes into `site.toml` by hand.
* Attributes don't give roles.
