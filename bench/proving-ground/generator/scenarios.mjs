// What each kind of visitor does. A scenario function plays one visit and
// is called again until the visitor leaves. Routes and fields are the
// engine's own: crates/engine-auth/src/{web,email_web}.rs (sign-up, emailed
// code), crates/engine-forms/src/web.rs (forms), crates/engine-realtime
// (live), crates/engine-admin/src/content.rs (editing).
import { field, form, links, set } from "./html.mjs";
import { Person } from "./person.mjs";

const pick = (a) => a[Math.floor(Math.random() * a.length)];
const between = (a, b) => a + Math.floor(Math.random() * (b - a + 1));
const ENGINE_PATHS = /^\/(admin|account|_engine|api|media)(\/|$)/;
let serial = 0;

// Wait until the machine's share of a per-network limit has room. The
// visitor counts as waiting, not as load.
async function allowed(v, ...kinds) {
  while (!v.left && !v.site.budget.take(...kinds)) {
    v.waiting = true;
    await v.sleep(2000);
  }
  v.waiting = false;
  return !v.left;
}

// Reads a few pages by following links, and searches now and then.
async function readers(v) {
  const p = v.person();
  let at = pick(v.site.paths);
  for (let n = between(3, 8); n > 0 && !v.left; n--) {
    const r = await p.page(at);
    await v.think();
    if (v.site.search && Math.random() < 0.2) {
      await p.page(`${v.site.search.path}?q=${encodeURIComponent(pick(v.site.search.words))}`);
      v.stats.count(v.key, "searches");
      await v.think();
    }
    const next = links(r.body).map((l) => p.own(l, r.path))
      .filter((l) => l && !ENGINE_PATHS.test(l) && !/\.\w+$/.test(l.split("?")[0]));
    at = next.length ? pick(next) : pick(v.site.paths);
  }
}

// The sign-in code mailed to `to`, from Mailpit. Called once before asking
// for a mail, with `since` null, to learn which messages are older: an
// editor's address still has those of earlier runs.
async function code(v, p, to, since) {
  const mail = v.cfg.mailpit;
  const box = new Person({ base: new URL(mail.base), connect: mail.connect }, v.key, v.stats,
    { timeout: v.cfg.timeout_ms, ca: p.opts.ca });
  const get = async (path) => {
    const { res, done } = await box.send("GET", path);
    let s = "";
    for await (const c of res) s += c;
    done();
    if (res.statusCode !== 200) throw new Error(`Mailpit answered ${res.statusCode}`);
    return JSON.parse(s);
  };
  const find = async () => (await get(`/api/v1/search?query=${encodeURIComponent(`to:"${to}"`)}`)).messages;
  try {
    if (since === null) {
      v.codes = new Set((await find()).map((m) => m.ID));
      return null;
    }
    while (!v.left && Date.now() - since < v.cfg.mail_wait_ms) {
      for (const m of await find()) {
        if (v.codes.has(m.ID)) continue;
        const { Text } = await get(`/api/v1/message/${m.ID}`);
        v.codes.add(m.ID);
        const six = /^\s*(\d{6})\s*$/m.exec(Text);
        if (six && Text.includes("/account/email/link/")) {
          v.stats.time(v.key, "mail", Date.now() - since);
          return six[1];
        }
      }
      await v.sleep(250);
    }
  } finally {
    box.close();
  }
  return null;
}

// Signs in with an emailed code, as the sign-in page offers it.
async function signIn(v, p, email, next) {
  const page = await p.page(`/account/login/?next=${encodeURIComponent(next)}`);
  const f = form(page.body, (a) => a.action === "/account/email/");
  if (!f) p.fail("no emailed sign-in on the sign-in page");
  set(f, "email", email);
  await code(v, p, email, null);
  const since = Date.now();
  const sent = await p.ask("POST", "/account/email/", { form: f.fields, ok: [303] });
  const typed = await p.page(sent.location);
  const six = await code(v, p, email, since);
  if (v.left) return false;
  if (!six) {
    // Over the limit the engine answers as usual and sends nothing, so a
    // missing mail is not an error of the site's: counted on its own.
    v.stats.count(v.key, "no_mail");
    return false;
  }
  const c = form(typed.body, (a) => a.action === "/account/email/code/");
  if (!c) p.fail("no field for the code");
  set(c, "code", six);
  // 303: signed in. The passkey suggestion that follows may be skipped.
  const r = await p.ask("POST", "/account/email/code/", { form: c.fields, ok: [303] });
  await p.page(r.location);
  v.stats.count(v.key, "sign_ins");
  return true;
}

// Signs up once, signs in by emailed code, uses the signed-in pages, signs
// out and comes back later.
async function members(v) {
  // A failed page does not sign anyone out: the same browser goes on.
  const p = v.session ?? v.person();
  if (v.session) {
    // Signed in from before.
  } else if (!v.email) {
    if (!(await allowed(v, "sign_ups", "sign_ins"))) return;
    const email = `pg-${v.cfg.run}-${v.cfg.container}-${++serial}@members.test`;
    const page = await p.page("/account/register/");
    const f = form(page.body, (a) => a.action === "/account/register/");
    if (!f) p.fail("no sign-up form");
    set(f, "name", `Member ${serial}`);
    set(f, "email", email);
    set(f, "method", "passkey");
    await v.think();
    // 200: "check your email"; 303: a site that confirms no addresses.
    await p.ask("POST", "/account/register/", { form: f.fields, ok: [200, 303] });
    v.email = email;
    v.stats.count(v.key, "sign_ups");
  } else if (!(await allowed(v, "sign_ins"))) return;
  if (!v.session && !(await signIn(v, p, v.email, v.site.members.paths[0]))) return;
  v.session = p;
  for (let n = between(20, 60); n > 0 && !v.left; n--) {
    await v.think();
    const at = pick(v.site.members.paths);
    const r = await p.page(at);
    // Sent back to the sign-in page: the session ended.
    if (r.path.startsWith("/account/login/")) {
      v.session = null;
      return v.stats.count(v.key, "sessions_ended");
    }
  }
  if (v.left) return;
  const profile = await p.page("/account/profile/");
  const out = form(profile.body, (a) => a.action === "/account/logout/");
  if (!out) p.fail("no sign-out button");
  v.session = null;
  await p.ask("POST", "/account/logout/", { form: out.fields, ok: [303] });
  v.stats.count(v.key, "sign_outs");
}

// Opens the form's page, fills it in at a person's speed and sends it.
async function senders(v) {
  if (!(await allowed(v, "forms"))) return;
  const want = v.site.form;
  const p = v.person();
  const page = await p.page(want.page);
  const f = form(page.body, (a) => /^\/_engine\/forms\//.test(a.action ?? ""));
  if (!f) p.fail("no form on the page");
  const id = `${v.cfg.run}-${v.cfg.container}-${++serial}`;
  for (const [k, t] of Object.entries(want.fields))
    set(f, k, String(t).replaceAll("{id}", id));
  // The spam guard takes anything faster for a robot.
  await v.sleep(want.min_seconds * 1000 + 250);
  await v.think();
  if (v.left) return;
  const r = await p.ask("POST", f.action, { form: f.fields, ok: [303] });
  if (r.location) await p.page(r.location);
  v.stats.count(v.key, "sent");
}

// Opens a page and follows its event stream, as the live region's script
// does. The latency is the time until the stream is open.
async function live(v) {
  const p = v.person();
  await p.page(v.site.live.page);
  const path = `/_engine/live?tags=${encodeURIComponent(v.site.live.tags.join(","))}`;
  let s;
  try {
    s = await p.send("GET", path, { headers: { accept: "text/event-stream" } });
  } catch (e) {
    if (!v.left) v.stats.error(v.key, e.code ?? e.name, true);
    return v.sleep(1000);
  }
  s.done();
  v.stats.answer(v.key, performance.now() - s.start, 0, s.res.statusCode === 429);
  if (s.res.statusCode !== 200) {
    s.res.resume();
    if (s.res.statusCode !== 429) v.stats.error(v.key, `status ${s.res.statusCode}`);
    // `Retry-After` of a full or stopping server.
    return v.sleep((+s.res.headers["retry-after"] || 5) * 1000);
  }
  v.stats.count(v.key, "streams");
  let rest = "";
  let bye = false;
  try {
    for await (const c of s.res) {
      rest += c;
      const parts = rest.split("\n\n");
      rest = parts.pop();
      for (const e of parts) {
        if (/^event: ?bye/m.test(e)) bye = true;
        else if (/^data:/m.test(e)) v.stats.count(v.key, "events");
      }
    }
  } catch {
    // Cut off: counted below.
  }
  if (!v.left) {
    v.stats.count(v.key, bye ? "streams_ended" : "streams_cut");
    await v.sleep(1000 + Math.random() * 2000);
  }
}

// Signs in by emailed code (which the engine allows an editor who has no
// passkey yet), then edits published items with "Save and publish" (a plain
// save only stages a draft over the live page) and waits until the public
// page shows the edit.
async function editors(v) {
  const p = v.session ?? v.person();
  const email = v.site.editors.accounts[v.index];
  const list = `/admin/content/${v.site.editors.type}/`;
  if (!v.session) {
    if (!(await allowed(v, "editor_sign_ins"))) return;
    if (!(await signIn(v, p, email, list))) return;
    v.session = p;
  }
  while (!v.left) {
    const at0 = await p.page(`${list}?status=published`);
    if (at0.path.startsWith("/account/login/")) {
      v.session = null;
      return v.stats.count(v.key, "sessions_ended");
    }
    const items = links(at0.body).map((l) => p.own(l, list))
      .filter((l) => l?.startsWith(list) && /^\d+\/$/.test(l.slice(list.length)));
    if (!items.length) p.fail("no item an editor can open");
    const at = pick(items);
    const page = await p.page(at);
    const f = form(page.body, (a) => a.method === "post" && a.action === at);
    if (!f) p.fail("no edit form");
    const name = v.site.editors.field;
    const at36 = Date.now();
    const mark = `pg${v.cfg.container}x${at36.toString(36)}`;
    const old = (field(f, name) ?? "").replace(/ \(pg\w+\)$/, "");
    set(f, name, `${old} (${mark})`);
    set(f, "_action", "save_publish");
    await v.think();
    if (v.left) return;
    const start = performance.now();
    const r = await p.ask("POST", at, { form: f.fields, ok: [303, 409] });
    if (r.status === 409) {
      // Someone else saved it first: the engine's conflict screen.
      v.stats.count(v.key, "conflicts");
      continue;
    }
    if (r.location?.startsWith("/account/recheck/")) {
      // Publishing needs a sign-in of the last hours (4 by default), which a
      // long soak outlives; nothing was saved. Sign in again.
      v.session = null;
      return v.stats.count(v.key, "sessions_ended");
    }
    v.stats.count(v.key, "edits");
    const shown = links(page.body).map((l) => p.own(l, at)).find((l) => l?.startsWith(v.site.editors.public));
    while (shown && !v.left) {
      // Another editor's later edit may already have replaced this one.
      const marks = [...(await p.ask("GET", shown)).body.matchAll(/\(pg\d+x([a-z0-9]+)\)/g)];
      if (marks.some((m) => parseInt(m[1], 36) >= at36)) {
        v.stats.count(v.key, "published");
        v.stats.time(v.key, "publish", performance.now() - start);
        break;
      }
      if (performance.now() - start > 30000) p.fail("edit not published within 30 s");
      await v.sleep(100);
    }
    await v.think();
  }
}

export const SCENARIOS = { readers, members, senders, live, editors };

// Wake-from-sleep: the published page, then the first page that needs the
// sleeping parts, then the same page awake, each on a new connection.
export async function probe(site, { published, page, warm }, stats, ca) {
  const key = `${site.name}/wake`;
  const ask = async (path) => {
    const p = new Person(site, key, stats, { timeout: 60000, ca, stopping: () => false });
    const start = performance.now();
    try {
      await p.ask("GET", path, { keepBody: false });
      return performance.now() - start;
    } catch {
      return null;
    } finally {
      p.close();
    }
  };
  const out = { published_ms: await ask(published), first_ms: await ask(page), warm_ms: [] };
  for (let i = 0; i < warm; i++) out.warm_ms.push(await ask(page));
  return out;
}
