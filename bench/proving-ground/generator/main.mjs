// The load generator. It knows nothing of run shapes: run.py sends it a
// configuration (first line of stdin) and then orders, one JSON value per
// line, and it answers with one line of figures per interval.
//
//   {"set": {"blog/readers": 40}}   have this many visitors
//   {"probe": {...}}                one timed look at a sleeping site
//   {"check": true}                 is every site (and Mailpit) reachable?
//   {"stop": true}                  leave; so does the end of stdin, so a
//                                   killed run.py never leaves load behind
import readline from "node:readline";
import tls from "node:tls";
import { Budget } from "./budget.mjs";
import { SCENARIOS, probe } from "./scenarios.mjs";
import { Stats } from "./stats.mjs";
import { GaveUp, Person } from "./person.mjs";

const say = (o) => process.stdout.write(JSON.stringify(o) + "\n");
const stats = new Stats();
const crowd = new Map(); // "site/scenario" -> visitors
let cfg, sites, ca, stopping = false;

class Visitor {
  constructor(key, index) {
    Object.assign(this, { key, index, gone: false, waiting: false });
    const [name, scenario] = key.split("/");
    this.site = sites.get(name);
    this.stats = stats;
    this.cfg = cfg;
    this.run(SCENARIOS[scenario]);
  }
  get left() {
    return this.gone || stopping;
  }
  // Wait, but leave at once when told to.
  sleep(ms) {
    return new Promise((r) => {
      this.wake = () => { clearTimeout(t); r(); };
      const t = setTimeout(r, ms);
    });
  }
  think() {
    const [a, b] = cfg.think;
    return this.sleep((a + Math.random() * (b - a)) * 1000);
  }
  // A browser with nothing in it.
  person() {
    this.who?.close();
    return (this.who = new Person(this.site, this.key, stats, {
      timeout: cfg.timeout_ms, ca, stopping: () => this.left,
    }));
  }
  async run(scenario) {
    // Spread arrivals over one think time, so they do not come as a wave.
    await this.sleep(Math.random() * cfg.think[1] * 1000);
    while (!this.left) {
      try {
        await scenario(this);
      } catch (e) {
        if (!(e instanceof GaveUp)) {
          stats.error(this.key, `generator: ${e.message}`);
          console.error(e);
        }
        // Never hammer a site that refuses or fails.
        await this.sleep(1000 + Math.random() * 1000);
      }
    }
    this.who?.close();
  }
  leave() {
    this.gone = true;
    this.wake?.();
    this.who?.close();
  }
}

function set(counts) {
  for (const [key, n] of Object.entries(counts)) {
    const have = crowd.get(key) ?? [];
    while (have.length > n) have.pop().leave();
    while (have.length < n) have.push(new Visitor(key, have.length));
    crowd.set(key, have);
  }
}

function report() {
  const visitors = {}, waiting = {};
  for (const [key, all] of crowd) {
    visitors[key] = all.length;
    const w = all.filter((v) => v.waiting).length;
    if (w) waiting[key] = w;
  }
  const used = {};
  for (const [name, s] of sites) {
    const u = s.budget.spent();
    if (u.length) used[name] = u;
  }
  say({ interval: cfg.interval_ms, visitors, waiting, used, keys: stats.flush() });
}

// One uncounted look at each target: null, or what is wrong with it.
async function check() {
  const look = async (site, path) => {
    const p = new Person(site, "check", stats, { timeout: 60000, ca });
    try {
      const { res, done } = await p.send("GET", path);
      for await (const _ of res);
      done();
      // Refused by a limit is reachable.
      return res.statusCode < 400 || res.statusCode === 429 ? null : `status ${res.statusCode}`;
    } catch (e) {
      return e.code ?? e.message;
    } finally {
      p.close();
    }
  };
  const out = {};
  for (const s of sites.values()) out[s.name] = await look(s, s.paths[0]);
  if (cfg.mailpit) out.mailpit = await look({ ...cfg.mailpit, base: new URL(cfg.mailpit.base) }, "/api/v1/info");
  return out;
}

function leave() {
  if (stopping) return;
  stopping = true;
  if (!cfg) process.exit(0);
  for (const all of crowd.values()) all.forEach((v) => v.leave());
  report();
  process.stdout.write("", () => process.exit(0));
}

readline.createInterface({ input: process.stdin })
  .on("line", (line) => {
    const m = JSON.parse(line);
    if (!cfg) {
      cfg = m;
      ca = cfg.ca ? [...tls.rootCertificates, cfg.ca] : undefined;
      sites = new Map(cfg.sites.map((s) => [s.name, { ...s, base: new URL(s.base), budget: new Budget(s.budget, s.used) }]));
      setInterval(report, cfg.interval_ms);
      say({ ready: true });
    } else if (m.set) set(m.set);
    else if (m.probe) {
      const s = sites.get(m.probe.site);
      probe(s, m.probe, stats, ca).then((r) => say({ probe: { site: s.name, ...r } }));
    } else if (m.check) check().then((r) => say({ check: r }));
    else if (m.stop) leave();
  })
  .on("close", leave);
process.on("SIGTERM", leave);
