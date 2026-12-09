// Phone-first check of the engine's pages (D005): every page at 360 and
// 390 CSS px, left-to-right and right-to-left, with a full-page
// screenshot each, and per page:
//   - tap targets under 44 CSS px (inline links inside a sentence are
//     exempt, as in WCAG 2.5.8; a checkbox counts with its label),
//   - content wider than the screen (sideways scrolling),
//   - transferred size (compressed, every request of the page) and
//     JavaScript size; over 100 KB or 30 KB is reported.
//
//   node phone-check.mjs --base http://127.0.0.1:PORT --out DIR
//        [--login email --password-env VAR] [--crawl /admin/]
//        [--paths file] [--max 80]
//
// A paths line `PATH >> SELECTOR` opens PATH, clicks SELECTOR (a submit
// button) and checks the page that leads to: a page only a POST shows,
// such as a confirmation page.
//
// Right-to-left: until the admin is translated, `dir="rtl" lang="ar"` is
// set on the page after it loads (the layout mirrors the same way).
// Exit status 1 when any page has a small tap target or sideways scroll.
import { chromium } from "playwright";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";

const args = process.argv.slice(2);
const opt = (name) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};
const base = opt("--base");
const out = opt("--out") ?? "phone-shots";
const login = opt("--login");
const passwordEnv = opt("--password-env");
const crawl = opt("--crawl");
const max = Number(opt("--max") ?? 80);
const pathsFile = opt("--paths");
mkdirSync(out, { recursive: true });

const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 390, height: 800 }, hasTouch: true, deviceScaleFactor: 1 });
const page = await context.newPage();
if (login) {
  await page.goto(new URL("/account/login/", base).href);
  await page.fill('input[name="email"]', login);
  await page.fill('input[name="password"]', process.env[passwordEnv] ?? "");
  await Promise.all([page.waitForLoadState("load"), page.click('main button[type="submit"]')]);
  if (new URL(page.url()).pathname.startsWith("/account/login/")) {
    console.error(`phone-check: could not sign in as ${login}`);
    process.exit(2);
  }
}

const paths = pathsFile ? readFileSync(pathsFile, "utf8").split("\n").filter(Boolean) : [];
const seen = new Set(paths);
if (crawl) {
  if (!seen.has(crawl)) paths.push(crawl), seen.add(crawl);
  for (let i = 0; i < paths.length && paths.length < max; i++) {
    if (paths[i].includes(" >> ")) continue;
    await page.goto(new URL(paths[i], base).href);
    const links = await page.$$eval("a[href]", (as) => as.map((a) => a.getAttribute("href")));
    for (const h of links) {
      if (!h || !h.startsWith(crawl) || h.includes("export.csv") || seen.has(h)) continue;
      // One page per shape: /admin/jobs/12/ and /admin/jobs/13/ look alike.
      const shape = h.replace(/\/\d+\//g, "/N/").replace(/[?&]page=\d+/, "");
      if ([...seen].some((s) => s.replace(/\/\d+\//g, "/N/").replace(/[?&]page=\d+/, "") === shape)) continue;
      seen.add(h);
      paths.push(h);
      if (paths.length >= max) break;
    }
  }
}

let failed = false;
const report = [];
for (const path of paths) {
  for (const dir of ["ltr", "rtl"]) {
    for (const width of [360, 390]) {
      await page.setViewportSize({ width, height: 800 });
      let bytes = 0;
      let js = 0;
      const sizes = [];
      const onResponse = (r) => sizes.push(r);
      page.on("response", onResponse);
      // Each view is a fresh navigation (the server sends no-store pages).
      const [from, click] = path.split(" >> ");
      await page.goto(new URL(from, base).href, { waitUntil: "load" });
      if (click) {
        sizes.length = 0;
        // A DOM click: it submits the form without waiting for animation
        // frames, which headless Chromium may not run while hidden.
        await page.$eval(click, (b) => b.click());
        await page.waitForURL((u) => u.pathname !== new URL(from, base).pathname, { waitUntil: "load" });
      }
      page.off("response", onResponse);
      for (const r of sizes) {
        const s = await r.request().sizes().catch(() => null);
        if (!s) continue;
        const n = s.responseBodySize + s.responseHeadersSize;
        bytes += n;
        if (r.request().resourceType() === "script") js += s.responseBodySize;
      }
      if (dir === "rtl") {
        await page.evaluate(() => {
          document.documentElement.dir = "rtl";
          document.documentElement.lang = "ar";
        });
      }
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
        return { small, sideways };
      });
      const name = `${path.replace(/[^a-z0-9]+/gi, "_").replace(/^_|_$/g, "") || "root"}-${width}-${dir}.png`;
      // The whole page: the viewport grown to the page's height (a
      // `fullPage` capture stalls on some admin pages in headless Chromium).
      const h = await page.evaluate(() => document.documentElement.scrollHeight);
      await page.setViewportSize({ width, height: Math.min(Math.max(h, 800), 8000) });
      await page
        .screenshot({ path: `${out}/${name}`, animations: "disabled", timeout: 15000 })
        .catch((e) => console.log(`screenshot failed: ${path} ${width} ${dir}: ${e.message.split("\n")[0]}`));
      const heavy = bytes > 100 * 1024 || js > 30 * 1024;
      if (found.small.length || found.sideways) failed = true;
      report.push({ path, width, dir, kb: Math.round(bytes / 1024), js_kb: Math.round(js / 1024), heavy, ...found });
      if (found.small.length || found.sideways) {
        console.log(`!! ${path} ${width} ${dir}: ${found.sideways ? "sideways scroll; " : ""}${found.small.length} small: ${found.small.slice(0, 4).join("; ")}`);
      }
    }
  }
}
writeFileSync(`${out}/report.json`, JSON.stringify(report, null, 1));
const byPath = new Map();
for (const r of report) if (r.dir === "ltr" && r.width === 390) byPath.set(r.path, r);
for (const r of byPath.values()) {
  if (r.heavy) console.log(`heavy: ${r.path} ${r.kb} KB transferred, ${r.js_kb} KB JavaScript`);
}
console.log(`phone-check: ${paths.length} pages x 4 views, screenshots in ${out}`);
await browser.close();
process.exit(failed ? 1 : 0);
