// axe-core over a running site, the second opinion next to TagCheck.
// Run by scripts/check-a11y.sh; needs `playwright` and `@axe-core/playwright`
// (installed by the script into its tools folder).
//
//   node axe-check.mjs --base http://127.0.0.1:29310 --paths paths.txt
//        [--login email --passkey FILE [--setup-link URL]]
//        [--control-setup URL | --control-link URL] [--control-panel /site/NAME/]
//        [--session TOKEN] [--crawl /admin/] [--save dir] [--posts posts.txt] [--expect-lang tag] [--shots dir]
//
// Every page is checked in light and dark colour schemes at a desktop
// width and in the light scheme at a phone width, against WCAG 2.0/2.1/2.2
// A and AA. `--crawl` follows
// same-origin links under that prefix from the paths given (signed in
// first with `--login`, by passkey: passkey.mjs). `--save` writes each page's server HTML (as
// fetched, before scripts) under that folder, for TagCheck.
// `--session` uses a session made in the database (a half-signed-in one, for
// /account/passkey-step/) and fails a page that sends it elsewhere.
// The control room (the capsule, D010, on its loopback door in
// fault-injection debug builds, D026; `--base` is then the room):
// `--control-setup` registers a passkey for an operator through the setup
// link from `engine control-room operator add` (Chromium's virtual
// authenticator), `--control-link` signs in with a break-glass link from
// `engine control-room break-glass`; `--control-panel` is a site's panel
// path, which must then really be the panel. Exit code 1 when axe
// finds violations. `--expect-lang` fails every page the browser shows
// that is not in that language (`<html lang>`) or is the sign-in page:
// the saved HTML cannot show it, because it is fetched without the
// browser's `Secure` cookies (session, language) on plain http. With
// `--expect-lang`, a page wider than a 360 px phone screen fails too, and
// `--shots` keeps a screenshot of each page at that width.
//
// A paths line `PATH >> SELECTOR` opens PATH, clicks SELECTOR (a submit
// button) and checks the page that leads to: a page only a POST shows,
// such as a confirmation page. It is not crawled from.
// `PATH >> upload:FILE >> SELECTOR` gives FILE to the page's file field first.

import { chromium } from "playwright";
import { AxeBuilder } from "@axe-core/playwright";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { passkeySignIn, useSession } from "./passkey.mjs";

const argv = process.argv.slice(2);
const opt = (name) => {
  const i = argv.indexOf(name);
  return i >= 0 ? argv[i + 1] : undefined;
};
const base = opt("--base");
const pathsFile = opt("--paths");
const login = opt("--login");
const passkeyFile = opt("--passkey");
const setupLink = opt("--setup-link");
const session = opt("--session");
const crawl = opt("--crawl");
const controlSetup = opt("--control-setup");
const controlLink = opt("--control-link");
const controlPanel = opt("--control-panel");
const save = opt("--save");
const expectLang = opt("--expect-lang");
// With --expect-lang: save a 360 px screenshot of each page here.
const shots = opt("--shots");
// Pages that answer a form post (a bulk action's result, an import's
// report, a lever's preview): `<path> <form page> <fields> [status]` per
// line, the fields as `a=1&b=2`, or `multipart:a=1&b=2` for a multipart
// form, and the answer's expected HTTP status if given. The form page
// gives the CSRF token (if it has one); the answer is checked like any page.
const postsFile = opt("--posts");
const maxPages = Number(opt("--max") ?? 60);
if (!base || !pathsFile) {
  console.error("usage: axe-check.mjs --base URL --paths FILE [...]");
  process.exit(2);
}

const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const VIEWS = [
  { name: "desktop light", viewport: { width: 1280, height: 900 }, colorScheme: "light" },
  { name: "desktop dark", viewport: { width: 1280, height: 900 }, colorScheme: "dark" },
  { name: "phone light", viewport: { width: 390, height: 844 }, colorScheme: "light" },
];
// Never follow these while crawling: they change state or are not pages.
const SKIP = [/\/logout\//, /\/delete\//, /\.csv$/, /\/file$/, /\/rendition\//, /\/retry\//, /\/revoke\//, /\/restore\//, /\/preview\//];

const browser = await chromium.launch();
const context = await browser.newContext();
let failures = 0;

if (login) {
  try {
    await passkeySignIn(context, base, { setupLink, keyFile: passkeyFile, label: login });
  } catch (e) {
    console.error(`axe-check: ${e.message}`);
    process.exit(2);
  }
}

if (session) await useSession(context, session);

// The control room's own sign-in: its session is its own, never a site's.
if (controlSetup) {
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  await page.goto(controlSetup);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith("/setup/"), { timeout: 15000 }).catch(() => {}),
    page.click('form[data-passkey="setup"] button[type="submit"]'),
  ]);
  await page.waitForLoadState("load");
  if (!(await page.$('form[action="/logout/"]'))) {
    console.error(`axe-check: the control room's setup link did not sign in (at ${page.url()})`);
    process.exit(2);
  }
  await page.close();
} else if (controlLink) {
  const page = await context.newPage();
  await page.goto(controlLink);
  await Promise.all([page.waitForLoadState("load"), page.click('form[action^="/break-glass/"] button[type="submit"]')]);
  await page.waitForLoadState("load");
  if (!(await page.$('form[action="/logout/"]'))) {
    console.error(`axe-check: the break-glass link did not sign in (at ${page.url()})`);
    process.exit(2);
  }
  await page.close();
}

const queue = readFileSync(pathsFile, "utf8").split("\n").map((s) => s.trim()).filter(Boolean);
const seen = new Set();
let checked = 0;
while (queue.length && checked < maxPages) {
  const path = queue.shift();
  if (seen.has(path)) continue;
  seen.add(path);
  const [from, ...steps] = path.split(" >> ");
  const click = steps.at(-1);
  const upload = steps.length > 1 ? steps[0].replace(/^upload:/, "") : undefined;
  const url = new URL(from, base).href;
  // The server's HTML for `--save`: a GET, or the page the click leads to.
  let html;
  if (!click) {
    const res = await context.request.get(url);
    const type = res.headers()["content-type"] ?? "";
    if (!type.startsWith("text/html")) continue;
    html = await res.text();
  }
  checked++;
  for (const view of VIEWS) {
    const page = await context.newPage({});
    await page.setViewportSize(view.viewport);
    await page.emulateMedia({ colorScheme: view.colorScheme });
    await page.goto(url, { waitUntil: "load" });
    if (click) {
      // A DOM click: it submits the form without waiting for animation
      // frames, which headless Chromium may not run while hidden.
      let res;
      const onResponse = (r) => {
        if (r.request().method() === "POST" && r.frame() === page.mainFrame()) res = r;
      };
      page.on("response", onResponse);
      if (upload) await page.setInputFiles('main input[type="file"]', upload);
      // The answer may be at the form's own address.
      await Promise.all([page.waitForNavigation({ waitUntil: "load" }), page.$eval(click, (b) => b.click())]);
      page.off("response", onResponse);
      html ??= res ? await res.text() : await page.content();
    }
    if (save && view === VIEWS[0]) {
      const name = click ? `${from.replace(/[?#].*$/, "")}${click.replace(/[^a-z0-9]+/gi, "_")}.html` : path;
      const file = join(save, name.replace(/^\//, ""), name.endsWith("/") ? "index.html" : "");
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file.endsWith(".html") ? file : `${file}.html`, html);
    }
    // The visual editor renders after it has loaded its data.
    if (await page.$("#hammerwright-editor")) {
      await page.waitForSelector("#hammerwright-editor[data-ready]", { timeout: 15000 });
    }
    // The control room's panel must really be the panel (its session is
    // its own), not its sign-in page.
    if (controlPanel && path === controlPanel) {
      const at = new URL(page.url()).pathname;
      const lights = (await page.$$("section[aria-labelledby='h-comp'] ul.rows > li")).length;
      if (at !== controlPanel || lights === 0) {
        console.log(`${path} [${view.name}] not signed in to the control room (at ${at})`);
        failures++;
      } else if (view === VIEWS[0]) {
        console.log(`axe-check: the control room panel, ${lights} compartment lights`);
      }
    }
    if (expectLang && view === VIEWS[0]) {
      const at = new URL(page.url()).pathname;
      const lang = await page.evaluate(() => document.documentElement.lang);
      if (at.startsWith("/account/login/") || lang !== expectLang) {
        console.log(`${path}: expected a signed-in page in ${expectLang}, got lang="${lang}" at ${at}`);
        failures++;
      }
    }
    if (session && new URL(page.url()).pathname !== new URL(url).pathname) {
      console.log(`${path} [${view.name}] led to ${page.url()}`);
      failures++;
    }
    // Let TagAction finish and transitions settle.
    await page.waitForTimeout(150);
    const result = await new AxeBuilder({ page }).withTags(TAGS).analyze();
    for (const v of result.violations) {
      failures += v.nodes.length;
      console.log(`${path} [${view.name}] ${v.impact ?? ""} ${v.id}: ${v.help}`);
      const targets = v.nodes.slice(0, 3).map((n) => n.target.join(" ")).join(" | ");
      console.log(`    ${v.nodes.length} node(s): ${targets}`);
      // The first node's reason (e.g. the colours and the ratio found).
      const why = (v.nodes[0].failureSummary ?? "").split("\n").slice(1, 2).join(" ").trim();
      if (why) console.log(`    ${why}`);
    }
    // Each engine language at the narrowest common phone (360 px): longer
    // words and taller scripts (Devanagari, Bengali) in the phone's own
    // fonts must not push the page wider than the screen.
    if (expectLang && view === VIEWS[2]) {
      await page.setViewportSize({ width: 360, height: 780 });
      await page.waitForTimeout(100);
      const wide = await page.evaluate(() => {
        const root = document.documentElement;
        if (root.scrollWidth <= root.clientWidth) return [];
        const w = root.clientWidth;
        return [...document.querySelectorAll("body *")]
          .filter((e) => {
            const r = e.getBoundingClientRect();
            return r.width > 0 && r.right > w + 1;
          })
          .slice(0, 3)
          .map((e) => e.tagName.toLowerCase() + (e.id ? `#${e.id}` : "") + (e.classList[0] ? `.${e.classList[0]}` : ""));
      });
      if (wide.length) {
        failures++;
        console.log(`${path} [phone 360 px] wider than the screen in ${expectLang}: ${wide.join(" | ")}`);
      }
      if (shots) {
        mkdirSync(shots, { recursive: true });
        const name = `${expectLang}-${path.replace(/[^a-z0-9]+/gi, "_")}.png`;
        await page.screenshot({ path: join(shots, name), fullPage: true });
      }
    }
    if (crawl && !click && view === VIEWS[0]) {
      const links = await page.$$eval("a[href]", (as) => as.map((a) => a.href));
      for (const l of links) {
        const u = new URL(l);
        if (u.origin !== new URL(base).origin) continue;
        const p = u.pathname + u.search;
        if (!u.pathname.startsWith(crawl) || SKIP.some((r) => r.test(u.pathname))) continue;
        if (!seen.has(p)) queue.push(p);
      }
    }
    await page.close();
  }
}
if (postsFile) {
  const lines = readFileSync(postsFile, "utf8").split("\n").map((s) => s.trim()).filter(Boolean);
  for (const line of lines) {
    const [path, formPage, fieldsRaw = "", want] = line.split(/\s+/);
    // Posted from a page of the signed-in browser, as the form would be
    // (its session cookie, its Origin), with the page's CSRF token.
    const poster = await context.newPage();
    await poster.goto(new URL(formPage, base).href, { waitUntil: "load" });
    const res = await poster.evaluate(
      async ({ url, fieldsRaw }) => {
        const multipart = fieldsRaw.startsWith("multipart:");
        const params = new URLSearchParams(multipart ? fieldsRaw.slice("multipart:".length) : fieldsRaw);
        const csrf = document.querySelector('input[name="_csrf"]')?.value;
        if (csrf !== undefined) params.append("_csrf", csrf);
        let body = params;
        if (multipart) {
          body = new FormData();
          for (const [k, v] of params) body.append(k, v);
        }
        const r = await fetch(url, { method: "POST", body, credentials: "same-origin" });
        return { status: r.status, type: r.headers.get("content-type") ?? "", text: await r.text() };
      },
      { url: new URL(path, base).href, fieldsRaw },
    );
    await poster.close();
    if (!res.type.startsWith("text/html")) {
      console.log(`${path} (posted): not an HTML answer (${res.status} ${res.type})`);
      failures++;
      continue;
    }
    if (want && String(res.status) !== want) {
      console.log(`${path} (posted ${fieldsRaw}): answered ${res.status}, expected ${want}`);
      failures++;
      continue;
    }
    // It must be the answer to the post, not a sign-in page.
    if (/<h1>Sign in<\/h1>|Form expired/.test(res.text)) {
      console.log(`${path} (posted): answered with a sign-in or expired-form page (${res.status})`);
      failures++;
      continue;
    }
    checked++;
    const html = res.text;
    if (save) {
      const file = join(save, "posted", path.replace(/^\//, ""), `${checked}.html`);
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, html);
    }
    for (const view of VIEWS) {
      const page = await context.newPage({});
      await page.setViewportSize(view.viewport);
      await page.emulateMedia({ colorScheme: view.colorScheme });
      // At the form's address, so its styles and scripts load.
      await page.goto(new URL(formPage, base).href, { waitUntil: "load" });
      await page.setContent(html, { waitUntil: "load" });
      await page.waitForTimeout(150);
      const result = await new AxeBuilder({ page }).withTags(TAGS).analyze();
      for (const v of result.violations) {
        failures += v.nodes.length;
        console.log(`${path} (posted) [${view.name}] ${v.impact ?? ""} ${v.id}: ${v.help}`);
        const targets = v.nodes.slice(0, 3).map((n) => n.target.join(" ")).join(" | ");
        console.log(`    ${v.nodes.length} node(s): ${targets}`);
      }
      await page.close();
    }
  }
}
await browser.close();
console.log(`axe-check: ${checked} page(s) in ${VIEWS.length} views, ${failures} violation node(s) on ${base}`);
process.exit(failures ? 1 : 0);
