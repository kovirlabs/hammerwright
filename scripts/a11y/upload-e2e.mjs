// The media page's upload script (crates/engine-admin/assets/upload.mjs) in
// a real browser, as an editor on a cheap phone: 360 px, slow 3G and a slow
// CPU (D005). Part of the phone-first release gate (scripts/check-phone.sh).
//
//   node upload-e2e.mjs --base http://localhost:PORT --out DIR
//        --editor EMAIL --editor-link URL
//
// The page is opened through a small TCP relay of this script, so a lost
// connection is a real one: sockets are cut and new ones refused. (Cookies
// don't depend on the port, so signing in at `--base` counts for both.)
//
// Checked: a photo made smaller and upright, a cut and a reload in the
// middle that continue where the server stopped, pause and cancel, the
// original on request and when the browser can't make photos smaller, PDFs
// left alone, the refusals' texts, what is kept in the browser and that
// signing out clears it, Arabic from right to left, axe, 44 px targets, and
// the form with JavaScript off.
import { AxeBuilder } from "@axe-core/playwright";
import { chromium } from "playwright";
import { connect, createServer } from "node:net";
import { mkdirSync, writeFileSync } from "node:fs";
import { passkeySignIn } from "./passkey.mjs";

const args = process.argv.slice(2);
const opt = (name) => args[args.indexOf(name) + 1];
const base = opt("--base");
const out = opt("--out");
mkdirSync(out, { recursive: true });

// As in phone-check.mjs.
const SLOW_NETWORK = { offline: false, latency: 2000, downloadThroughput: 51200, uploadThroughput: 51200 };
const SLOW_CPU = 6;
const TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const NOTE = "hammerwright_upload";
const UPLOADS = "/admin/api/media/uploads/";

let failed = 0;
let last = Date.now();
const check = (ok, text) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok" : "!!"} ${text} (${((Date.now() - last) / 1000).toFixed(1)} s)`);
  last = Date.now();
};

// ----- The relay ---------------------------------------------------------------
const sockets = new Set();
let cut = false;
const relay = createServer((down) => {
  if (cut) return void down.destroy();
  const up = connect(Number(new URL(base).port), "127.0.0.1");
  for (const s of [down, up]) {
    sockets.add(s);
    s.on("error", () => {});
    s.on("close", () => {
      sockets.delete(s);
      down.destroy();
      up.destroy();
    });
  }
  down.pipe(up).pipe(down);
});
await new Promise((ok) => relay.listen(0, "127.0.0.1", ok));
const site = `http://localhost:${relay.address().port}`;
const setCut = (on) => {
  cut = on;
  if (on) for (const s of sockets) s.destroy();
};

// ----- Files ---------------------------------------------------------------------
const browser = await chromium.launch();
const options = { viewport: { width: 360, height: 800 }, hasTouch: true, deviceScaleFactor: 1, reducedMotion: "reduce" };
const context = await browser.newContext(options);

// A 12-megapixel photo as phones store it: lying on its side, with an EXIF
// note to turn it (orientation 6). Upright it is 3000x4000 with a red top
// left, green top right, blue bottom left and white bottom right corner.
async function photo() {
  const page = await context.newPage();
  const b64 = await page.evaluate(async () => {
    const c = document.createElement("canvas");
    c.width = 4000;
    c.height = 3000;
    const x = c.getContext("2d");
    const g = x.createLinearGradient(0, 0, 4000, 3000);
    g.addColorStop(0, "#345");
    g.addColorStop(1, "#ca8");
    x.fillStyle = g;
    x.fillRect(0, 0, 4000, 3000);
    // Detail, the same on every run, so the file has a photo's size.
    let n = 7;
    const rnd = (m) => (n = (n * 48271) % 2147483647) % m;
    for (let i = 0; i < 60000; i++) {
      x.fillStyle = `hsl(${rnd(360)} 40% ${30 + rnd(40)}% / 0.5)`;
      x.fillRect(rnd(4000), rnd(3000), 4 + rnd(40), 4 + rnd(40));
    }
    // Turned clockwise for display: stored (x, y) shows at (3000 - y, x).
    for (const [color, sx, sy] of [["#f00", 0, 2500], ["#0f0", 0, 0], ["#00f", 3500, 2500], ["#fff", 3500, 0]]) {
      x.fillStyle = color;
      x.fillRect(sx, sy, 500, 500);
    }
    const blob = await new Promise((ok) => c.toBlob(ok, "image/jpeg", 0.95));
    const bytes = new Uint8Array(await blob.arrayBuffer());
    let s = "";
    for (let i = 0; i < bytes.length; i += 32768) s += String.fromCharCode(...bytes.subarray(i, i + 32768));
    return btoa(s);
  });
  await page.close();
  const jpeg = Buffer.from(b64, "base64");
  const exif = Buffer.from("ffe100224578696600004d4d002a000000080001011200030000000100060000" + "00000000", "hex");
  return Buffer.concat([jpeg.subarray(0, 2), exif, jpeg.subarray(2)]);
}
const pdf = (bytes) => Buffer.concat([Buffer.from("%PDF-1.4\n"), Buffer.alloc(bytes - 15, "% filler\n"), Buffer.from("%%EOF\n")]);

const PHOTO = { name: "Secret holiday.jpg", mimeType: "image/jpeg", buffer: await photo() };
console.log(`# the photo: ${PHOTO.buffer.length} bytes`);

// ----- The page --------------------------------------------------------------------
await passkeySignIn(context, base, { setupLink: opt("--editor-link"), label: opt("--editor") });

async function open(ctx, { slow = false } = {}) {
  const page = await ctx.newPage();
  const seen = [];
  page.on("request", (r) => {
    const path = new URL(r.url()).pathname;
    if (path.startsWith(UPLOADS)) seen.push({ method: r.method(), path, offset: Number(r.headers()["upload-offset"]), length: Number(r.headers()["upload-length"]) });
  });
  page.on("pageerror", (e) => check(false, `script error: ${e.message}`));
  page.on("console", (m) => /Content Security Policy/.test(m.text()) && check(false, m.text()));
  if (slow) {
    const cdp = await ctx.newCDPSession(page);
    await cdp.send("Network.enable");
    await cdp.send("Network.emulateNetworkConditions", SLOW_NETWORK);
    await cdp.send("Emulation.setCPUThrottlingRate", { rate: SLOW_CPU });
  }
  await page.goto(`${site}/admin/media/`, { timeout: 60000 });
  return { page, seen };
}
const statusOf = (page) => page.locator("[data-upload-status]");
const percent = (page) => page.$eval("#upload-progress", (b) => (b.hasAttribute("value") ? b.value : 0));
async function until(what, f, ms = 90000) {
  const end = Date.now() + ms;
  while (!(await f())) {
    if (Date.now() > end) {
      check(false, `timed out: ${what}`);
      return false;
    }
    await new Promise((ok) => setTimeout(ok, 50));
  }
  return true;
}
const send = async (page, file) => {
  await page.setInputFiles("#file", file);
  await page.click("[data-upload-start] button");
};
const says = (page, re, ms = 90000) =>
  until(`the page says ${re}`, async () => re.test((await statusOf(page).textContent()) ?? ""), ms);
const arrived = (page) =>
  page.waitForURL(/\/admin\/media\/\d+\/\?notice=uploaded$/, { timeout: 150000 }).then(
    () => true,
    async () => (check(false, `not uploaded; the page says: ${await statusOf(page).textContent()}`), false),
  );
const noted = async (ctx) => (await ctx.cookies(`${site}/admin/media/`)).find((c) => c.name === NOTE)?.value;
// The picture on the item page: its size, and the colours of its corners.
const picture = (page) =>
  page.evaluate(async () => {
    const i = new Image();
    i.src = document.querySelector("figure img").getAttribute("src");
    await i.decode();
    const c = document.createElement("canvas");
    [c.width, c.height] = [i.naturalWidth, i.naturalHeight];
    const x = c.getContext("2d");
    x.drawImage(i, 0, 0);
    const at = (px, py) =>
      Array.from(x.getImageData(Math.floor(px * c.width), Math.floor(py * c.height), 1, 1).data.slice(0, 3), (v) => (v > 128 ? 1 : 0)).join("");
    return { size: `${c.width}x${c.height}`, corners: [at(0.03, 0.03), at(0.97, 0.03), at(0.03, 0.97), at(0.97, 0.97)].join(" ") };
  });
const UPRIGHT = "100 010 001 111";
// What phone-check.mjs asks of every page, in the states only a running
// upload has.
async function looks(page, name) {
  const axe = await new AxeBuilder({ page }).withTags(TAGS).analyze();
  check(!axe.violations.length, `${name}: axe ${axe.violations.map((v) => `${v.id}: ${v.nodes[0].html.slice(0, 80)}`).join("; ")}`);
  const r = await page.evaluate(() => {
    const boxes = [...document.querySelectorAll("form[data-upload] button, form[data-upload] label:has(input), [data-upload-signin] a")]
      .map((b) => [b.textContent.trim(), b.getBoundingClientRect()])
      .filter(([, r]) => r.width);
    return {
      small: boxes.filter(([, r]) => r.width < 43.5 || r.height < 43.5).map(([t]) => t),
      sideways: document.documentElement.scrollWidth > document.documentElement.clientWidth + 1,
    };
  });
  check(!r.small.length && !r.sideways, `${name}: targets of 44 px, no sideways scroll ${r.small.join(", ")}`);
  await page.locator("form[data-upload]").screenshot({ path: `${out}/upload-${name}.png`, animations: "disabled" }).catch(() => {});
}

// ----- 1. Slow 3G, slow CPU: smaller, upright, cut in the middle ---------------------
{
  const { page, seen } = await open(context, { slow: true });
  await send(page, PHOTO);
  await until("a third is sent", async () => (await percent(page)) >= 33);
  const total = seen.find((r) => r.method === "POST").length;
  check(total < PHOTO.buffer.length / 2, `the photo is sent smaller: ${total} bytes`);
  await looks(page, "running-360-ltr");
  setCut(true);
  await says(page, /connection was lost/);
  const before = seen.length;
  await page.waitForTimeout(1500);
  setCut(false);
  if (await arrived(page)) {
    const later = seen.slice(before);
    const first = later.find((r) => r.method === "PATCH");
    check(first?.offset > 0 && !later.some((r) => r.path === UPLOADS), `after the cut it continues at byte ${first?.offset}`);
    const p = await picture(page);
    check(p.size === "1920x2560" && p.corners === UPRIGHT, `the photo arrives smaller and upright: ${p.size}, ${p.corners}`);
    check((await noted(context)) === undefined, "nothing is kept once it is uploaded");
  }
  await page.close();
}

// ----- 2. A reload in the middle --------------------------------------------------------
{
  const { page, seen } = await open(context, { slow: true });
  await send(page, PHOTO);
  await until("a third is sent", async () => (await percent(page)) >= 33);
  const value = await noted(context);
  check(/^[\w-]+\.[0-9a-f]{64}\.$/.test(value ?? ""), `only a number and a hash are kept: ${value}`);
  const stored = await page.evaluate(() => [...Object.keys(localStorage), ...Object.keys(sessionStorage)]);
  check(!stored.length, `nothing is in the browser's storage ${stored}`);
  await page.reload({ timeout: 60000 });
  await says(page, /isn't finished: \d+% has arrived/);
  await looks(page, "found-360-ltr");
  const before = seen.length;
  await send(page, PHOTO);
  if (await arrived(page)) {
    const later = seen.slice(before);
    const first = later.find((r) => r.method === "PATCH");
    check(first?.offset > 0 && !later.some((r) => r.path === UPLOADS), `after the reload it continues at byte ${first?.offset}`);
    const p = await picture(page);
    check(p.size === "1920x2560" && p.corners === UPRIGHT, `and arrives whole: ${p.size}, ${p.corners}`);
  }
  await page.close();
}

// ----- 3. Pause, continue, cancel, in both directions ----------------------------------------
for (const [lang, dir] of [["en", "ltr"], ["ar", "rtl"]]) {
  const { page, seen } = await open(context, { slow: true });
  await page.goto(`${site}/_engine/lang/?set=${lang}&next=/admin/media/`, { timeout: 60000 });
  await page.goto(`${site}/admin/media/`, { timeout: 60000 });
  check((await page.evaluate(() => document.documentElement.dir || "ltr")) === dir, `${lang}: the page is ${dir}`);
  await send(page, PHOTO);
  await until("something is sent", async () => (await percent(page)) >= 10);
  await page.click("[data-upload-pause]");
  check(await page.locator("[data-upload-continue]").isVisible(), `${lang}: Continue is offered after Pause`);
  check(await page.evaluate(() => document.activeElement?.hasAttribute("data-upload-continue")), `${lang}: the keyboard is on it`);
  await looks(page, `paused-360-${dir}`);
  const at = await percent(page);
  await page.waitForTimeout(3000);
  check((await percent(page)) === at, `${lang}: nothing moves while paused`);
  const before = seen.length;
  await page.click("[data-upload-continue]");
  await until("more is sent", async () => (await percent(page)) > at + 5);
  check(seen[before]?.method === "HEAD", `${lang}: Continue asks the server where it is`);
  const path = seen[before].path;
  const gone = page.waitForResponse((r) => r.request().method() === "DELETE");
  await page.click("[data-upload-cancel]");
  check((await gone).status() === 204, `${lang}: Cancel deletes the upload`);
  const csrf = await page.inputValue("form[data-upload] [name=_csrf]");
  const head = await context.request.head(`${site}${path}`, { headers: { "X-CSRF-Token": csrf, "Tus-Resumable": "1.0.0" } });
  check(head.status() === 404, `${lang}: the server has nothing left`);
  check((await noted(context)) === undefined && !(await page.locator("[data-upload-box]").isVisible()), `${lang}: the page is as before`);
  await page.close();
}
await (await context.newPage()).goto(`${site}/_engine/lang/?set=en&next=/admin/media/`);

// ----- 4. The original, and files that are left alone --------------------------------------------
{
  const { page, seen } = await open(context);
  await page.check("[data-upload-original]");
  await send(page, PHOTO);
  if (await arrived(page)) {
    const p = await picture(page);
    check(seen[0].length === PHOTO.buffer.length, "'Send the original' sends every byte");
    check(p.size === "3000x4000" && p.corners === UPRIGHT, `and the server turns it upright: ${p.size}, ${p.corners}`);
  }
  await page.close();
}
for (const [what, broken] of [
  ["without createImageBitmap", () => delete window.createImageBitmap],
  ["without memory for it", () => (HTMLCanvasElement.prototype.toBlob = (done) => done(null))],
  ["with a canvas of noise", () => (CanvasRenderingContext2D.prototype.getImageData = () => ({ data: [255, 255, 255, 255] }))],
]) {
  const own = await browser.newContext({ ...options, storageState: await context.storageState() });
  await own.addInitScript(broken);
  const { page, seen } = await open(own);
  await send(page, PHOTO);
  await until("an upload starts", () => seen.length > 0);
  check(seen[0]?.length === PHOTO.buffer.length, `a browser ${what} sends the original`);
  await arrived(page);
  await own.close();
}
{
  const { page, seen } = await open(context);
  const file = { name: "Plan.pdf", mimeType: "application/pdf", buffer: pdf(700000) };
  await send(page, file);
  if (await arrived(page)) check(seen[0].length === 700000, "a PDF is sent as it is");
  await page.close();
}

// ----- Several files in one go: each gets the shared details, a refused one is named -----
{
  const { page, seen } = await open(context);
  const plan = (name, n) => ({ name, mimeType: "application/pdf", buffer: pdf(n) });
  const bad = { name: "notes.png", mimeType: "image/png", buffer: Buffer.from("just some text, not a picture") };
  await page.click("form[data-upload] summary");
  await page.fill("#up-keywords", "batch");
  await page.fill("#up-until", "2099-01-31");
  await send(page, [plan("One.pdf", 300000), bad, plan("Two.pdf", 310000)]);
  await says(page, /2 of 3 files are in the library.*notes\.png/s);
  check(seen.filter((r) => r.path === UPLOADS).length === 3, "each file is an upload of its own");
  check((await noted(context)) === undefined, "nothing is kept after the last file");
  await looks(page, "several");
  await page.goto(`${site}/admin/media/?tag=batch&until=2099-01-31`);
  check((await page.locator("tbody th[scope=row]").count()) === 2, "both files got the keyword and the date");
  await page.close();
}
{
  // A reload in the middle: the finished file isn't sent again.
  const { page } = await open(context);
  const plan = (name, n) => ({ name, mimeType: "application/pdf", buffer: pdf(n) });
  const files = [plan("Three.pdf", 320000), plan("Four.pdf", 330000)];
  let finishes = 0;
  await page.route("**/finish/", (r) => (++finishes === 2 ? r.abort() : r.continue()));
  // Chosen from the disk, so that a file's date stays the same.
  const paths = files.map((f) => `${out}/${f.name}`);
  files.forEach((f, i) => writeFileSync(paths[i], f.buffer));
  await send(page, paths);
  await until("the second file is finishing", () => finishes >= 2);
  await page.close();
  check(/^[\w-]+\.[0-9a-f]{64}\.\.[0-9a-f]{10}$/.test((await noted(context)) ?? ""), "one short hash for the finished file");
  const again = await open(context);
  await send(again.page, paths);
  await again.page.waitForURL(/notice=uploaded&n=1$/, { timeout: 90000 }).catch(() => {});
  check(/notice=uploaded&n=1$/.test(again.page.url()), `only the other file is sent: ${again.page.url()}`);
  check(!again.seen.some((r) => r.path === UPLOADS), "and it continues");
  await again.page.close();
}

// ----- 5. Refusals in plain words ---------------------------------------------------------------------
{
  const { page } = await open(context);
  await send(page, { name: "big.pdf", mimeType: "application/pdf", buffer: pdf(10 * 1024 * 1024 + 1) });
  await says(page, /too large\. The limit is .*10.* MB/);
  await send(page, { name: "notes.png", mimeType: "image/png", buffer: Buffer.from("just some text, not a picture") });
  await says(page, /refused this file/);
  check((await noted(context)) === undefined, "a refused file leaves nothing behind");
  check(await page.locator("[data-upload-start] button").isVisible(), "another file can be chosen");

  // The storage floor, at creation; then room again.
  await page.route(`**${UPLOADS}`, (r) => r.fulfill({ status: 507, json: { error: { status: 507, code: "storage" } } }), { times: 1 });
  const file = { name: "Plan.pdf", mimeType: "application/pdf", buffer: pdf(300000) };
  await send(page, file);
  await says(page, /no room/);
  await page.click("[data-upload-continue]");
  check(await arrived(page), "after a full disk, Continue uploads the file");
  await page.close();
}
{
  const { page, seen } = await open(context, { slow: true });
  const file = { name: "Plan.pdf", mimeType: "application/pdf", buffer: pdf(900000) };
  // Gone on the server (as after 24 hours).
  await send(page, file);
  await until("something is sent", async () => (await percent(page)) >= 20);
  await page.click("[data-upload-pause]");
  const csrf = await page.inputValue("form[data-upload] [name=_csrf]");
  const headers = { "X-CSRF-Token": csrf, "Tus-Resumable": "1.0.0" };
  await context.request.delete(`${site}${seen.find((r) => r.method === "PATCH").path}`, { headers });
  await page.click("[data-upload-continue]");
  await says(page, /sent is gone/);
  await page.click("[data-upload-continue]");
  await until("it is sent again", async () => (await percent(page)) >= 20);
  // Signed out meanwhile.
  const cookies = await context.cookies();
  await context.clearCookies({ name: /session/ });
  await says(page, /session has ended/);
  check(await page.locator("[data-upload-signin] a").isVisible(), "a link leads to signing in");
  check((await noted(context)) !== undefined, "the upload can continue after signing in again");
  await looks(page, "signed-out-360-ltr");
  await context.addCookies(cookies);
  await page.reload({ timeout: 60000 });
  await says(page, /isn't finished/);

  // ----- 6. Signing out, from another page, clears the note ------------------------------------------------
  await page.goto(`${site}/admin/`, { timeout: 60000 });
  const storageState = await context.storageState();
  // Chromium slows every tab down while a throttled one is open.
  await page.close();
  const signedOut = await browser.newContext({ ...options, storageState, javaScriptEnabled: false });
  const other = await signedOut.newPage();

  // ----- 7. JavaScript off: the form in one request (before signing out) -------------------------------------
  await other.goto(`${site}/admin/media/`);
  check(!(await other.locator("[data-upload-script], [data-upload-box]").first().isVisible()), "without JavaScript the script's controls are hidden");
  await other.setInputFiles("#file", { ...PHOTO, name: "plain.jpg" });
  await other.fill("#alt", "Sent without a script");
  // A debug build takes long to resize 12 megapixels, inside the request.
  await other.click("[data-upload-start] button", { noWaitAfter: true });
  await other.waitForURL(/\/admin\/media\/\d+\//, { timeout: 150000 }).catch(() => {});
  check(/\/admin\/media\/\d+\/\?notice=uploaded$/.test(other.url()), `without JavaScript the form uploads: ${new URL(other.url()).pathname}`);
  check((await other.inputValue("#alt")) === "Sent without a script", "with its description");

  check((await noted(signedOut)) !== undefined, "before signing out the note is there");
  await other.goto(`${site}/admin/`);
  await other.click('form[action="/account/logout/"] button');
  check((await noted(signedOut)) === undefined, "signing out clears it");
  await signedOut.close();
}

console.log(`upload-e2e: ${failed} problems`);
await browser.close();
relay.close();
for (const s of sockets) s.destroy();
process.exit(failed ? 1 : 0);
