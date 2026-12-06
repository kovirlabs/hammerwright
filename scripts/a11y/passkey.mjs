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

import { existsSync, readFileSync, writeFileSync } from "node:fs";

export async function passkeySignIn(context, base, { setupLink, keyFile, label = keyFile }) {
  const page = await context.newPage();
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
    await page.goto(new URL("/account/passkeys/", base).href);
  }
  await page.waitForLoadState("load");
  const at = new URL(page.url()).pathname;
  // Save the credential after every sign-in: its signature counter moved
  // on, and the server refuses a counter that goes backwards.
  const { credentials } = await cdp.send("WebAuthn.getCredentials", { authenticatorId });
  if (credentials.length !== 1) throw new Error(`passkey: ${label} has ${credentials.length} credentials`);
  if (keyFile) writeFileSync(keyFile, JSON.stringify(credentials[0]));
  await cdp.send("WebAuthn.removeVirtualAuthenticator", { authenticatorId });
  await cdp.detach();
  await page.close();
  if (at.startsWith("/account/login/") || at.startsWith("/account/setup/")) {
    throw new Error(`passkey: could not sign in as ${label} (still at ${at})`);
  }
}
