// One person at a browser: their own connections, cookies and cache.
import http from "node:http";
import https from "node:https";
import net from "node:net";
import zlib from "node:zlib";
import { assets } from "./html.mjs";

const MAX_BODY = 8 * 1024 * 1024;
const UNZIP = { gzip: zlib.gunzipSync, br: zlib.brotliDecompressSync };

// Raised to leave a scripted flow whose failure is already counted.
export class GaveUp extends Error {}

export class Person {
  // `site`: { base: URL, connect: address to dial }, `key`: where figures go.
  constructor(site, key, stats, opts) {
    Object.assign(this, { site, key, stats, opts });
    const secure = site.base.protocol === "https:";
    this.mod = secure ? https : http;
    // Six connections per host, as browsers have over HTTP/1.1.
    this.agent = new this.mod.Agent({
      keepAlive: true, maxSockets: 6,
      // The name on the certificate, not the address dialled.
      ...(secure && { ca: opts.ca, ...(!net.isIP(site.base.hostname) && { servername: site.base.hostname }) }),
    });
    this.cookies = new Map();
    this.seen = new Set();
    this.live = new Set();
  }

  close() {
    for (const r of this.live) r.destroy();
    this.agent.destroy();
  }

  // The path of a link on this site, or null for one leading elsewhere: a
  // person never leaves the targets they were given.
  own(href, from = "/") {
    try {
      const u = new URL(href, new URL(from, this.site.base));
      return u.origin === this.site.base.origin ? u.pathname + u.search : null;
    } catch {
      return null;
    }
  }

  // Send one request; resolves with the response stream and its start time.
  send(method, path, { body, headers, timeout } = {}) {
    const { base, connect } = this.site;
    const h = { host: base.host, "user-agent": "hammerwright-loadgen", ...headers };
    if (this.cookies.size) h.cookie = [...this.cookies].map(([k, v]) => `${k}=${v}`).join("; ");
    if (body != null) {
      h["content-type"] = "application/x-www-form-urlencoded";
      h["content-length"] = Buffer.byteLength(body);
      h.origin = base.origin;
    }
    const start = performance.now();
    return new Promise((resolve, reject) => {
      const req = this.mod.request({
        method, path, headers: h, agent: this.agent, host: connect,
        port: base.port || (base.protocol === "https:" ? 443 : 80),
      });
      this.live.add(req);
      req.on("close", () => this.live.delete(req));
      const t = setTimeout(() => req.destroy(Object.assign(new Error(), { code: "timeout" })),
        timeout ?? this.opts.timeout);
      req.on("response", (res) => {
        for (const c of res.headers["set-cookie"] ?? []) this.keep(c);
        resolve({ res, start, done: () => clearTimeout(t) });
      });
      req.on("error", (e) => {
        clearTimeout(t);
        // The server closed an idle connection just as it was used again:
        // a browser quietly sends a GET once more, and so does this.
        if (req.reusedSocket && e.code === "ECONNRESET" && method === "GET")
          this.send(method, path, { headers, timeout }).then(resolve, reject);
        else reject(e);
      });
      req.end(body ?? undefined);
    });
  }

  keep(line) {
    const [pair, ...rest] = line.split(";");
    const i = pair.indexOf("=");
    const [name, value] = [pair.slice(0, i).trim(), pair.slice(i + 1).trim()];
    if (!value || rest.some((a) => /^\s*max-age=0\s*$/i.test(a))) this.cookies.delete(name);
    else this.cookies.set(name, value);
  }

  // One measured request. Statuses in `ok` are expected, 429 is counted as
  // limited, and anything else is an error; both of those end the flow.
  async ask(method, path, { form, ok = [200], keepBody = true, headers = {}, timeout } = {}) {
    const body = form && new URLSearchParams(form).toString();
    let status, text = "", location;
    try {
      const { res, start, done } = await this.send(method, path, {
        body, timeout, headers: { accept: "*/*", "accept-encoding": "br, gzip", ...headers },
      });
      const parts = [];
      let bytes = 0;
      for await (const c of res) {
        bytes += c.length;
        if (keepBody && bytes <= MAX_BODY) parts.push(c);
      }
      done();
      if (!res.complete) throw Object.assign(new Error(), { code: "cut short" });
      status = res.statusCode;
      this.stats.answer(this.key, performance.now() - start, bytes, status === 429);
      location = res.headers.location;
      if (keepBody) {
        const raw = Buffer.concat(parts);
        const un = UNZIP[res.headers["content-encoding"]];
        text = (un && raw.length ? un(raw) : raw).toString();
      }
    } catch (e) {
      if (this.opts.stopping()) throw new GaveUp();
      this.stats.error(this.key, e.code ?? e.name, true);
      throw new GaveUp();
    }
    if (status === 429) throw new GaveUp();
    if (!ok.includes(status)) this.fail(`status ${status}`);
    return { status, body: text, location: location && this.own(location, path) };
  }

  fail(cause) {
    this.stats.error(this.key, cause);
    throw new GaveUp();
  }

  // Open a page, and the files it loads that this person has not got yet.
  async page(path, opts) {
    let r = await this.ask("GET", path, { ok: [200, 301, 302, 303, 307, 308], ...opts });
    for (let hops = 0; r.status !== 200; hops++) {
      if (!r.location || hops > 5) this.fail("redirect leads nowhere");
      path = r.location;
      r = await this.ask("GET", path, { ok: [200, 301, 302, 303, 307, 308], ...opts });
    }
    const files = assets(r.body).map((a) => this.own(a, path)).filter((p) => p && !this.seen.has(p));
    const wanted = [...new Set(files)];
    wanted.forEach((p) => this.seen.add(p));
    // A file that fails is counted by `ask`; the page is still there.
    await Promise.all(wanted.map((p) => this.ask("GET", p, { keepBody: false }).catch(() => {})));
    return { ...r, path };
  }
}
