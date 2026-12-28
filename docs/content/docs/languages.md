+++
title = "Languages"
description = "Message catalogues, dates and numbers per language, time zones, translated content and URLs, the visitor's choice of language, and search per language."
weight = 31
+++

A site can be in several languages. Its own text and the engine's come
from message catalogues; dates, numbers and money are written the way each
language writes them; content items can have translations; each language
has its own addresses, sitemap and feeds; and search looks in one language
at a time.

A site with one language pays nothing for any of it: its pages, addresses
and queries are the same as before.

## Setting up the languages

```toml
[site]
language = "en"           # the default language, when [i18n] does not name one

[i18n]
locales = ["en", "pl", "ar"]
default = "en"            # optional: [site] language otherwise
time_zone = "Europe/Warsaw"
prefix_default = false    # true: the default language under /en/ too

[i18n.prefixes]           # optional: a prefix other than the tag
pl = "pl"

[i18n.domains]            # optional: a language on a domain of its own
ar = "https://example.ae"

[i18n.names]              # optional: the name in language switchers
pl = "Polski"
```

- **Tags:** BCP 47 language tags (`en`, `pt-BR`, `zh-Hant`).
- **Prefixes:** every language but the default lives under its prefix
  (`/pl/`). With `prefix_default = true` the default one does too, and
  `/` sends each visitor to their language.
- **Domains:** a language with a domain of its own is published under its
  prefix like the others; its addresses (canonical, `hreflang`, sitemap,
  feeds) use the domain without the prefix. Point the domain's front door
  at the prefix folder, with the shared files beside it, for example in
  Caddy: `try_files /ar{path} {path}`.
- **The time zone:** times are stored in UTC and shown in the site's zone,
  or the visitor's when they chose one.
- **A broken `[i18n]`** (an unknown tag, a zone that does not exist) does
  not stop the site: it is served in `[site] language` alone, and the
  build, `engine serve` and `engine doctor` say why.

## Message catalogues

Catalogues use [Fluent](https://projectfluent.org) syntax, one file per
language:

- **The engine's own text** (the admin, account pages, forms, mail, error
  pages, the built-in templates) is built in:
  - English, complete: the source every other language translates.
  - Spanish (`es`), French (`fr`), Portuguese (`pt`), Simplified
    Chinese (`zh-Hans`), Swahili (`sw`), Hindi (`hi`) and Bengali (`bn`),
    for the pages visitors see, the account pages, mail, error pages and
    the admin's main screens.
  - Arabic (`ar`), a small right-to-left sample (navigation, sign-in, the
    admin's first page).
- **Machine-drafted, needs review:** every catalogue but English is a
  machine-drafted first pass that no fluent speaker has reviewed yet;
  each file says so at its top. Have it reviewed before relying on it,
  and send corrections back. A site can override any message in its own
  `locales/<tag>.ftl` meanwhile.
- **Simplified Chinese** looks up `zh-Hans`, then `zh` (a site's
  `locales/zh.ftl`), then English, and has no plural forms: its messages
  select only on exact numbers such as `[0]`, never on `one` or `many`.
- **Hindi and Bengali** have two plural categories, but `one` covers 0
  and fractions below 1 as well as 1 (CLDR), so `[one]` is chosen for
  "0 results" unless the message has an exact `[0]` variant.
- **A site's text** goes in `locales/<tag>.ftl`, or several files in
  `locales/<tag>/`. A site's message with the same id as the engine's
  replaces it.

```fluent
# locales/pl.ftl
contact-title = Kontakt
items-count =
    { $count ->
        [one] { $count } rzecz
        [few] { $count } rzeczy
       *[many] { $count } rzeczy
    }
```

What the engine reads:

- messages, terms (`-brand`) and attributes (`login.title`);
- variables (`{ $name }`), message and term references, string literals;
- select expressions on plural categories (CLDR's: `zero`, `one`, `two`,
  `few`, `many`, `other`), exact numbers (`[0]`) and plain keys, with the
  required default (`*[other]`);
- `NUMBER($n)`; numbers given to a message are written the language's
  way (`1 234,5`).

Not read: `DATETIME()`, function options, and Unicode isolation marks
(messages are HTML-escaped text; use `<bdi>` in a template where the
direction of a value matters).

### Lookup and fallback

- A message is looked up in the language (`pt-BR`), then its language
  (`pt`), then the default language, then English. A message found
  nowhere prints its id.
- A catalogue that does not parse is reported with its file and line, and
  only that message is left out; the rest of the file is used. A file
  that cannot be read is skipped and reported. A lookup that fails is
  answered in the default language and counted. Pages keep being served
  in every case.
- `engine doctor` lists each language with the messages it lacks and
  every problem found reading the catalogues.
- The tests check that every English message is in each of the engine's
  catalogues or listed in `locales/untranslated.txt`, so a new English
  message never goes untranslated unnoticed. To add a language or
  improve one, see [Adding a language](/docs/adding-a-language/).

## In templates

- `t(id, **args)`: a message in the page's language, for example
  `{{ t("items-count", count=3) }}`. `t(id, locale="pl")` asks for one
  language. `tr` is the same function, for templates that use `t` as a
  variable name.
- `format_date`, `format_time`, `format_datetime` (`style=` `full`,
  `long`, `medium` or `short`, or a CLDR pattern; `tz=`; `zone=true` adds
  the zone's abbreviation): `{{ page.published_at | format_date(style="long") }}`.
- `format_number(decimals=)`, `format_currency("EUR")`,
  `format_percent(decimals=)`.
- `locale_name("pl")`: the language's own name.
- `site.locales`: every language with its `tag`, `name`, `dir` and home
  `url`; `site.dir`: the default language's direction.
- On a multilingual site's pages: `locale`, `lang`, `dir` and
  `translations` (this page in each language it exists in: `locale`,
  `name`, `url`, `current`), for a language switcher.

The built-in layout writes `<html lang dir>` from these.

### Formatting data

Dates, numbers and money use a small table per language taken from
[CLDR](https://cldr.unicode.org) (Unicode License v3): month and weekday
names, date and time patterns, separators, currency placement and the
default digits. Languages with data: English (US and UK), German, French,
Spanish, Italian, Dutch, Portuguese, Polish, Arabic, Hebrew, Chinese,
Swahili, Hindi and Bengali. Hindi and Bengali group digits by lakh and
crore (`12,34,567`); Arabic and Bengali write their own digits, as CLDR
gives them by default (Hindi's default is 0-9). Others use English
formats, and
`engine doctor` says so. Plural rules are written out for about thirty
languages.

## Translated content

Mark a content type translatable in its type file, then run `engine types
sync` and `engine migrate`:

```toml
# types/article.toml
label = "Article"
translatable = true
```

- **Each translation is its own item**, in one language, linked to its
  translations by a translation group. It has its own slug, status,
  revisions and version.
- **Everything runs per translation:** validations, hooks, the audit log
  and webhooks. Each audit row and each webhook body names the item's
  `locale` and `group`. Object grants apply to each item.
- **Slugs are unique per language:** a translation may keep its source's
  slug or have its own.
- **Existing items** of a type made translatable become the default
  language's, each in a group of its own.

### In the admin

- An item's edit page lists its translations, one per language, with
  their status, and a button to translate it into a language it lacks.
- Translating copies the source's values into a draft in the new
  language, which the translator edits and publishes.
- **Out of date:** a translation records the version of the default
  language's item it was last checked against. When the source changes,
  the translation is marked out of date until the translator ticks "up to
  date" and saves.
- "See the translations side by side" shows every language field by
  field.
- The list of a translatable type filters by language.

### In templates and the API

- `list_items`, `get_item`, `get_singleton` and `related_items` give the
  page's language's items of a translatable type (`locale="all"` for
  every language). Other types are the same in every language.
- The API takes `locale` and `group` when creating an item.

## Translation status and fallbacks

**Translations** in the admin (`/admin/translations/`) shows, for each of
the site's languages other than the default, how many of the default
language's items of each translatable type are **missing** (no
translation), **draft** (a translation not published yet), **out of
date** (published, but its source changed since it was marked up to date)
or **up to date**. Choose a count, or filter by language, type and state,
to list the items, each linking to its translations side by side. It is
content work: editors and roles with rights on a translatable type see it;
admin, super-admin and developer accounts, which hold no content rights,
do not. A type is listed to those who may view all of it (not only items
granted one by one).

When an item has no published translation in a language, its page there
is `404` by default. To show another language's content instead, set
`fallback_pages` and, if a language should not go straight to the default
language, its chain:

```toml
[i18n]
locales = ["en", "de", "de-CH", "pl"]
fallback_pages = true          # default false: a missing translation is 404
[i18n.fallback]
de-CH = ["de"]                 # de-CH → de → en
```

A language not listed falls back to the default language; every chain
ends there. A chain names only the site's languages, never the language
itself, and may not loop (`pl = "cs"` with `cs = "pl"` is refused, and
the site is served in its default language alone with a warning, as any
broken `[i18n]` is). `engine doctor` prints each language's chain.

A fallback page lives at the requested language's address with the
fallback item's slug (`/de-CH/articles/quenching-oil/`), in that
language's layout, with the content marked in its own language
(`<main lang="en">`). Its canonical link is the item's own page, it names
no `hreflang` versions (and no page names it), and it is left out of the
sitemap. It is published like any page and removed once the language has
a published translation of its own; templates can tell one by `fallback`
(and `content_lang`).

## Working with a translation vendor

Translation agencies and their tools read XLIFF 2.0. In
`/admin/translations/`, under "Working with a translation vendor":

1. **Export.** Choose the language to translate into and which items:
   the missing and out-of-date translations, every item, or the items of
   a content release; one content type or all. Download one `.xlf` file,
   or a zip with one file per content type. Each text and Markdown field
   of an item is one unit; the file records the item, the field and the
   version of the source it was made from. A translation that exists is
   sent as the unit's target, so the vendor revises it rather than
   starting again.
2. **Send** the file to the vendor and ask for XLIFF 2.0 back, with the
   file's ids kept (every translation tool keeps them). Markdown fields
   carry a note asking to keep their marks.
3. **Import.** "Import a translated file" takes the `.xlf` file, or a zip
   of them. It is checked whole first, and a preview lists every item it
   will change, field by field, before anything is saved.
4. **Apply.** The import is saved all together or not at all. A missing
   translation is made as a draft; an existing one gets the new text as a
   save in the editor does: a published one as a
   [draft over the live page](/docs/admin/#a-draft-over-a-live-page), which
   serves unchanged until you publish. Drafts are then
   reviewed and published through the content type's workflow as usual.

**When the source changed since the export,** the preview says so for
each such unit ("source changed since export"). Those units are left out
unless you tick "Also import the text translated from an older source".
An item is marked up to date only when every unit of it in the file was
translated from the source's current version; otherwise it stays out of
date and shows in the next export.

**What is refused.** The file is untrusted. It is read without a DTD,
without external entities and without expanding entities; a file with a
`<!DOCTYPE>` is refused. Files are limited in size and number of units
(the same limits as CSV imports, sized to the machine). A unit naming an item, a type or a field this site does not
have refuses the whole file, as does XLIFF 1.2 or inline codes the export
never writes. Imported Markdown is saved as the editor saves it and made
safe by the same sanitiser when it is shown.

**Who may.** Exporting needs the right to view the type, importing the
right to edit it (and to create items, for missing translations) and to
change each field. These are content rights: the admin roles (`admin`,
`super_admin`, `developer`) hold none. Each import is one entry in the
audit log, and every item it changed is recorded under the import's
batch.

## Addresses

- **Plain routes** (`[[routes]]` with a template) exist in every
  language, at the language's prefix. `[routes.paths]` translates a
  route's path: `pl = "/o-nas/"` puts its Polish page at `/pl/o-nas/`.
- **Item routes:** a translatable item has one page, in its language, at
  that language's path; any other item has a page in every language.
- **Lists, taxonomy pages and feeds** exist in every language and list
  that language's items.
- **Markdown pages:** `about.pl.md` is the Polish version of `about.md`.
  A `slug` in its front matter gives it a translated address.
- **`hreflang`:** each page names its versions and `x-default` (see
  [SEO and sharing](/docs/seo/)).
- **Sitemaps:** `sitemap.xml` is an index of one `sitemap-<tag>.xml` per
  language.
- **Redirects:** a slug change adds a redirect from the old address to the
  new one in the same language.

## The visitor's language

- **An explicit choice wins.** `/_engine/lang/?set=pl&next=/pl/` keeps the
  choice in a cookie (`&tz=Europe/Warsaw` keeps a time zone too). A
  signed-in visitor sets their language and time zone in their profile;
  signing in puts them in the cookie.
- **`Accept-Language` is read only at `/`**, and only when every language
  has a prefix: `/` then answers with a redirect to the explicit choice,
  else the best match, else the default (`Vary: Accept-Language, Cookie`,
  never cached by shared caches). A plain web server serves the built
  `index.html` instead, which sends the browser to the default language.
- **Published pages never vary** on the header or the cookie: a page's
  language is its address.
- **The engine's own pages** (the admin, sign-in, profile, forms, the
  shop) follow the explicit choice, else the site's default language; the
  admin's times are shown in the visitor's zone.

## Search

- On a multilingual site each translatable item is indexed in its
  language, with PostgreSQL's text search configuration for that language
  where PostgreSQL has one (`english`, `german`, `french`, `arabic`...),
  and `simple` (no stemming) where it has none, as for Polish.
- A search page in a language finds that language's items and those of
  types that are not translatable.
- `[search] languages = { pl = "polish_ispell" }` names another
  configuration for a language.

## Costs

- **Binary:** about 1.5 MB in all: the time zone database built in (for
  hosts without one) is 230 KB, the engine's catalogues 55 KB, the
  formatting tables about 10 KB, and the rest is code.
- **Memory:** a catalogue is read the first time its language is used;
  a site in one language reads only its own (about 0.5 MB for the
  engine's English).
- **Speed:** nothing is added to the published-file path. A page rendered
  per request on a multilingual site runs the same statements as on a
  site with one language: an item's translations come with its own row.
