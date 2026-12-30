+++
title = "Provisioning (SCIM) and roles from groups"
description = "Let an identity provider make, change and block accounts with SCIM 2.0, and give roles by group for SCIM, OpenID Connect and SAML."
weight = 22
+++

Two things an identity provider (Okta, Entra ID and others) can do besides
[signing people in](/docs/oidc/):

* **SCIM 2.0** makes accounts, keeps their names and addresses, and blocks them
  when people leave.
* **Groups give roles**: one table in the admin, for the groups of OpenID
  Connect and SAML providers and of SCIM clients.

Both need the `roles` feature, and both are off until you set them up.

## Turning SCIM on

```toml
[auth]
default_roles = ["member"]       # the role of accounts no group gives one

[auth.scim]
enabled = true
```

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Serve SCIM at `/_engine/scim/v2`. |
| `requests_per_minute` | 600 | For each token, on each node. More get a 429 with `Retry-After`. |
| `bad_tokens_per_minute` | 30 | Requests without a valid token, for each client address. |

Restart, open `/admin/security/` as an administrator and make a token under
*Provisioning (SCIM)*. It takes a fresh check of your passkey; a recovery code
is not enough. The token is shown once. Only its SHA-256 is stored. It
works for SCIM only, and until you revoke it on the same page. To change it, make
the next one, give it to the provider, then revoke the old one. Up to ten can
work at a time.

In the provider, enter the address on that page
(`https://example.org/_engine/scim/v2`) and the token as the bearer token.

| Attribute | Here |
| --- | --- |
| `userName` | The account's email address. It must be one. |
| `externalId` | The provider's own lasting id. Send it: only with it can a deleted account be made again. |
| `displayName`, `name` | The account's name: `displayName`, else `name.formatted`, else the given and family names together. |
| `active` | Whether the account can be used. |
| `emails` | Read only: always the `userName`. |
| Everything else | Accepted and not kept. |

**Entra ID:** map `userName` to an attribute with the person's address, and
`externalId` to `objectId` for users and for groups. Make `externalId` the
matching attribute of groups: a filter on `displayName` is refused.

## What a client can do

* **Make an account.** It has no password, and no mail is sent. The person signs in
  with an emailed code and can link a provider on the profile page.
* **Change it** with PUT or PATCH. What a request leaves out stays.
* **Block it** with `active: false`. Its sessions and API tokens end at once.
  The tokens stay revoked when it is active again. A client can lift only
  its own block, not one made in the admin.
* **Delete it.** The account is blocked and leaves its groups, and the client
  no longer sees it. **Nothing is erased.** Sending the same `externalId` again
  brings the account back; the same address with another `externalId` is
  refused.
* **Keep groups**, with up to 10,000 members each. Groups in groups are refused.

It sees only accounts it made. If an address already belongs to another
account, making it is refused (409): nobody gets an account for having its
address. There is no way yet to hand an existing account to a SCIM client.

Lists have at most 100 entries a page, bodies at most 1 MiB. A list of groups
has no members; ask for one group to see them. The filters are `userName eq`,
`externalId eq` and `id eq`; other filters and sorting are refused. Bulk
requests, ETags and `/Me` are not supported.

## Roles from groups

A provider at sign-in needs to say which groups a person is in:

```toml
[[auth.oidc]]
# ...
groups_claim = "groups"          # a claim of the ID token

[[auth.saml]]
# ...
groups_attribute = "http://schemas.microsoft.com/ws/2008/06/identity/claims/groups"
```

Then add groups under *Roles from groups* in `/admin/security/`: the source,
the group exactly as the source names it, one role, and its place in the order.
Adding or removing one takes a fresh check of your passkey or a recovery code.

* **An account has one role.** When several of its groups are in the table,
  from whatever source, the lowest number counts.
* **While a group matches, it decides**, also over a role given by hand.
  When none does any more, the account goes back to `default_roles`. An account
  that never had a role from a group keeps the one it has.
* **SCIM groups count at once,** groups of a sign-in provider at the next
  sign-in. Unlinking the provider takes its groups away.
* A token without the claim means "in no group". When Entra ID leaves the claim
  out because there are too many groups, the role stays as it is and the log
  says so. Entra ID sends group ids rather than names unless told otherwise.
* Federations (`[[auth.saml_federation]]`) can't give roles: any member could
  name any group.

## Administrators are out of reach

Neither SCIM nor a group ever gives `super_admin`, `admin` or `developer`, and
neither changes or blocks an account that holds one. Such a request is refused
(403 for SCIM), written to the audit log and raised as an operator alert
(`provisioning_refused`). Give these roles in the admin, with
[its confirmation](/docs/admin/), and block the account there when the person
leaves. A group with an administrator in it still works for its other members.

Every other change is in the audit log too, under `SCIM client <token name>`,
`oidc:<name>` or `saml:<name>`. It says that an address changed, not which.
