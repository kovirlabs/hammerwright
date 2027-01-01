#!/usr/bin/env python3
"""Can a customer's security questionnaire be answered from the docs?
(Spec v1.3; docs/content/docs/security-overview.md.)

    target/debug/engine build --site docs --output DIR
    scripts/check-questionnaire.py DIR
    scripts/check-questionnaire.py --self-test DIR   # also: does it refuse a bad page?

Reads the built page, as a customer does. It fails when

- a question of "Short answers" has no answer, or that table is gone;
- a row of the control mapping says the product has a part in it ("Shared",
  "Product") and points to nothing;
- a link into the docs has no page, or no such heading on that page;
- a link into this repository names a file, folder or commit that is not
  there (files are looked up in this checkout: the links say `main`, where
  it goes).

Other sites' links are not followed: nothing here leaves the machine.
"""

import subprocess
import sys
from functools import cache
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parent.parent
PAGE = "/docs/security-overview/"
REPO = "/kovirlabs/hammerwright"
# Fewer rows or links than this and the page was not read as it is meant to
# be (it has 12 questions, 43 mapped controls and 255 links today).
AT_LEAST = {"questions": 10, "controls": 40, "links": 200}


class Page(HTMLParser):
    """A page's ids, links and tables (rows of cell texts)."""

    def __init__(self, text):
        super().__init__()
        self.ids, self.links, self.tables = set(), [], []
        self.cell = False
        self.feed(text)

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if a.get("id"):
            self.ids.add(a["id"])
        if tag == "a" and a.get("href"):
            self.links.append(a["href"])
        if tag == "table":
            self.tables.append([])
        elif tag == "tr" and self.tables:
            self.tables[-1].append([])
        elif tag in ("td", "th") and self.tables and self.tables[-1]:
            self.tables[-1][-1].append("")
            self.cell = True

    def handle_endtag(self, tag):
        if tag in ("td", "th"):
            self.cell = False

    def handle_data(self, data):
        if self.cell:
            self.tables[-1][-1][-1] += data


def check(text, site):
    """What is wrong with the page `text` of the docs built in `site`, and
    how much was looked at."""
    page = Page(text)
    wrong = []
    seen = {"questions": 0, "controls": 0, "links": 0}

    for head, *rows in page.tables:
        head = [h.strip() for h in head]
        for row in rows:
            row = [c.strip() for c in row]
            if head == ["Question", "Answer"]:
                seen["questions"] += 1
                if len(row) != 2 or not all(row):
                    wrong.append(f"a question without an answer: {row}")
            elif head[-2:] == ["Who", "Start from"]:
                seen["controls"] += 1
                who, start = row[-2:]
                if who not in ("Product", "Shared", "Operator"):
                    wrong.append(f"{row[0]}: nobody is named ({who!r})")
                elif who != "Operator" and not start:
                    wrong.append(f"{row[0]}: says {who} and points to nothing")

    @cache
    def ids_of(path):
        f = site / path.strip("/") / "index.html"
        return Page(f.read_text(encoding="utf-8")).ids if f.is_file() else None

    for link in page.links:
        u = urlsplit(link)
        if u.netloc == "github.com" and (u.path + "/").startswith(REPO + "/"):
            seen["links"] += 1
            kind, _, rest = u.path[len(REPO) :].strip("/").partition("/")
            if kind in ("blob", "tree"):
                name = unquote(rest.partition("/")[2])
                there = (ROOT / name).is_file() if kind == "blob" else (ROOT / name).is_dir()
                if not rest.startswith("main/") or not there:
                    wrong.append(f"not in the repository: {link}")
            elif kind == "commit":
                git = ["git", "-C", str(ROOT), "cat-file", "-e", rest + "^{commit}"]
                if subprocess.run(git, stderr=subprocess.DEVNULL).returncode:
                    wrong.append(f"no such commit (or a shallow clone): {link}")
        elif not u.scheme and not u.netloc:
            seen["links"] += 1
            anchor = unquote(u.fragment)
            if not u.path:
                ids = page.ids
            elif Path(u.path).suffix:  # a file, such as the icon
                ids = set() if (site / u.path.strip("/")).is_file() else None
            else:
                ids = ids_of(u.path)
            if ids is None:
                wrong.append(f"no such page: {link}")
            elif anchor and anchor not in ids:
                wrong.append(f"no such heading: {link}")

    for what, least in AT_LEAST.items():
        if seen[what] < least:
            wrong.append(f"only {seen[what]} {what} found, at least {least} expected")
    return wrong, seen


def self_test(text, site):
    """Each of these must be refused, and for its own reason."""
    for old, new, want in (
        ("<td>None</td>", "<td> </td>", "a question without an answer"),
        ('href="/docs/privacy/"', 'href="/docs/privacyy/"', "no such page"),
        ('href="#control-mapping"', 'href="#control-map"', "no such heading"),
        ("blob/main/SECURITY.md", "blob/main/SECURE.md", "not in the repository"),
        ("/commit/", "/commit/0000000", "no such commit"),
        ("<th>Question</th>", "<th>Ask</th>", "only 0 questions"),
    ):
        if old not in text:
            sys.exit(f"check-questionnaire: self-test: the page has no {old}")
        wrong, _ = check(text.replace(old, new), site)
        if not any(w.startswith(want) for w in wrong):
            sys.exit(f"check-questionnaire: self-test: {new} was not refused")


def main():
    args = sys.argv[1:]
    test = "--self-test" in args
    args = [a for a in args if a != "--self-test"]
    if len(args) != 1:
        sys.exit(__doc__)
    site = Path(args[0])
    text = (site / PAGE.strip("/") / "index.html").read_text(encoding="utf-8")
    wrong, seen = check(text, site)
    for w in wrong:
        print(f"FAIL {w}", file=sys.stderr)
    if wrong:
        sys.exit(1)
    if test:
        self_test(text, site)
    print("ok questionnaire: " + ", ".join(f"{n} {what}" for what, n in seen.items()))


main()
