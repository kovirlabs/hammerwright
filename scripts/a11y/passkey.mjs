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
// The admin passkey rule stays on (`[auth] admin_passkeys`, default 1;
// DECISIONS.md, D014): after the setup link the account opens /admin/.
// While the admin gate sends it to /account/passkeys/ it registers one more
// passkey on the same virtual authenticator; while it sends it to the
// backup step (/account/backup/, D008) it saves recovery codes and types
// one back, as a real administrator would.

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
    // The answer signs in and goes on to the backup step: wait for it.
    await page
      .waitForURL((u) => !u.pathname.startsWith("/account/setup/"), { timeout: 15000 })
      .catch(() => {});
  }
  // The credential this sign-in used (the only one so far).
  const first = (await cdp.send("WebAuthn.getCredentials", { authenticatorId })).credentials;
  if (first.length !== 1) throw new Error(`passkey: ${label} has ${first.length} credentials`);
  // Open the admin; the gate sends an administrator short of the rule's
  // passkeys to /account/passkeys/ and one without a backup to
  // /account/backup/. A plain account is refused or sent elsewhere, which
  // is not the login page either.
  for (let step = 0; ; step++) {
    await page.goto(new URL("/admin/", base).href);
    await page.waitForLoadState("load");
    const path = new URL(page.url()).pathname;
    if (step >= 4) throw new Error(`passkey: ${label} still stopped at ${path} after ${step} steps`);
    if (path.startsWith("/account/passkeys/")) {
      await addPasskey(page, cdp, authenticatorId, `browser check ${step + 2}`);
      console.error(`# passkey: ${label} registered passkey ${step + 2} (admin passkey rule)`);
    } else if (path.startsWith("/account/backup/")) {
      await confirmCodes(page);
      console.error(`# passkey: ${label} saved and confirmed recovery codes (backup step)`);
    } else {
      break;
    }
  }
  const at = new URL(page.url()).pathname;
  // What the page said, for the error below.
  const said = (await page.locator('[role="alert"], #flash').allTextContents().catch(() => []))
    .map((t) => t.trim())
    .filter(Boolean)
    .join(" | ");
  // Save the credential after every sign-in: its signature counter moved
  // on, and the server refuses a counter that goes backwards. `first` was
  // read after the sign-in, the last time it signed anything.
  if (keyFile) writeFileSync(keyFile, JSON.stringify(first[0]));
  await cdp.send("WebAuthn.removeVirtualAuthenticator", { authenticatorId });
  await cdp.detach();
  await page.close();
  if (at.startsWith("/account/login/") || at.startsWith("/account/setup/")) {
    throw new Error(`passkey: could not sign in as ${label} (still at ${at}${said ? `: ${said}` : ""})`);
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

// The backup step: make recovery codes (shown once) and type the first one
// back, which confirms the set without using the code up.
async function confirmCodes(page) {
  await Promise.all([
    page.waitForResponse(
      (r) => r.request().method() === "POST" && new URL(r.url()).pathname === "/account/backup/",
      { timeout: 15000 },
    ),
    page.click('form:has(input[name="action"][value="codes"]) button[type="submit"]'),
  ]);
  await page.waitForLoadState("load");
  const code = (await page.locator("ol li code").first().textContent({ timeout: 15000 })).trim();
  await page.fill('form:has(input[name="action"][value="confirm"]) input[name="code"]', code);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith("/account/backup/"), { timeout: 15000 }),
    page.click('form:has(input[name="action"][value="confirm"]) button[type="submit"]'),
  ]);
}

// Give the browser a session made in the database (`half_session` in
// scripts/lib.sh). The base is http://localhost, where Chromium keeps
// `Secure` cookies.
export async function useSession(context, token) {
  await context.addCookies([
    { name: "__Host-hammerwright_session", value: token, domain: "localhost", path: "/", secure: true, httpOnly: true, sameSite: "Lax" },
  ]);
}
