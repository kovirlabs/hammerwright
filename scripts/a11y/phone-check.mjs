// Phone-first gate on the engine's pages (D005, D034): every page at 360
// and 390 CSS px, in English (left to right) and in Arabic (right to
// left), with a full-page screenshot each. A page fails on
//   - a tap target under 44 CSS px (inline links inside a sentence are
//     exempt, as in WCAG 2.5.8; a checkbox counts with its label),
//   - content wider than the screen (sideways scrolling),
//   - a bulk bar that covers rows before one is ticked, or is off the
//     screen once one is,
//   - its size on a first visit (empty cache, every request, as
//     transferred): over SIZE_LIMIT, or its own line in PAGE_LIMITS.
// Then the key pages in SLOW_PAGES load on a throttled connection and CPU
// (a low-end phone on slow 3G), each against its own time limits.
//
//   node phone-check.mjs --base http://localhost:PORT --out DIR
//        --admin EMAIL --admin-link URL --admin-paths FILE
//        --editor EMAIL --editor-link URL --editor-paths FILE
//        --public-paths FILE [--half-session TOKEN --half-paths FILE]
//        [--enrol-session TOKEN --enrol-paths FILE]
//        [--crawl /admin/] [--max 80] [--slow-runs 3]
//   node phone-check.mjs --room --base http://localhost:PORT --out DIR
//        --operator-link URL --operator-paths FILE --public-paths FILE
//        --room-site NAME [--slow-runs 3]
//
// Three visitors, because none sees every page: an administrator (no
// content rights, R14), an editor and someone signed out. The first two
// sign in with a passkey through their setup link (passkey.mjs), so the
// base is http://localhost:PORT, and their pages are crawled from `--crawl`.
// `--half-session` adds a fourth, who still owes the passkey after a provider
// sign-in (/account/passkey-step/): a session made in the database.
// `--enrol-session` adds one who adds a first second factor there.
//
// A paths line `PATH >> SELECTOR` opens PATH, clicks SELECTOR (a submit
// button) and checks the page that leads to: a page only a POST shows,
// such as a confirmation page.
//
// The language is chosen as a visitor does, with the switcher's link
// (/_engine/lang/?set=ar), and every page must then say so: an Arabic view
// that is not `lang="ar" dir="rtl"` fails.
//
// Writes DIR/report.json. Exit status 1 when anything above fails.
import { chromium } from "playwright";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { passkeySignIn, useSession } from "./passkey.mjs";

// First-visit budget of a page, in KB (1024 bytes) as transferred.
const SIZE_LIMIT = { kb: 100, js_kb: 30 };
// Pages that need more: measured, named, with the reason. Don't raise
// SIZE_LIMIT for one page.
const PAGE_LIMITS = [
  // The visual editor's script (Svelte and TipTap) is about 170 KB
  // compressed, and the page also loads the site's own page in its preview
  // frame: 269 KB, 197 KB of it JavaScript. Only that page loads it; the
  // plain edit form does the same work within SIZE_LIMIT.
  { page: /^\/admin\/editor\//, kb: 300, js_kb: 215 },
];

// Low-end Android on slow 3G: Chrome DevTools' "Slow 3G" (400 kbit/s with
// 2 s before each answer) and its 6x CPU slowdown for a low-end phone.
const SLOW_NETWORK = { offline: false, latency: 2000, downloadThroughput: 51200, uploadThroughput: 51200 };
const SLOW_CPU = 6;
// First visit, empty cache, median of the runs, in ms: first paint of
// content and the load event. The measurements behind the limits are in
// DECISIONS.md ("Phone-first release gates").
const SLOW_PAGES = [
  { name: "sign-in", visitor: "public", path: "/account/login/", paint: 6000, load: 6000 },
  { name: "dashboard", visitor: "editor", path: "/admin/", paint: 6500, load: 6500 },
  { name: "content list", visitor: "editor", path: "/admin/content/article/", paint: 6500, load: 6500 },
  { name: "content edit form", visitor: "editor", path: "/admin/content/article/1/", paint: 6500, load: 6500 },
  { name: "jobs", visitor: "admin", path: "/admin/jobs/", paint: 6500, load: 6500 },
];

const LANGUAGES = [
  { lang: "en", dir: "ltr" },
  { lang: "ar", dir: "rtl" },
];
// The control room's capsule (`--room`, D010, D026): its own pages on its
// loopback door, signed out (`--public-paths`: sign-in, a break-glass
// link's confirmation page) and as an operator (`--operator-link`, the
// room's setup link; `--operator-paths`). The room is in English only, so
// right to left is its pages laid out with `dir="rtl"` set on them: what
// an Arabic room would have to hold.
const ROOM_LANGUAGES = [
  { lang: "en", dir: "ltr" },
  { lang: "en", dir: "rtl", forced: true },
];
// Links that are not pages, or that change something.
const SKIP = [/\/logout\//, /\.csv$/, /\/file$/, /\/rendition\//, /\/preview\//];

const args = process.argv.slice(2);
const opt = (name) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};
const base = opt("--base");
const out = opt("--out") ?? "phone-shots";
const crawl = opt("--crawl");
const max = Number(opt("--max") ?? 80);
const slowRuns = Number(opt("--slow-runs") ?? 3);
const room = args.includes("--room");
const roomSite = opt("--room-site");
const ROOM_SLOW_PAGES = [
  { name: "room sign-in", visitor: "public", path: "/", paint: 6000, load: 6000 },
  { name: "room site panel", visitor: "operator", path: `/site/${roomSite}/`, paint: 6500, load: 6500 },
];
mkdirSync(out, { recursive: true });

const browser = await chromium.launch();
const problems = [];
const problem = (text) => {
  problems.push(text);
  console.log(`!! ${text}`);
};

const visitors = [];
const halves = ["half", "enrol"].filter((n) => opt(`--${n}-session`));
for (const name of room ? ["public", "operator"] : ["public", "admin", "editor", ...halves]) {
  const paths = readFileSync(opt(`--${name}-paths`), "utf8").split("\n").filter(Boolean);
  const context = await browser.newContext({ viewport: { width: 390, height: 800 }, hasTouch: true, deviceScaleFactor: 1 });
  const login = opt(`--${name}`);
  if (room && name === "operator") await roomSignIn(context, opt("--operator-link"));
  else if (login) await passkeySignIn(context, base, { setupLink: opt(`--${name}-link`), label: login });
  if (halves.includes(name)) await useSession(context, opt(`--${name}-session`));
  const page = await context.newPage();
  const listed = new Set(paths);
  if (login && crawl) await follow(page, paths);
  visitors.push({ name, context, page, paths, listed, cdp: await context.newCDPSession(page) });
}

// The room's own sign-in through its setup link (as axe-check.mjs does).
async function roomSignIn(context, setupLink) {
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  await page.goto(setupLink);
  await Promise.all([
    page.waitForURL((u) => !u.pathname.startsWith("/setup/"), { timeout: 15000 }).catch(() => {}),
    page.click('form[data-passkey="setup"] button[type="submit"]'),
  ]);
  await page.waitForLoadState("load");
  if (!(await page.$('form[action="/logout/"]'))) {
    console.error(`phone-check: the control room's setup link did not sign in (at ${page.url()})`);
    process.exit(2);
  }
  await page.close();
}

// Add the pages linked from `paths` under `--crawl`, up to `--max`.
async function follow(page, paths) {
  // One page per shape: /admin/jobs/12/ and /admin/jobs/13/ look alike.
  const shape = (h) => h.replace(/\/\d+\//g, "/N/").replace(/[?&]page=\d+/, "").replace(/\?$/, "");
  if (!paths.includes(crawl)) paths.push(crawl);
  const seen = new Set(paths.map(shape));
  for (let i = 0; i < paths.length && paths.length < max; i++) {
    if (paths[i].includes(" >> ")) continue;
    await page.goto(new URL(paths[i], base).href);
    const links = await page.$$eval("a[href]", (as) => as.map((a) => a.getAttribute("href")));
    for (const h of links) {
      if (!h || !h.startsWith(crawl) || h.includes("export.csv") || SKIP.some((s) => s.test(h)) || seen.has(shape(h))) continue;
      seen.add(shape(h));
      paths.push(h);
      if (paths.length >= max) break;
    }
  }
}

// Open a paths line (`PATH`, `PATH >> SELECTOR` or `PATH >> upload:FILE >>
// SELECTOR`, as in axe-check.mjs). With `measure`, as a first visit (empty cache) whose
// transferred bytes are added up; scripts that load more after the page is
// up count too.
async function open({ page, cdp }, path, measure) {
  const [from, ...steps] = path.split(" >> ");
  const click = steps.at(-1);
  const upload = steps.length > 1 ? steps[0].replace(/^upload:/, "") : undefined;
  if (click) await page.goto(new URL(from, base).href, { waitUntil: "load" });
  // From an empty page: what the one before still loads (the visual editor's
  // scripts) is dropped, not counted as this one's.
  else if (measure) await page.goto("about:blank");
  if (upload) await page.setInputFiles('main input[type="file"]', upload);
  // Counted from this page's own request on: what the page with the form
  // (`click`) still loads when its button is pressed is not this one's.
  const requests = [];
  const started = new Set();
  const onRequest = (r) => {
    if (r.isNavigationRequest() && r.frame() === page.mainFrame() && !r.redirectedFrom()) started.clear();
    started.add(r);
  };
  const onFinished = (r) => requests.push(r);
  if (measure) {
    await cdp.send("Network.clearBrowserCache");
    page.on("request", onRequest);
    page.on("requestfinished", onFinished);
  }
  let status = 200;
  if (click) {
    // A DOM click: it submits the form without waiting for animation
    // frames, which headless Chromium may not run while hidden.
    // The answer may be at the form's own address.
    await Promise.all([page.waitForNavigation({ waitUntil: "load" }), page.$eval(click, (b) => b.click())]);
  } else {
    status = (await page.goto(new URL(from, base).href, { waitUntil: "load" }))?.status() ?? 200;
  }
  if (!measure) return { status };
  // A page with an open event stream never goes idle: what came in by then.
  await page.waitForLoadState("networkidle", { timeout: 3000 }).catch(() => {});
  page.off("request", onRequest);
  page.off("requestfinished", onFinished);
  let bytes = 0;
  let js = 0;
  const own = requests.filter((r) => started.has(r));
  for (const r of own) {
    if (!r.url().startsWith("http")) continue;
    const s = await r.sizes();
    const n = Math.max(0, s.responseBodySize) + s.responseHeadersSize;
    bytes += n;
    if (r.resourceType() === "script") js += n;
  }
  return { status, kb: +(bytes / 1024).toFixed(1), js_kb: +(js / 1024).toFixed(1), requests: own.length };
}

const pages = [];

const budget = (path) => PAGE_LIMITS.find((l) => l.page.test(path)) ?? SIZE_LIMIT;
for (const visitor of visitors) {
  const { page } = visitor;
  for (const { lang, dir, forced } of room ? ROOM_LANGUAGES : LANGUAGES) {
    if (!room) await page.goto(new URL(`/_engine/lang/?set=${lang}&next=/account/login/`, base).href);
    for (const path of visitor.paths) {
    for (const width of [390, 360]) {
      await page.setViewportSize({ width, height: 800 });
      // The size doesn't depend on the width: measured once a language.
      const { status, ...size } = await open(visitor, path, width === 390);
      if (visitor.name === "half" && new URL(page.url()).pathname !== path) problem(`${path} led the half session to ${page.url()}`);
      if (forced) await page.evaluate(() => document.documentElement.setAttribute("dir", "rtl"));
      const found = await page.evaluate(() => {
        const small = [];
        const sel = 'a[href], button, input:not([type="hidden"]), select, textarea, summary, [role="button"]';
        for (const el of document.querySelectorAll(sel)) {
          const cs = getComputedStyle(el);
          if (cs.visibility === "hidden" || cs.display === "none" || el.closest("[hidden], thead")) continue;
          let r = el.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (el.tagName === "A" && cs.display === "inline") {
            const p = el.parentElement;
            const text = (p?.textContent ?? "").trim();
            if (text.length > (el.textContent ?? "").trim().length + 2) continue; // in a sentence
          }
          if (el.type === "checkbox" || el.type === "radio" || el.type === "file") {
            const l = el.closest("label") ?? el.labels?.[0];
            if (l) {
              const lr = l.getBoundingClientRect();
              r = { width: Math.max(r.width, lr.width), height: Math.max(r.height, lr.height) };
            }
          }
          if (r.height < 43.5 || r.width < 43.5) {
            const name = (el.textContent || el.getAttribute("aria-label") || el.name || el.id || el.tagName).trim().slice(0, 40);
            small.push(`${el.tagName.toLowerCase()} "${name}" ${Math.round(r.width)}x${Math.round(r.height)}`);
          }
        }
        const sideways = document.documentElement.scrollWidth > document.documentElement.clientWidth + 1;
        const { lang, dir } = document.documentElement;
        // Select mode: the bulk bar covers no row until one is ticked, then
        // it is on the screen with that row.
        let bar = "";
        const form = document.querySelector(".kit-bar");
        const tick = document.querySelector(".kit-row-check input");
        if (form && tick) {
          const b = form.getBoundingClientRect();
          const under = [...document.querySelectorAll("main tbody tr")].filter((tr) => {
            const r = tr.getBoundingClientRect();
            return r.top < b.bottom - 1 && r.bottom > b.top + 1;
          });
          if (under.length) bar = `the bulk bar covers ${under.length} row(s) with nothing ticked`;
          // With the ticked row at the top: before that, a long menu can fill
          // the screen, and the bar never leaves <main>.
          tick.checked = true;
          tick.closest("tr").scrollIntoView({ block: "start", behavior: "instant" });
          if (form.getBoundingClientRect().bottom > innerHeight + 1) bar ||= "the bulk bar is off the screen with a row ticked";
          tick.checked = false;
          scrollTo({ top: 0, behavior: "instant" });
        }
        return { small, sideways, lang, dir, bar };
      });
      const at = `${visitor.name} ${path} ${width} ${lang}`;
      if (status >= 400 && visitor.listed.has(path)) problem(`${at}: answered ${status}`);
      if (found.lang !== lang || (found.dir || "ltr") !== dir) {
        problem(`${at}: expected ${lang} ${dir}, got lang="${found.lang}" dir="${found.dir}"`);
      }
      if (found.sideways) problem(`${at}: sideways scroll`);
      if (found.small.length) problem(`${at}: ${found.small.length} small: ${found.small.slice(0, 4).join("; ")}`);
      if (found.bar) problem(`${at}: ${found.bar}`);
      const limit = budget(path);
      if (size.kb > limit.kb) problem(`${at}: ${size.kb} KB transferred, over ${limit.kb}`);
      if (size.js_kb > limit.js_kb) problem(`${at}: ${size.js_kb} KB of JavaScript, over ${limit.js_kb}`);
      const name = `${visitor.name}-${path.replace(/upload:.*\//, "").replace(/[^a-z0-9]+/gi, "_").replace(/^_|_$/g, "") || "root"}-${width}-${dir}.png`;
      // The whole page: the viewport grown to the page's height (a
      // `fullPage` capture stalls on some admin pages in headless Chromium).
      const h = await page.evaluate(() => document.documentElement.scrollHeight);
      await page.setViewportSize({ width, height: Math.min(Math.max(h, 800), 8000) });
      await page
        .screenshot({ path: `${out}/${name}`, animations: "disabled", timeout: 15000 })
        .catch((e) => console.log(`screenshot failed: ${path} ${width} ${dir}: ${e.message.split("\n")[0]}`));
      pages.push({ visitor: visitor.name, path, width, status, ...size, ...found });
    }
    }
  }
}

// The slow run: an own tab per page load, so no other page is throttled.
const slow = [];
for (const key of room ? ROOM_SLOW_PAGES : SLOW_PAGES) {
  const { context } = visitors.find((v) => v.name === key.visitor);
  const runs = [];
  for (let i = 0; i < slowRuns; i++) {
    const page = await context.newPage();
    // No view transitions: headless Chromium may stop painting after one.
    await page.emulateMedia({ reducedMotion: "reduce" });
    const cdp = await context.newCDPSession(page);
    await cdp.send("Network.enable");
    await cdp.send("Network.clearBrowserCache");
    await cdp.send("Network.emulateNetworkConditions", SLOW_NETWORK);
    await cdp.send("Emulation.setCPUThrottlingRate", { rate: SLOW_CPU });
    const r = await page.goto(new URL(key.path, base).href, { waitUntil: "load", timeout: 120000 });
    if (r.status() >= 400 || new URL(page.url()).pathname !== key.path) {
      problem(`slow 3G: ${key.name}: answered ${r.status()} at ${page.url()}`);
    }
    runs.push(
      await page.evaluate(async () => {
        const nav = performance.getEntriesByType("navigation")[0];
        const painted = () => performance.getEntriesByName("first-contentful-paint")[0];
        for (let n = 0; n < 50 && !(painted() && nav.loadEventEnd); n++) await new Promise((ok) => setTimeout(ok, 100));
        return { paint: Math.round(painted()?.startTime ?? Infinity), load: Math.round(nav.loadEventEnd) };
      }),
    );
    await page.close();
  }
  const median = (k) => runs.map((r) => r[k]).sort((a, b) => a - b)[Math.floor(runs.length / 2)];
  const got = { paint: median("paint"), load: median("load") };
  slow.push({ name: key.name, path: key.path, ...got, limits: { paint: key.paint, load: key.load }, runs });
  console.log(`slow 3G: ${key.name}: first paint ${got.paint} ms (limit ${key.paint}), loaded ${got.load} ms (limit ${key.load})`);
  for (const k of ["paint", "load"]) {
    if (!(got[k] <= key[k])) problem(`slow 3G: ${key.name}: ${k} ${got[k]} ms, over ${key[k]}`);
  }
}

writeFileSync(`${out}/report.json`, JSON.stringify({ problems, pages, slow }, null, 1));
const measured = pages.filter((p) => p.kb !== undefined);
const largest = (k, list) => list.reduce((a, b) => (b[k] > a[k] ? b : a));
const general = measured.filter((p) => budget(p.path) === SIZE_LIMIT);
for (const [what, list] of [["general budget", general], ["own limit", measured.filter((p) => !general.includes(p))]]) {
  if (!list.length) continue;
  const [a, b] = [largest("kb", list), largest("js_kb", list)];
  console.log(`largest (${what}): ${a.path} ${a.kb} KB; most JavaScript: ${b.path} ${b.js_kb} KB`);
}
console.log(`phone-check: ${pages.length} views of ${pages.length / 4} pages, ${problems.length} problems, screenshots in ${out}`);
await browser.close();
process.exit(problems.length ? 1 : 0);
