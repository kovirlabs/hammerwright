/* The control room's live readings: when the real-time feed says there are
   new ones (one event a second), fetch them and swap the text, meters,
   lights and graph lines in place. Forms are never touched, so a lever
   being filled in is not lost. Without the feed (switched off, compiled
   out, or a page with scripts off) the page is read on reload. */
const note = document.querySelector("[data-control-live]");
if (note) {
  let busy = false;
  const apply = (v) => {
    for (const el of document.querySelectorAll("[data-r]")) {
      const t = v.r[el.dataset.r];
      if (t !== undefined && el.textContent !== t) el.textContent = t;
    }
    for (const el of document.querySelectorAll("meter[data-m]")) {
      const x = v.m[el.dataset.m];
      if (x !== undefined) el.value = x;
    }
    for (const el of document.querySelectorAll("[data-l]")) {
      const s = v.l[el.dataset.l];
      if (s) el.dataset.state = s;
    }
    for (const el of document.querySelectorAll("polyline[data-g]")) {
      const p = v.g[el.dataset.g];
      if (p !== undefined) el.setAttribute("points", p);
    }
  };
  const refresh = async () => {
    if (busy) return;
    busy = true;
    try {
      const r = await fetch(note.dataset.controlReadings, { credentials: "same-origin", cache: "no-store" });
      if (r.status === 401) location.reload();
      else if (r.ok) apply(await r.json());
    } catch {
      // Offline for a moment: the next event tries again.
    } finally {
      busy = false;
    }
  };
  const status = document.createElement("span");
  note.append(" ", status);
  const es = new EventSource(note.dataset.controlLive);
  es.addEventListener("live", refresh);
  es.addEventListener("reset", refresh);
  es.addEventListener("bye", () => es.close());
  es.onopen = () => { status.textContent = "Live: the readings update every second."; };
  es.onerror = () => { status.textContent = "Live updates are off; reload for new readings."; };
}
