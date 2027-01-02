+++
title = "Search"
description = "Full-text search on PostgreSQL, results without JavaScript, the Listings components, and Pagefind for static sites."
weight = 17
+++

## On a site with a server

The `search` feature (in the `cms` and `app` presets) keeps a full-text index
of every *published* item: its title, its text (text and Markdown fields as
plain text, text inside blocks, term names) and its URL.

The index is a generated `tsvector` (titles weigh more than bodies) with a
GIN index; queries go through `websearch_to_tsquery`, so quotes, `or` and
`-word` work as people expect. `[search] language` picks the text search
configuration (`english` by default, `simple` for none). The index is an
*unlogged* table: it is derived from the content, so writing it costs no
write-ahead log and never waits for the disk. PostgreSQL empties unlogged
tables after a crash or failover (and standbys do not have them); `engine
serve` notices an empty index at start and within a minute and rebuilds it,
and a full reindex only writes the documents that changed.

```toml
[search]
language = "english"
path = "/search/"      # where search_box sends visitors
exclude = ["page"]     # types to leave out
```

`engine serve` updates the index from the same change feed that drives
publishing (edits in the admin, the API, the command line or SQL); `engine
build` and `engine search reindex` rebuild it whole. `engine search query
"iron gates"` tries a query from the command line and says why each result
ranks where it does.

A search page is a `request` route, so it works without JavaScript:

```toml
[[routes]]
path = "/search/"
template = "search.html"
mode = "request"
```

```jinja
{{ component("search_box", value=request.args.q) }}
{{ component("search_results", type="article", per_page=10) }}
```

`search_results` shows the hits with extracts around the matching words
(escaped, with `<mark>`), and page links. For your own markup,
`search(q, type=none, limit=10, page=1, filters=none, exact=none)` returns
`query`, `total`, `page`, `pages`, `hits` (`title`, `url`, `snippet`, `type`,
`id`, `published_at`), `facets`, and `typed` and `exact_href` when a typo was
corrected (both below). `query_label` and `typed_label` are the same words
escaped, with places to break a long one on a phone.

### Facets: filtering the results

```toml
[search]
facets = ["topics", "level"]   # vocabularies and choice (select) fields, at most 8
```

Then run `engine search reindex` once: the index keeps each document's
values, so it has to be written again whenever this list changes. A name
that is neither a vocabulary nor a `select` field of an indexed type stops
the site with a message, and so do `q`, `page` and
`exact`, which the page uses itself.

`search_results` then shows, per facet, links with the number of results each
value has. They are plain links (`/search/?q=iron&topics=forging`), so they
work without JavaScript, can be shared, and keep the query, the other facets'
choices and the page's language. One value can be chosen per facet; a facet's
own numbers ignore its own choice, so they say what choosing another value
would show. At most 30 values are listed per facet, those with the most
results first (choice fields in the order of their options).

Names and values in the address that are not the site's are ignored: a
filter must name a configured facet, and its value must be one of the field's
options or a term some published item has. Results and counts only ever come
from published items, in the page's language on a multilingual site.

For your own markup, pass `filters=request.args` to `search()`. Each of
`facets` has `name`, `label`, `selected`, `clear_href` and `values` (`value`,
`label`, `count`, `selected`, `href`; write `facet["values"]`), and the
result's `href` is the address of this search, to which `&page=2` can be
added.

### Synonyms

```toml
[search.synonyms]
en = [
  "sofa, couch, settee",              # each finds the others
  "laptop => notebook, ultrabook",    # one way: notebook does not find laptop
  "nyc, new york",
]
```

One list per language of the site. Synonyms are applied to the query and not
to the index, so a changed list needs no reindex. Words are recognised by
their stem (`sofas` has the synonyms of `sofa`), a synonym of several words
is searched for as a phrase, and the extracts mark the synonym that matched.
A word in quotes means that word and `-word` excludes that word: neither is
widened. Limits: 1000 entries per language, 20 terms per entry, 4 words or 60
characters per term, and 32 synonyms added to one query (the words after that
are searched for as typed).

### Typos

A query that finds nothing is tried once more with its misspelt words
corrected: `/search/?q=wruoght` shows the results for "wrought", says
"Showing results for “wrought”" and links to a search for exactly what was
typed (`&exact=1`). It works without JavaScript, and chosen filters stay.

```toml
[search]
typos = false    # never correct; the default is true
```

- A query that finds something is never changed, and runs the same
  statements as with `typos` off.
- Never changed: words in quotes, `-word`, numbers and words with digits,
  words shorter than four letters, words in Chinese characters or kana, words
  with a synonym, and words some published item has.
- A word is replaced by a published word one slip away: a letter missing,
  added or wrong, or two neighbours swapped. In words of eight letters or
  more, one letter missing and another one too many are corrected too. Of several, the one with the
  fewest slips, then the same first letter, then in the most items is taken.
- At most five words of a query are looked up, and 50 near words for each.
  When the corrected query finds nothing either, the page says that nothing
  was found for what was typed.

The suggestions come from a list of the words of the *published* items, per
language, kept in PostgreSQL. It changes in the same transaction as the
index, so a draft's words are never in it and an unpublished item's words
leave with it. It needs no PostgreSQL extension and no special rights.

**Upgrading:** a site that was indexed before this version gets its words
from the next `engine search reindex` or `engine build`; until then, only
items saved for the first time since are in the list. The same holds after
turning `typos` on again, because no words are kept while it is off. `engine
doctor` shows how many words are known and whether a reindex is due.

### What ranks higher

```toml
[search.relevance]
title = 1.0              # weight of a match in the title, 0 to 1
body = 0.4               # ...and in the text
newer = 0.0              # what a brand new item gains: 0 (off) to 10; 1 doubles its rank
newer_half_life = 180    # days after which that gain has halved

[search.relevance.types]
guide = 2.0              # multiplies the rank of a type's items, 0.1 to 10
```

These are the defaults (no type is boosted), and they give PostgreSQL's own
order. Changing them needs no reindex. To see their effect:

```text
$ engine search query iron --filter topics=materials
1 result(s) for "iron"
searched for: 'iron'
   0.696  article #2  /articles/why-wrought-iron-lasts/  Why wrought iron lasts
          words 0.696 (title alone 0.608, text alone 0.270) x type 1.00 x newer 1.00
Topics (topics):
       1  materials  Materials  (chosen)
```

`--locale pl` searches as a page in that language does. When a typo was
corrected, the first line says so: `nothing for "wruoght"; corrected to
"wrought"`.

**What a search costs (PostgreSQL).** One statement per page of results:
PostgreSQL finds the matches (through the GIN index when the words are
selective, by scanning when most documents match), ranks every match with
`ts_rank`, counts them in the same pass (a window count, so the total needs
no second scan) and returns the page's rows with their text. The engine
then cuts the extracts itself: the query's words come back as PostgreSQL
normalised them, and a word of the text is marked when its Snowball stem
(the algorithm of PostgreSQL's built-in configurations) is one of them. Up
to two extracts of at most 24 words, joined by ` … `, as `ts_headline`
made them. This replaced `ts_headline`, which parses and stems each
document again (about 0.45 ms per 2.6 KB article on one core). It applies
to `simple` and the Snowball configurations (`english`, `french`, `german`,
`spanish`, `russian` and the other built-in ones); a custom configuration
(a thesaurus, `hunspell`, `unaccent`) keeps `ts_headline`, still only for
the page's rows. A test compares the engine's marks with `ts_headline`'s
on stemmed forms, hyphenated words, numbers, addresses and accented words;
they agree, except that the engine leaves words the query excludes
(`-railings`) unmarked where `ts_headline` marks them, and marks a phrase's
words (`"iron gate"`) wherever they occur. Each document's
`tsvector` is kept in its row rather than in TOAST storage, because ranking
reads it for every match.

A search with facets, a synonym or relevance settings runs one extended
statement instead, still one round trip per page; a site that sets none of
them runs the statement above, unchanged. Medians on 10,000 documents of 200
words, measured in PostgreSQL by `scripts/check-queries.sh` on a busy 24-core
machine:

| Search | 100 matches | 10,000 matches |
| --- | --- | --- |
| without any of the settings (as before) | 1.0 ms | 121 ms |
| extended statement, no facets | 1.9 ms | 146 ms |
| two facets | 2.2 ms | 158 ms |
| two facets, one chosen | 2.3 ms | 135 ms |

Nearly all the time of a search that matches every document is the ranking.

**What typo tolerance costs.** A search with hits: nothing. One without
hits looks up its unknown words, then runs the search again if one was
corrected: with 50,000 words known, 0.1 ms for the search that found nothing
and 0.4 ms for the look-up, of one word or of five (the same script and
machine). Saving a document also counts its words: writing 2,000 new
documents of 200 words, which together brought in all 50,000, took 6.5 s
instead of 2.4 s, so about 2 ms per document at worst. Later saves write only
the words that changed. The index for near words takes about 450 bytes per
word.

## Listings components

| Component | Shows |
| --- | --- |
| `content_list` | items of a type as cards or a list (`type`, `limit`, `order`, `term`, `style`) |
| `filtered_list` | items with links to filter by a vocabulary's terms; on a request route the filter is `?term=`, on published pages the links go to the term pages |
| `tag_cloud` | a vocabulary's terms with their counts and a `data-weight` of 1 to 5 |
| `related_items` | items of the same type sharing the most terms with this one |
| `search_box` | a GET form to the search page |
| `search_results` | the results for `?q=` |
| `pagefind_search` | Pagefind's search box for static sites (below) |

They come with `content` (and `search` for the last three) and need no
JavaScript, except `pagefind_search`. The template functions behind them,
`term_counts(vocabulary)` and `related_items(type, id, limit=3)`, are there
for your own markup too.

## On a static site: Pagefind

A site without a server has no database to search. Set

```toml
[search]
pagefind = true
```

and `engine build` runs [Pagefind](https://pagefind.app/) over the built
site, which writes a static index to `public/pagefind/`, searched in the
browser. Put `{{ component("pagefind_search") }}` on a page. This needs
JavaScript in the visitor's browser; the component says so to those
without it.

Pagefind is a separate program and is not built into the engine (it would
add its whole indexer to every build for one optional step). `engine build`
looks for, in order: `HAMMERWRIGHT_PAGEFIND` (a command line), `pagefind` on
`PATH`, or `npx` (it then runs the pinned `pagefind@1.5.2`). Without any of
them the build stops with a message saying how to install it.
