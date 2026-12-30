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

One provider, or a few, are set up one by one, as below. For the members of
InCommon or another federation, see [Federations](#federations).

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
| `groups_attribute` | none | The `Name` of the attribute with the person's groups, for [roles from groups](/docs/provisioning/#roles-from-groups). Needs `roles`. |
| `subject` | `name-id` | The identifier people are known by: see [Identifiers](#identifiers). |
| `scopes` | `[]` | The domains its scoped identifiers may have. Needed with any other `subject` than `name-id`. |

Entra ID and ADFS name them
`http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress` and
`http://schemas.microsoft.com/identity/claims/displayname`.

### When the provider changes its key

List the new certificate beside the old one before the provider switches,
and restart. Take the old one out afterwards. An answer signed with either is
accepted. The dates in a certificate are not checked: it counts for as long
as it is in `site.toml`, so take one out as soon as it should not.

## Federations

Universities and research organisations publish their identity providers
together, in one signed metadata feed: InCommon in the United States, others
elsewhere, and eduGAIN, whose members arrive through your own federation's
feed. The site reads that feed instead of a `[[auth.saml]]` for each provider:

```toml
[[auth.saml_federation]]
name = "incommon"
label = "your university"           # the button says "Sign in with your university"
mdq_url = "https://mdq.example.org" # the address your federation gives
signing_certificates = ["""
-----BEGIN CERTIFICATE-----
MIID...
-----END CERTIFICATE-----
"""]
entities = [
  "https://idp.example.edu/idp/shibboleth",
  "https://login.example.ac.uk/idp",
]
```

The button leads to a page with the allowed providers and a search box. It is
plain HTML forms and works without JavaScript. A provider that asks its
federation to keep it out of such lists (`hide-from-discovery`) is not shown.

| Key | Default | Meaning |
| --- | --- | --- |
| `name`, `label` | (required) | As for a provider. The name can't be one of a provider's. |
| `metadata_url` | | The address of the federation's signed aggregate. |
| `mdq_url` | | An MDQ service: each entity is looked up by itself, which is much less work than an aggregate. |
| `metadata_file` | | A signed file, from the site's folder. Something else has to renew it. |
| `signing_certificates` | (required) | What the federation signs its metadata with, 1 to 8. |
| `entities` | `[]` | The providers people may use, by entity id. |
| `registration_authorities` | `[]` | Allow every provider these registrars registered (`https://incommon.org`, for one). Not with `mdq_url`, which can't list them. |
| `refresh_minutes` | `360` | How often the metadata is fetched, 15 to 1440. |
| `create_accounts` | `false` | As for a provider, but only for people whose address is in one of their own provider's scopes. |
| `subject` | `pairwise-id` | See [Identifiers](#identifiers). |
| `email_attribute`, `name_attribute` | as for a provider | |

Give exactly one of `metadata_url`, `mdq_url` and `metadata_file`, and at
least one of the two allow lists. A federation needs the `jobs` feature.

**Get the signing certificate from the federation's own pages, and compare
its fingerprint** as they describe. Everything rests on it: whoever has its
key says who your users are.

### How the metadata is kept

* The job `engine.saml_metadata` fetches it when the site starts with new
  settings and every `refresh_minutes`. Metadata that is unsigned, signed by
  another key, changed, or past its `validUntil`, or that has no `validUntil`,
  is refused as a whole.
* Only the allowed identity providers are kept, in the users database. An
  aggregate is read as it arrives, so a feed of a hundred megabytes doesn't
  need that much memory. It may be 512 MiB long and take five minutes; one
  entity in it may be 2 MiB, and an MDQ answer 256 KiB.
* When a refresh fails, the last good copy counts until its `validUntil`.
  After that nobody can sign in through it, and the log says so in a line
  starting `saml:`. The job tries again by itself; when it gives up,
  administrators get the alert for a failed job, and `engine jobs list` shows
  why.
* A provider that leaves the aggregate is refused from the next refresh. With
  MDQ its copy lasts until its `validUntil`; take it out of `entities` to refuse
  it at once.
* Changing the certificates, the address or the allow lists drops the old copy
  at the next start, and sign-in works again once the first fetch is done.

Keys need no work: every signing key in a provider's metadata is accepted, so
it can publish a new one before using it. When the federation changes its own
key, list the new certificate beside the old one.

### Joining a federation

An organisation joins, not a piece of software, and the engine contacts nobody
about it. The steps are the same for InCommon and most others:

1. Your organisation becomes a member, or finds out that it is one. Its site
   administrator there registers services.
2. Set `[auth] public_url` to the final address: the entity id is made from it.
3. If the federation asks for a certificate, make one and list it (see
   [This site's own certificates](#this-site-s-own-certificates)).
4. Register the service with this site's metadata,
   `https://example.org/account/saml/metadata/`. Ask for the attributes you
   need: `pairwise-id`, `mail` and `displayName`. The metadata says that
   `pairwise-id` is required. Universities release attributes more readily to
   services in a category such as REFEDS Personalized Access.
5. For providers abroad, ask for the service to be exported to eduGAIN.
6. Add the `[[auth.saml_federation]]` with the federation's metadata address
   and signing certificate, and try one provider before you allow more.

### This site's own certificates

The engine signs no requests and accepts no encrypted assertions, so it needs
no key. Some federations want a certificate in every service's metadata all the
same:

```toml
[auth]
saml_certificates = ["<current>", "<next>"]   # PEM or base64, at most 4
```

They are published in that order, for signing only, so providers don't encrypt
to them. To change one, add the next beside it, wait until the federation has
passed the metadata on (a few days), then take the old one out. Keep the private
key somewhere safe; the engine never asks for it.

## Identifiers

`subject` names the one identifier a person is known by. Changing it makes
everyone a stranger until they link again.

| `subject` | What the provider sends |
| --- | --- |
| `pairwise-id` | `urn:oasis:names:tc:SAML:attribute:pairwise-id`: a different one for each service. The best choice in a federation. |
| `subject-id` | `urn:oasis:names:tc:SAML:attribute:subject-id`: the same one for every service. |
| `name-id` | The persistent NameID. |
| `eduPersonPrincipalName` | `urn:oid:1.3.6.1.4.1.5923.1.1.1.6`. **Some institutions give it to someone else later**, who would then get the account. Use it only where yours promises not to. |

All but the NameID look like `something@example.edu`. The part after the `@`
must be a scope of that provider: from `scopes` in `site.toml`, or from its
metadata. Otherwise the sign-in is refused, so one university can't speak for
another's people. Scopes that are patterns (`regexp="true"`) don't count. The
database has only a hash of these identifiers.

## Who gets in

The rules are those of [OpenID Connect](/docs/oidc/#who-gets-in): an identity
signs in to the account it is linked to, and never to an account that only has
the same email address. People link and unlink providers on their profile page.
Blocked accounts are refused, and failures count towards
`max_failures_per_address`. A super-admin, administrator or developer must also
use their passkey or a recovery code, whatever the provider checked.

Two things differ:

* **The identity is the provider's entity id and one lasting
  [identifier](#identifiers).** A transient NameID is a new one each time, and
  an email address can change hands, so neither is accepted.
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
* No single logout and no artifact binding.
* For `[[auth.saml]]` a new certificate goes into `site.toml` by hand; only a
  federation's metadata is fetched.
* A provider's name is shown in English where it has one, whatever the
  visitor's language.
* Attributes don't give roles.
