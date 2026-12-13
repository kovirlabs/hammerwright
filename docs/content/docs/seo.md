+++
title = "SEO and sharing"
description = "Feeds, sitemaps, canonical addresses, Open Graph and social cards drawn at publish, structured data from type files, and hreflang alternates: all published files, kept in step with publishing."
weight = 30
+++

What a site tells search engines, feed readers and link previews comes
from the same publish as its pages. Feeds, the sitemap and social cards
are **published files**: no request ever builds them, and they are written
again exactly when what they show changes. They belong to their own
[compartment](/docs/compartments/), `sharing`: one that fails never stops
a publish, and keeps its last good copy.

## Feeds

A route with a `[routes.feed]` table is an Atom or RSS feed of a content
type, or of a named query of the site's app crate:

```toml
[[routes]]
path = "/articles/feed.xml"
title = "Articles"

[routes.feed]
type = "article"        # or: query = "recent_notes"
format = "atom"         # or "rss"
limit = 20
summary = "summary"     # the field shown as each entry's summary
content = "body"        # and as its full content
# term = "rust"         # only items with this term
```

- **Path:** a file ending in `.xml`, `.atom` or `.rss`.
- **Mode:** `publish` (the default) or `build`; never `request`.
- **Kept in step:** the feed records the cache tags of what it lists
  (`c:article`), so a publish rewrites it with the pages that list the
  same items.
- **Links:** absolute, from `[site] base_url` (set it; the build warns
  without it). Markdown fields arrive as HTML, escaped, as Atom's
  `type="html"` and RSS expect.
- **Named queries:** each row needs `title` and `url`; `updated_at`,
  `published_at`, `summary` and `content` are used when the row has them.
- **Templates:** `feeds/atom.xml` and `feeds/rss.xml` are built in; copy
  one into the site's `templates/feeds/` to change it. They use
  `feed_entries(feed)` and the `rfc3339` and `rfc822` date filters.
- **Discovery:** the built-in layout links every feed from each page's
  `<head>` (`<link rel="alternate" type="application/atom+xml">`).

## Sitemaps

- `engine build` writes `sitemap.xml` with every page (not feeds or other
  files), when `[site] base_url` is set.
- The publisher writes it again whenever a page appears or goes (a new
  item, an unpublished one, a changed slug), from the tag index: one
  query, no render.

## Canonical addresses

- Every page's `<head>` names its one address, absolute:
  `<link rel="canonical">`.
- An item or Markdown page with a `canonical` value (a field of type
  `url`, or front matter) names another address instead, for content
  that first appeared elsewhere.
- Lists use their own page's address (`/articles/page/2/`); query
  strings are never part of it.

## Open Graph and social cards

The built-in layout prints `og:title`, `og:type`, `og:url`,
`og:description`, `og:site_name`, `twitter:card` and, with
`[seo] twitter`, `twitter:site`.

The image is the page's **social card**, a PNG drawn at publish:

```toml
[seo]
cards = true
card_background = "#12302d"
card_foreground = "#ffffff"
card_accent = "#5eead4"
image = "/og-default.png"   # pages without a card (cards off)
twitter = "@example"
```

- **Where:** `/_engine/cards/<page path>.png` (a page at
  `/articles/hello/` has `/_engine/cards/articles/hello.png`), beside the
  pages in the output folder.
- **The template:** `templates/cards/default.toml` (the built-in one
  unless the site has its own): a size, a background, rectangles and text
  boxes. Every string is a template expression with `page`, `site`,
  `title`, `subtitle` and the colours, so a card can show anything the
  page knows. Another template: `social_card(page, template="product")`
  with `templates/cards/product.toml`.
- **Drawing:** in the engine, with no outside service. The fonts are built
  in: DejaVu Sans Bold (Latin, Greek, Cyrillic, Arabic, Hebrew and more),
  Noto Sans Devanagari Bold (Hindi, Marathi, Nepali) and Noto Sans Bengali
  Bold (Bengali, Assamese), chosen by the text itself. No setting or
  template can name another font. Arabic letters join and Indic conjuncts
  form as they should; a character no built-in font has (Chinese,
  Japanese, emoji) shows as one box.
- **Right to left:** a text whose first letter is Arabic or Hebrew starts
  at the right edge of its box. Latin words and numbers inside it keep
  their own order.
- **Long text** wraps at spaces, shrinks to the template's `min_size`,
  then ends in `…`. A word wider than its box is broken between letters,
  never inside a conjunct or an accented letter.
- **Once per change:** each PNG carries a hash of what it shows; a card
  whose title, colours and template are unchanged is not drawn again (a
  rebuild of a large site reuses every card).
- **Failures:** a card that cannot be drawn keeps its last good copy and
  the error is in the publish report; the page is published anyway.
- **Builds:** `cards` comes with `publish` (`cms` and `app` presets).
  The `static` preset prints `og:image` only from `[seo] image`.

## Structured data (JSON-LD)

- **The home page** carries the site as a schema.org `WebSite`.
- **Items** whose type file has a `[jsonld]` table carry an object of
  that type:

  ```toml
  # types/article.toml
  [jsonld]
  type = "BlogPosting"

  [jsonld.properties]
  description = "summary"
  author = "author"     # a relation: the related item's title as a name
  image = "cover"       # a media field: the file's address
  keywords = "topics"   # terms: their names
  ```

- **Added for you:** `url`, `datePublished`, `dateModified`, and
  `headline` (articles) or `name` (anything else) from the title unless
  mapped.
- **Safe:** the JSON is written with `<`, `>` and `&` escaped, so no
  value can close the `<script>` element. Markdown fields give their text
  without tags.
- **In a site's own layout:** `{{ jsonld(page) }}` in the `<head>`, or
  `{% include "seo.html" %}` for all of the above.

## `hreflang`

`alternates(page)` lists a page's versions in each language for
`<link rel="alternate" hreflang>`, with `x-default`, absolute and on each
language's own domain when it has one. It is empty on a site with one
language, and for a page that exists in one language only. The built-in
layout prints it; see [Languages](/docs/languages/) for which pages have
which versions.

## Failure and the `sharing` compartment

- Feeds, the sitemap, social cards and the [redirect file](/docs/redirects/)
  are written in the `sharing` compartment, separately from the pages.
- A failure there is counted against `sharing` only; repeated failures
  mark it degraded (the health endpoint and the
  [control room](/docs/control-room/) show it with the reason), and a
  publish then leaves those files as they were while it still writes
  every page.
- It is tried again with a later publish and comes back by itself.
  `scripts/check-compartments.sh` breaks it with each fault and checks
  exactly this.
