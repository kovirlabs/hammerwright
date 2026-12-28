/* Uploads that continue (docs, "Media"): enhances the upload form of the
   media page. Large photos are made smaller on the device, then the file goes
   in parts to /admin/api/media/uploads/ (tus 1.0 and a finish/ of our own)
   and continues after a lost connection, a pause or a reload. Without this
   script the form sends the file in one request. The server checks
   everything again; nothing here is a security check.

   Several files go one after the other, each with what the form's other
   fields say. One the server refuses doesn't hold up the rest.

   Kept in the browser: one cookie with the upload's number and a hash of the
   bytes being sent (`id.hash.flag`), so the same file chosen again after a
   reload continues; with several files also a short hash for each that is
   done (`.a-b-c`), so choosing them all again doesn't send those twice. No
   name, no contents, no token. Signing out clears it. */
const form = document.querySelector("form[data-upload]");
if (form) {
  const $ = (name) => form.querySelector(`[data-upload-${name}]`);
  const [box, detail, status, original] = [$("box"), $("detail"), $("status"), $("original")];
  const [pause, resume, cancel] = [$("pause"), $("continue"), $("cancel")];
  const bar = box.querySelector("progress");
  const input = form.elements.file;
  const cfg = form.dataset;
  const lang = document.documentElement.lang || "en";

  // ----- What the person sees ---------------------------------------------
  const size = (n) => {
    const mb = n >= 1e6;
    const f = { style: "unit", unit: mb ? "megabyte" : "kilobyte", maximumFractionDigits: mb ? 1 : 0 };
    return new Intl.NumberFormat(lang, f).format(n / (mb ? 1e6 : 1e3));
  };
  const text = (key, values = {}) =>
    status.getAttribute(`data-m-${key}`).replace(/\{(\w+)\}/g, (all, k) => values[k] ?? all);
  const say = (key, values) => {
    const t = text(key, values);
    if (status.textContent !== t) status.textContent = t;
  };
  // `state`: choose (no upload), prepare (only Cancel), run, finish (can't be stopped), stopped
  // (Continue and Cancel), found (only Cancel: the file must be chosen).
  const show = (state) => {
    const had = box.contains(document.activeElement) || $("start").contains(document.activeElement);
    const busy = state !== "choose" && state !== "found";
    $("start").hidden = busy;
    input.disabled = original.disabled = busy;
    box.hidden = state === "choose";
    pause.hidden = !busy || state === "stopped";
    resume.hidden = state !== "stopped";
    pause.disabled = state !== "run";
    cancel.disabled = state === "finish";
    $("signin").hidden = true;
    // Never leave the keyboard on a button that is gone.
    const to = { prepare: cancel, run: pause, stopped: resume, finish: status }[state] ?? input;
    if (had) to.focus();
  };
  const percent = (n, of) => (of ? Math.floor((n / of) * 100) : 0);
  let quarter = 0;
  const progress = (n, of) => {
    const p = percent(n, of);
    bar.value = p;
    detail.textContent = text("detail", { percent: p, sent: size(n), total: size(of) });
    // Read out at every quarter only: the line above changes all the time.
    const q = Math.floor(p / 25);
    if (q !== quarter) {
      quarter = q;
      if (q > 0 && q < 4) say("sending-percent", { percent: q * 25 });
    }
  };

  // ----- The note that survives a reload ----------------------------------
  // Files of this go that are in the library.
  let marks = [];
  const note = {
    read() {
      const all = document.cookie.split("; ").find((c) => c.startsWith(`${cfg.note}=`));
      const [id, sum, flag, marks] = (all?.slice(cfg.note.length + 1) ?? "").split(".");
      return { id: /^[\w-]+$/.test(id) ? id : "", sum, flag, marks: marks ? marks.split("-") : [] };
    },
    // `flag`: o (the original is sent), s (making a photo smaller), or none.
    write(id, sum, flag, age = 86400) {
      const secure = location.protocol === "https:" ? "; Secure" : "";
      const done = marks.length ? `.${marks.join("-")}` : "";
      document.cookie = `${cfg.note}=${id}.${sum}.${flag}${done}; Path=/admin/media/; SameSite=Strict; Max-Age=${age}${secure}`;
    },
    // Of the upload; the marks stay until the last file is through.
    clear: () => note.write("", "", "", marks.length ? 86400 : 0),
  };

  // ----- Requests ----------------------------------------------------------
  // XMLHttpRequest, because fetch() doesn't report how much of a body went
  // out. Never rejects: status 0 is "no answer". `quiet`: give up after this
  // many ms without any sign of life.
  const ask = (job, method, path, headers, body, { sent, quiet = 30000 } = {}) =>
    new Promise((done) => {
      const x = new XMLHttpRequest();
      let timer;
      const alive = () => {
        clearTimeout(timer);
        timer = setTimeout(() => x.abort(), quiet);
      };
      x.open(method, cfg.upload + path);
      x.setRequestHeader("X-CSRF-Token", form.elements._csrf.value);
      if (!path.endsWith("finish/")) x.setRequestHeader("Tus-Resumable", "1.0.0");
      for (const [k, v] of Object.entries(headers)) x.setRequestHeader(k, v);
      x.upload.onprogress = (e) => {
        alive();
        sent?.(e.loaded);
      };
      x.onloadend = () => {
        clearTimeout(timer);
        job.abort = null;
        let json = {};
        try {
          json = JSON.parse(x.responseText);
        } catch {
          // No body, or not ours (a proxy's error page).
        }
        const offset = x.getResponseHeader("Upload-Offset");
        done({
          status: x.status,
          json,
          code: json?.error?.code,
          offset: offset === null ? null : Number(offset),
          length: Number(x.getResponseHeader("Upload-Length")),
          location: x.getResponseHeader("Location"),
          after: Number(x.getResponseHeader("Retry-After")) || 0,
        });
      };
      job.abort = () => x.abort();
      alive();
      x.send(body ?? null);
    });

  // Wait, or less: going online, coming back to the tab or a pause end it.
  const sleep = (job, ms) =>
    new Promise((done) => {
      const end = () => {
        clearTimeout(timer);
        removeEventListener("online", end);
        document.removeEventListener("visibilitychange", seen);
        job.abort = null;
        done();
      };
      const seen = () => document.visibilityState === "visible" && end();
      const timer = setTimeout(end, ms);
      addEventListener("online", end);
      document.addEventListener("visibilitychange", seen);
      job.abort = end;
    });

  // ----- Photos --------------------------------------------------------------
  // The photo made smaller, or the file itself whenever that can't be done
  // well: another type, a missing browser feature, no memory, no gain.
  const shrink = async (file) => {
    if (!/^image\/(jpeg|png|webp)$/.test(file.type) || file.size < 256 * 1024) return file;
    let bitmap;
    const canvas = document.createElement("canvas");
    try {
      // "from-image" turns the pixels upright. Browsers that don't know the
      // value throw, and the server turns the original instead.
      bitmap = await createImageBitmap(file, { imageOrientation: "from-image" });
      const { width: w, height: h } = bitmap;
      const scale = Math.min(1, (Number(cfg.maxWidth) || w) / w, Math.sqrt(Number(cfg.maxPixels) / (w * h)));
      canvas.width = Math.max(1, Math.floor(w * scale));
      canvas.height = Math.max(1, Math.floor(h * scale));
      // Safari leaves canvases over 16 million pixels empty.
      if (canvas.width * canvas.height > 4096 * 4096) return file;
      const c = canvas.getContext("2d");
      // Is it a working canvas? One without memory stays empty, and browsers
      // that hide from fingerprinting give back noise.
      const at = [canvas.width - 1, canvas.height - 1, 1, 1];
      c.fillStyle = "rgb(10 100 200)";
      c.fillRect(...at);
      const got = c.getImageData(...at).data;
      if ([10, 100, 200, 255].some((v, i) => Math.abs(got[i] - v) > 4)) return file;
      c.clearRect(...at);
      c.imageSmoothingQuality = "high";
      c.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
      const blob = await new Promise((done) => canvas.toBlob(done, file.type, Number(cfg.quality) / 100));
      // A browser that can't write the type gives a PNG.
      return blob && blob.type === file.type && blob.size < file.size ? blob : file;
    } catch {
      return file;
    } finally {
      bitmap?.close();
      canvas.width = canvas.height = 0;
    }
  };

  // A hash over all bytes, 4 MiB at a time so a large file never has to fit
  // into memory. Empty without a secure context: then nothing is noted and
  // a reload starts again. The hash is of what is sent, because a photo
  // made smaller twice need not give the same bytes.
  const hash = async (blob) => {
    if (!crypto.subtle) return "";
    const sha = async (data) => new Uint8Array(await crypto.subtle.digest("SHA-256", data));
    const parts = [];
    for (let at = 0; at < blob.size; at += 4 << 20) {
      parts.push(...(await sha(await blob.slice(at, at + (4 << 20)).arrayBuffer())));
    }
    return Array.from(await sha(new Uint8Array(parts)), (b) => b.toString(16).padStart(2, "0")).join("");
  };

  // ----- The upload ------------------------------------------------------------
  const KIB = 1024;
  // `up`: the upload on this page. `offset` null: ask the server.
  // `job`: the running loop; Pause and Cancel stop it and a new one starts.
  let up = null;
  let job = null;

  const forget = () => {
    up = null;
    note.clear();
  };
  const halt = () => {
    const old = job;
    job = null;
    old?.abort?.();
  };
  const stopped = (key) => {
    job = null;
    show("stopped");
    say(key);
  };
  // The server's own words, which may be in another language.
  const because = (more) => {
    if (!more) return;
    const why = document.createElement("bdi");
    why.textContent = more;
    status.append(" ", why);
  };
  const ended = (key, more, values) => {
    job = batch = null;
    marks = [];
    forget();
    show("choose");
    say(key, values);
    because(more);
  };

  // ----- Several files -----------------------------------------------------------
  const MAX_FILES = 100;
  // The files of this go: `at` is the one being sent, `ids` are in the
  // library, `known` were before a reload, `failed` were refused.
  let batch = null;

  // Tells a file chosen again from the others, without reading it.
  const markOf = async (file) => {
    if (!crypto.subtle) return "";
    const text = new TextEncoder().encode(`${file.name}|${file.size}|${file.lastModified}`);
    const sum = new Uint8Array(await crypto.subtle.digest("SHA-256", text));
    return Array.from(sum.slice(0, 5), (b) => b.toString(16).padStart(2, "0")).join("");
  };
  const nextFile = async () => {
    const mine = batch;
    show("prepare");
    while (++mine.at < mine.files.length) {
      const file = mine.files[mine.at];
      mine.mark = await markOf(file);
      if (mine !== batch) return;
      if (mine.mark && marks.includes(mine.mark)) {
        mine.known++;
        continue;
      }
      const many = mine.files.length > 1;
      $("queue").textContent = many ? text("file-of", { at: mine.at + 1, total: mine.files.length }) : "";
      if (many) {
        const name = document.createElement("bdi");
        name.textContent = file.name;
        $("queue").append(" ", name);
      }
      start(file);
      return;
    }
    lastDone();
  };
  const lastDone = () => {
    const { files, ids, known, failed } = batch;
    batch = null;
    marks = [];
    forget();
    if (!failed.length && ids.length) {
      const one = files.length === 1;
      const folder = Number(form.elements.folder.value);
      location.assign(
        one ? `${cfg.home}${ids[0]}/?notice=uploaded` : `${cfg.home}?${folder ? `folder=${folder}&` : ""}notice=uploaded&n=${ids.length}`,
      );
      return;
    }
    input.value = "";
    show("choose");
    if (!failed.length) return say("already");
    say("some", { done: ids.length + known, total: files.length });
    const list = document.createElement("ul");
    for (const [name, key, more] of failed) {
      const item = document.createElement("li");
      const [what, why] = [document.createElement("bdi"), document.createElement("bdi")];
      what.textContent = name;
      why.textContent = more ?? "";
      item.append(what, ": ", text(key), " ", why);
      list.append(item);
    }
    status.append(list);
  };
  // This file can't be uploaded: say so, or go on with the others.
  const refused = (key, more) => {
    if (batch.files.length === 1) return ended(key, more);
    job = null;
    forget();
    batch.failed.push([batch.files[batch.at].name, key, more]);
    nextFile();
  };

  // One request: the next thing the upload needs.
  const next = (me) => {
    const { blob, name } = up;
    if (!up.id) {
      const utf8 = String.fromCharCode(...new TextEncoder().encode(name.slice(-200)));
      return ask(me, "POST", "", { "Upload-Length": blob.size, "Upload-Metadata": `filename ${btoa(utf8)}` });
    }
    if (up.offset === null) return ask(me, "HEAD", `${up.id}/`, {});
    if (up.offset < blob.size) {
      const from = up.offset;
      return ask(
        me,
        "PATCH",
        `${up.id}/`,
        { "Upload-Offset": from, "Content-Type": "application/offset+octet-stream" },
        blob.slice(from, from + up.part),
        { sent: (n) => me === job && progress(Math.min(from + n, blob.size), blob.size) },
      );
    }
    show("finish");
    say("finishing");
    const said = (name) => form.elements[name].value;
    const about = JSON.stringify({
      alt: said("alt"),
      credit: said("credit"),
      keywords: said("keywords"),
      rights_note: said("rights_note"),
      rights_expires: said("rights_expires"),
      folder: Number(said("folder")) || null,
    });
    // Checking and resizing can take long, and say nothing meanwhile.
    return ask(me, "POST", `${up.id}/finish/`, { "Content-Type": "application/json" }, about, { quiet: 130000 });
  };

  const run = async () => {
    const me = (job = {});
    let fails = 0;
    quarter = 0;
    show("run");
    say("sending");
    progress(up.offset ?? up.seen, up.blob.size);
    while (me === job) {
      const before = up.offset;
      const finishing = Boolean(up.id) && before === up.blob.size;
      const began = performance.now();
      const r = await next(me);
      // Paused or cancelled while it ran: the next loop asks where it is.
      if (me !== job) return;
      const s = r.status;
      if (finishing) {
        if (s === 200) {
          batch.ids.push(Number(r.json.id));
          if (batch.files.length > 1 && batch.mark) marks.push(batch.mark);
          job = null;
          forget();
          nextFile();
          return;
        }
        show("run");
      }
      if (s === 201) {
        up.id = r.location?.match(/([\w-]+)\/$/)?.[1] ?? "";
        up.offset = 0;
        if (up.id && up.sum) note.write(up.id, up.sum, up.flag);
      } else if (r.offset !== null && (s === 200 || s === 204 || s === 409)) {
        // Anything that arrived counts as a step forward, also when the
        // connection broke before the answer.
        if (r.offset > up.seen) fails = 0;
        up.offset = up.seen = r.offset;
        progress(r.offset, up.blob.size);
        if (s === 204 && r.offset > before) {
          // Parts of about ten seconds: short enough for the server's limit
          // of a minute, long enough that waiting for answers costs little.
          const fit = ((r.offset - before) / (performance.now() - began)) * 10000;
          up.part = Math.round(Math.min(Math.max(fit, 64 * KIB), 2 * up.part, 8192 * KIB));
        }
      } else if (s === 401 || r.code === "csrf") {
        job = null;
        show("stopped");
        say("session");
        box.hidden = true;
        $("signin").hidden = false;
        $("signin").querySelector("a").focus();
        return;
      } else if (s === 404) {
        note.clear();
        Object.assign(up, { id: "", offset: null, seen: 0 });
        return stopped("expired");
      } else if (s === 413) return refused("large");
      else if (s === 415) return refused("refused", r.json?.error?.message);
      else if (s === 422) {
        stopped("details");
        because(r.json?.error?.message);
        return;
      }
      else if (s === 507) return stopped("full");
      else if (r.code === "too_many_uploads") return stopped("many");
      else if (s !== 423 && s !== 0 && s !== 408 && s !== 429 && s < 500) return stopped("failed");

      // On to the next request at once after a step forward. Else wait, longer
      // each time, then ask the server what it has.
      if (s === 201 || (s === 200 && before === null) || (s === 204 && up.offset > before)) {
        if ([text("lost"), text("busy")].includes(status.textContent)) say("sending");
        continue;
      }
      if (s === 409 && up.offset !== before) continue;
      if (s === 423) {
        await sleep(me, 2000);
        continue;
      }
      if (++fails > 8) return stopped(s === 0 ? "offline" : "failed");
      say(s === 0 ? "lost" : "busy");
      up.offset = null;
      up.part = Math.max(up.part / 2, 64 * KIB);
      const wait = Math.min(2 ** (fails - 1), 30) * (0.75 + Math.random() / 2);
      await sleep(me, Math.max(wait, Math.min(r.after, 60)) * 1000);
    }
  };

  const start = async (file) => {
    const me = (job = {});
    const old = note.read();
    const flag = original.checked ? "o" : "";
    show("prepare");
    bar.removeAttribute("value");
    detail.textContent = "";
    let blob = file;
    if (!flag) {
      say("shrinking");
      // If the browser dies of this, the reloaded page offers the original.
      note.write(old.id, old.sum ?? "", "s");
      blob = await shrink(file);
      if (me !== job) return;
      if (old.id) note.write(old.id, old.sum, old.flag);
      else note.clear();
    }
    let sum;
    try {
      sum = await hash(blob);
    } catch {
      if (me === job) refused("unreadable");
      return;
    }
    if (me !== job) return;
    if (!blob.size) return refused("unreadable");
    up = { blob, name: file.name, sum, flag, id: "", offset: null, seen: 0, part: 256 * KIB };
    if (old.id && old.sum && old.sum === sum) up.id = old.id;
    else if (old.id) {
      // Another file: the unfinished one makes way.
      note.clear();
      ask({}, "DELETE", `${old.id}/`, {});
    }
    $("made").textContent = blob === file ? "" : text("smaller", { before: size(file.size), after: size(blob.size) });
    run();
  };

  form.addEventListener("submit", (e) => {
    e.preventDefault();
    if (job || batch || !input.files.length) return;
    if (input.files.length > MAX_FILES) return say("too-many-files", { max: MAX_FILES });
    marks = note.read().marks;
    batch = { files: [...input.files], at: -1, ids: [], known: 0, failed: [], mark: "" };
    nextFile();
  });
  pause.addEventListener("click", () => {
    halt();
    up.offset = null;
    stopped("paused");
  });
  resume.addEventListener("click", () => up && !job && run());
  cancel.addEventListener("click", () => {
    halt();
    const id = up ? up.id : note.read().id;
    // Best effort: without an answer the server removes it after a day.
    if (id) ask({}, "DELETE", `${id}/`, {});
    const done = batch ? batch.ids.length + batch.known : 0;
    if (done) ended("cancelled-rest", "", { done });
    else ended("cancelled");
  });

  // ----- After a reload ----------------------------------------------------------
  // Without this script the form takes one file.
  input.multiple = true;
  for (const el of form.querySelectorAll("[data-upload-script]")) el.hidden = false;
  const left = note.read();
  marks = left.marks;
  if (left.flag) original.checked = true;
  if (left.id) {
    ask({}, "HEAD", `${left.id}/`, {}).then((r) => {
      if (job || up) return;
      if (r.status === 200) {
        show("found");
        progress(r.offset, r.length);
        say("waiting", { percent: percent(r.offset, r.length) });
      } else if (r.status === 404) note.clear();
    });
  } else note.clear();
}
