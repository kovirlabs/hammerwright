# Security review of v0.9 g1–g3

An independent review of `v0.9-orgs..v0.9-uploads` (passkeys and the
WebAuthn ceremony, emailed sign-in, holds and throttles, roles and
confirmations, fresh credential checks, the separate admin origin and its
door, the user-content origin, the malware-scan hook and quarantine),
read as an attacker would, on branch `v0.9-secfix` (2026-12-07).

## Fixed (each with a test that failed before the fix)

1. **Emailed codes could be raced past the try limit.** Each guess took a
   numbered try, but the code was compared on every try and the sign-in
   voided only after the fact, so guesses sent at once were all checked.
   A try past `CODE_TRIES` is now refused in the `UPDATE` itself and voids
   the sign-in (`engine-auth/tests/signin.rs`,
   `emailed_code_tries_cannot_be_raced_past_the_limit`).
2. **Bulk publish skipped the publish re-check (R17).** Single items,
   review approval and the visual editor checked it; the list's bulk
   "publish" did not. It now sends the editor to `/account/recheck/`
   (`engine-cli/tests/contrib.rs`).
3. **An account's own credentials changed without a fresh check.**
   Adding or removing a passkey and issuing new recovery codes took only
   a session, so a session left open could add the taker's passkey and
   codes, and then give a single administrator's role-change confirmation
   its two credentials. These now need a check within
   `recheck::CHANGE_MINUTES`; an account's first passkey is exempt (its
   sign-in is its only check) (`engine-cli/tests/credential_recheck.rs`).
4. **A role approval could apply a request other than the one shown.**
   Approval went by account id, and the requester can replace the waiting
   request (one per account). The approve form carries the roles shown;
   a mismatch is refused (`engine-auth/tests/role_changes.rs`).

## Checked and judged not real

- **WebAuthn ceremony:** type, exact origin (public or admin), no
  cross-origin, RP id hash, UP and UV flags, BS without BE refused,
  signature over authData‖SHA-256(clientData), counter compare-and-set;
  challenges are single-use `DELETE … RETURNING`, bound to purpose and
  user, five minutes. Nothing to fix.
- **Emailed link replay:** the link works once, only in the browser whose
  cookie asked (a mail scanner cannot use it up); the code is bound to
  that browser by hash. Requests are throttled per account and per
  network, and unknown addresses answer the same.
- **Setup links:** claimed by an atomic `UPDATE … WHERE used_at IS NULL`
  checked for one row; the expiry check before it is a window of one
  passkey verification, not a replay.
- **Recovery codes:** used by an atomic `UPDATE … used_at IS NULL`;
  failures count against the network limit. Ten random codes are not
  brute-forceable within it.
- **Session fixation / cookies:** sign-in always mints a new session
  token; session, door and email-browser cookies are `__Host-` with
  `Secure` when `cookie_secure`, HttpOnly, SameSite as documented.
- **CSRF:** every new POST (passkeys, backup, recheck, setup, recover,
  email code, role requests, security, moderation) checks the session or
  anonymous CSRF token.
- **Admin origin and door:** the public origin refuses `/admin*` (routing
  is case- and byte-exact, so `/ADMIN` or `//admin` reach no admin
  route); the door's MAC is computed for every non-public request,
  constant-time, over a dummy when no cookie; enrolment links carry a
  MAC'd expiry and are single-use in the database. Signing in on the
  public origin gives no admin route there.
- **User-content origin:** links are HMAC'd over id and expiry (five
  minutes), the file name must match, quarantined or non-private files
  are 404, always `attachment`, `nosniff`, CORP same-origin, no-store;
  other paths on that host are an empty 404, and `/_engine/uc/` on other
  hosts is 404.
- **Quarantine:** a quarantined file cannot be downloaded from the admin
  or the user-content origin, nothing can make a private file public,
  and visitors' files are never written to the public media folder.
- **Moderation "publish" and the publish re-check:** releasing a held
  form post is moderation of visitors' input, not content publishing; it
  keeps the forms right, not R17's re-check.
- **API publishing:** the JSON API authenticates with bearer tokens, not
  sessions; a token is its own credential, so R17's session re-check does
  not apply.
- **RLS:** g1–g3 add no organisation-scoped tables or queries and no
  owner or `BYPASSRLS` connection; the v0.9-orgs row security is
  untouched.
