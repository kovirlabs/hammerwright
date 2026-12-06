// Sign a browser context in with a passkey, for the browser checks
// (axe-check.mjs, editor-e2e.mjs). Administrators never sign in with a
// password (DECISIONS.md, passwords off by default), so the checks use
// Chromium's virtual authenticator (the DevTools WebAuthn domain) and the
// site's real passkey pages.
//
// The first sign-in of an account opens its setup link (`engine user
// create` without a password, or `engine user setup-link`), which adds the
// passkey and signs in, and writes the credential to `keyFile` (if given).
// Later runs (another node process, another browser) load that credential
// into a new virtual authenticator and sign in on /account/login/. Passkeys need a
// secure context and a host name (not an IP address) as relying party:
// `base` is http://localhost:PORT, the server's ENGINE_PUBLIC_URL.
//
// The admin passkey rule stays on (`[auth] admin_passkeys`, default 2;
// DECISIONS.md, D014): after the setup link the account opens /admin/, and
// while the admin gate sends it to /account/passkeys/ it registers one more
// passkey on the same virtual authenticator, as a real administrator would.
// TODO(job 079, D008): finish the backup step there too (recovery codes
// shown, one typed back) once the setup workflow asks for it.

import { existsSync, readFileSync, writeFileSync } from "node:fs";

export async function passkeySignIn(context, base, { setupLink, keyFile, label = keyFile }) {
  const page = await context.newPage();
  // Reduced motion for this page only: TagBrush turns on cross-document view
  // transitions otherwise, and headless Chromium stops painting after a
  // same-origin navigation with one, so the click on /account/passkeys/
  // (reached from /admin/) never lands.
  await page.emulateMedia({ reducedMotion: "reduce" });
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  if (keyFile && existsSync(keyFile)) {
    await cdp.send("WebAuthn.addCredential", {
      authenticatorId,
      credential: JSON.parse(readFileSync(keyFile, "utf8")),
    });
    await page.goto(new URL("/account/login/", base).href);
    await Promise.all([
      page.waitForURL((u) => !u.pathname.startsWith("/account/login/"), { timeout: 15000 }).catch(() => {}),
      page.click('form[data-passkey="login"] button[type="submit"]'),
    ]);
  } else {
    if (!setupLink) throw new Error(`passkey: no setup link and no saved passkey for ${label}`);
    await page.goto(setupLink);
    await page.fill('form[data-passkey="setup"] input[name="name"]', "browser check");
    await page.click('form[data-passkey="setup"] button[type="submit"]');
    // The answer (still at /account/setup/) shows the recovery codes once
    // and signs in: wait for it, then open the passkeys page, which only a
    // signed-in session sees.
    await page.locator("ol li code").first().waitFor({ state: "attached", timeout: 15000 }).catch(() => {});
  }
  // The credential this sign-in used (the only one so far).
  const first = (await cdp.send("WebAuthn.getCredentials", { authenticatorId })).credentials;
  if (first.length !== 1) throw new Error(`passkey: ${label} has ${first.length} credentials`);
  // Open the admin; the gate sends an administrator short of the rule's
  // passkeys to /account/passkeys/. A plain account is refused or sent
  // elsewhere, which is not the login page either.
  for (let added = 0; ; added++) {
    await page.goto(new URL("/admin/", base).href);
    await page.waitForLoadState("load");
    if (!new URL(page.url()).pathname.startsWith("/account/passkeys/")) break;
    if (added >= 3) throw new Error(`passkey: ${label} still needs passkeys after adding ${added}`);
    await addPasskey(page, cdp, authenticatorId, `browser check ${added + 2}`);
    console.error(`# passkey: ${label} registered passkey ${added + 2} (admin passkey rule)`);
  }
  const at = new URL(page.url()).pathname;
  // Save the credential after every sign-in: its signature counter moved
  // on, and the server refuses a counter that goes backwards. `first` was
  // read after the sign-in, the last time it signed anything.
  if (keyFile) writeFileSync(keyFile, JSON.stringify(first[0]));
  await cdp.send("WebAuthn.removeVirtualAuthenticator", { authenticatorId });
  await cdp.detach();
  await page.close();
  if (at.startsWith("/account/login/") || at.startsWith("/account/setup/")) {
    throw new Error(`passkey: could not sign in as ${label} (still at ${at})`);
  }
}

// Register one more passkey on /account/passkeys/ with the same virtual
// authenticator. The server lists the account's passkeys in
// `excludeCredentials`, and an authenticator holding one of them refuses to
// register, so take them out first. They do not go back: Chromium keeps one
// discoverable credential per account and site, and the caller has already
// read the one it saves.
async function addPasskey(page, cdp, authenticatorId, name) {
  const { credentials: held } = await cdp.send("WebAuthn.getCredentials", { authenticatorId });
  for (const c of held) {
    await cdp.send("WebAuthn.removeCredential", { authenticatorId, credentialId: c.credentialId });
  }
  await page.fill('form[data-passkey="register"] input[name="name"]', name);
  await Promise.all([
    page.waitForResponse(
      (r) => r.request().method() === "POST" && new URL(r.url()).pathname === "/account/passkeys/",
      { timeout: 15000 },
    ),
    page.click('form[data-passkey="register"] button[type="submit"]'),
  ]);
  await page.waitForLoadState("load");
}
