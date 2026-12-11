// Counts and latency histograms per "site/scenario", flushed as one JSON
// line per interval. Buckets grow by 2%, so a percentile read from them is
// within 1% of the real one, and histograms of several containers add up
// (percentiles do not). pglib.py reads the same buckets.
export const FLOOR_MS = 0.01;
export const GROWTH = 1.02;
const LN = Math.log(GROWTH);

export const bucket = (ms) =>
  ms <= FLOOR_MS ? 0 : Math.ceil(Math.log(ms / FLOOR_MS) / LN);

const fresh = () => ({ requests: 0, errors: 0, limited_429: 0, bytes: 0, causes: {}, counts: {}, hist: {}, times: {} });

export class Stats {
  constructor() {
    this.keys = new Map();
  }
  at(key) {
    let s = this.keys.get(key);
    if (!s) this.keys.set(key, (s = fresh()));
    return s;
  }
  // An answered request. A 429 is the site's limit at work: counted on its
  // own, and left out of the latencies (a refusal is quick and would
  // flatter them).
  answer(key, ms, bytes, limited) {
    const s = this.at(key);
    s.requests++;
    s.bytes += bytes;
    if (limited) s.limited_429++;
    else {
      const b = bucket(ms);
      s.hist[b] = (s.hist[b] ?? 0) + 1;
    }
  }
  // `unanswered`: the request got no answer, so it was not counted yet.
  error(key, cause, unanswered = false) {
    const s = this.at(key);
    if (unanswered) s.requests++;
    s.errors++;
    s.causes[cause] = (s.causes[cause] ?? 0) + 1;
  }
  // Things that happened (sign-ins, sent forms, live events).
  count(key, what, n = 1) {
    const c = this.at(key).counts;
    c[what] = (c[what] ?? 0) + n;
  }
  // A duration that is not a request (a mail's arrival, a publish).
  time(key, what, ms) {
    const t = (this.at(key).times[what] ??= {});
    const b = bucket(ms);
    t[b] = (t[b] ?? 0) + 1;
  }
  flush() {
    const out = Object.fromEntries(this.keys);
    this.keys = new Map();
    return out;
  }
}
