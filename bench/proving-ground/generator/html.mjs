// Just enough HTML reading for the engine's own pages: links, the files a
// page loads, and the fields of one form as a browser would send them.
const ENT = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };
export const unescape = (s) =>
  s.replace(/&(?:#x([0-9a-f]+)|#(\d+)|(\w+));/gi, (m, h, d, n) =>
    h ? String.fromCodePoint(parseInt(h, 16)) : d ? String.fromCodePoint(+d) : ENT[n] ?? m);

export function attrs(tag) {
  const out = {};
  const body = tag.replace(/^<\w+/, "").replace(/\/?>$/, "");
  for (const m of body.matchAll(/([^\s=\/"']+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"']+)))?/g))
    out[m[1].toLowerCase()] = unescape(m[2] ?? m[3] ?? m[4] ?? "");
  return out;
}

const tags = (html, name) =>
  [...html.matchAll(new RegExp(`<${name}\\b(?:"[^"]*"|'[^']*'|[^>"'])*>`, "gi"))].map((m) => attrs(m[0]));

export const links = (html) => tags(html, "a").map((a) => a.href).filter(Boolean);

// Stylesheets, scripts and pictures: what a browser fetches with the page.
export const assets = (html) => [
  ...tags(html, "link").filter((l) => /\bstylesheet\b/.test(l.rel ?? "")).map((l) => l.href),
  ...tags(html, "script").map((s) => s.src),
  ...tags(html, "img").filter((i) => i.loading !== "lazy").map((i) => i.src),
].filter(Boolean);

// The fields of the first form whose opening tag passes `want` (its
// attributes) as [name, value] pairs, or null without such a form. Buttons
// are left out: the caller names the one it presses.
export function form(html, want) {
  for (const m of html.matchAll(/<form\b(?:"[^"]*"|'[^']*'|[^>"'])*>/gi)) {
    const a = attrs(m[0]);
    if (!want(a)) continue;
    const from = m.index + m[0].length;
    const end = html.indexOf("</form>", from);
    const inner = html.slice(from, end < 0 ? undefined : end);
    const fields = [];
    const re = /<(input|textarea|select)\b(?:"[^"]*"|'[^']*'|[^>"'])*>/gi;
    for (const f of inner.matchAll(re)) {
      const x = attrs(f[0]);
      if (!x.name || "disabled" in x) continue;
      const rest = inner.slice(f.index + f[0].length);
      const kind = f[1].toLowerCase();
      if (kind === "textarea") {
        fields.push([x.name, unescape(rest.slice(0, rest.indexOf("</textarea>"))).replace(/^\r?\n/, "")]);
      } else if (kind === "select") {
        const options = tags(rest.slice(0, rest.indexOf("</select>")), "option");
        const chosen = options.filter((o) => "selected" in o);
        const send = "multiple" in x ? chosen : [chosen[0] ?? options[0]].filter(Boolean);
        for (const o of send) fields.push([x.name, o.value ?? ""]);
      } else if (["checkbox", "radio"].includes(x.type)) {
        if ("checked" in x) fields.push([x.name, x.value ?? "on"]);
      } else if (!["submit", "button", "image", "reset", "file"].includes(x.type)) {
        fields.push([x.name, x.value ?? ""]);
      }
    }
    return { action: a.action ?? "", fields };
  }
  return null;
}

export const field = (f, name) => f.fields.find(([n]) => n === name)?.[1];
export function set(f, name, value) {
  const at = f.fields.find(([n]) => n === name);
  if (at) at[1] = value;
  else f.fields.push([name, value]);
}
