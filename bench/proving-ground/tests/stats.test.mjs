// node --test bench/proving-ground/tests/
import assert from "node:assert/strict";
import { test } from "node:test";
import { Budget } from "../generator/budget.mjs";
import { assets, field, form, links } from "../generator/html.mjs";
import { Stats } from "../generator/stats.mjs";

test("a 429 is counted apart and left out of the latencies", () => {
  const s = new Stats();
  s.answer("a/readers", 12, 100, false);
  s.answer("a/readers", 1, 10, true);
  s.error("a/readers", "timeout", true);
  const f = s.flush()["a/readers"];
  assert.deepEqual([f.requests, f.errors, f.limited_429], [3, 1, 1]);
  assert.equal(Object.values(f.hist).reduce((a, b) => a + b), 1);
  assert.deepEqual(s.flush(), {});
});

test("a form is read as a browser sends it", () => {
  const html = `<form action="/other/"><input name="x" value="1"></form>
    <form method="post" action="/a/?b=1&amp;c=2"><input type="hidden" name="_csrf" value="t&quot;k">
    <input type=checkbox name=on value=yes checked><input type="checkbox" name="off">
    <textarea name="body">
one &lt;two&gt;</textarea><select name="s"><option value="1">a<option value="2" selected>b</select>
    <input name="gone" disabled><button name="_action" value="save">Save</button></form>`;
  const f = form(html, (a) => a.action.startsWith("/a/"));
  assert.equal(f.action, "/a/?b=1&c=2");
  assert.deepEqual(f.fields, [["_csrf", 't"k'], ["on", "yes"], ["body", "one <two>"], ["s", "2"]]);
  assert.equal(field(f, "s"), "2");
  assert.equal(form(html, (a) => a.action === "/none/"), null);
});

test("links and the files of a page", () => {
  const html = `<link rel="stylesheet" href="/a.css"><link rel="canonical" href="/c">
    <script src="/b.js"></script><img src="/p.jpg"><img src="/q.jpg" loading="lazy"><a href="/x/?a=1&amp;b=2">x</a>`;
  assert.deepEqual(assets(html), ["/a.css", "/b.js", "/p.jpg"]);
  assert.deepEqual(links(html), ["/x/?a=1&b=2"]);
});

test("a budget gives all of what is asked or nothing, and counts earlier runs", () => {
  const b = new Budget({ sign_ins: [2, 900], sign_ups: [1, 3600] }, { sign_ins: [Date.now() - 1000, 5] });
  assert.equal(b.take("sign_ups", "sign_ins"), true);
  assert.equal(b.take("sign_ins"), false);
  assert.equal(b.spent().length, 2);
  assert.equal(new Budget({ forms: [null, 1] }).take("forms"), true);
});
