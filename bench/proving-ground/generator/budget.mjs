// How often this container may do the things the engine limits per network
// (README.md, "Limits per network"). run.py gives each container its share.
export class Budget {
  // `max`: { kind: [times, window in seconds] }; `used`: { kind: [ms since
  // the epoch, ...] }, what earlier runs on this machine already spent.
  constructor(max, used = {}) {
    this.max = max;
    this.used = Object.fromEntries(Object.keys(max).map((k) => [k, [...(used[k] ?? [])]]));
    this.fresh = [];
  }
  // Take one of each kind, or none of them.
  take(...kinds) {
    const now = Date.now();
    for (const k of kinds) {
      const [times, window] = this.max[k];
      this.used[k] = this.used[k].filter((t) => t > now - window * 1000);
      if (times !== null && this.used[k].length >= times) return false;
    }
    for (const k of kinds) {
      this.used[k].push(now);
      this.fresh.push([k, now]);
    }
    return true;
  }
  spent() {
    return this.fresh.splice(0);
  }
}
