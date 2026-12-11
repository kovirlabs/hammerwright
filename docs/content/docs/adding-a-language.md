+++
title = "Adding a language"
description = "How to translate the engine's own text into a new language, check it, and send it back."
weight = 31
+++

The engine's own text (the admin, account pages, forms, mail, error
pages, the built-in templates) comes from one catalogue per language,
built into the binary. English is the source; every other catalogue
translates it. This page is for anyone who wants to add a language or
improve one. For a site's own text, see [Languages](/docs/languages/).

## What ships

- **English** (`en`): complete, reviewed. The source.
- **Arabic** (`ar`): a small sample that proves right-to-left pages.
- Other catalogues in `crates/engine-core/locales/` (Spanish, French,
  Portuguese, Simplified Chinese, Swahili, Hindi and Bengali) are
  machine-drafted first passes, marked as such at the top of each file.
  They need a fluent speaker's review.
- **Polish** is not shipped. It is a test fixture
  (`crates/engine-core/src/i18n/fixtures/pl.ftl`) because its four plural
  categories exercise the plural rules.

A message missing from a language is shown in English, so a partial
catalogue is useful from its first line.

## Steps

1. **Copy the source.** Copy `crates/engine-core/locales/en.ftl` to
   `crates/engine-core/locales/<tag>.ftl`, where `<tag>` is a BCP 47 tag:
   `de`, `pt-BR`, `zh-Hant`. Translate as many messages as you like and
   delete the rest; they fall back to English.
2. **Keep the ids and variables.** Change only the text. `{ $count }`,
   `{ $name }` and the other variables stay as they are, and so do
   message references such as `{ -brand }`.
3. **Write the plurals your language has.** English has `one` and
   `other`. Your language may have more (Polish: `one`, `few`, `many`,
   `other`) or none (Chinese, Japanese: only `other`). Use the categories
   [CLDR lists for your language](https://www.unicode.org/cldr/charts/latest/supplemental/language_plural_rules.html),
   keep the default variant (`*[other]`), and add exact numbers such as
   `[0]` where a sentence reads better:

   ```fluent
   search-results =
       { $count ->
           [0] Nothing found for “{ $query }”
          *[other] { $count } results for “{ $query }”
       }
   ```

4. **Register the file.** Add a line to `ENGINE_CATALOGUES` in
   `crates/engine-core/src/i18n/mod.rs` (the list is sorted by tag). If
   the catalogue is not yet reviewed, add the tag to `MACHINE_DRAFTED`
   in the same file and put the "machine-drafted first pass" header from
   the other files at the top of yours.
5. **Check the language's rules and formats.** If `engine doctor` says
   your language has no plural rules, add them to
   `crates/engine-core/src/i18n/plural.rs`. If it says your language uses
   English formats, add an entry for dates, numbers and money to
   `crates/engine-core/src/i18n/data.rs`, taken from CLDR (the list there
   is sorted by tag, and a test checks it). Right-to-left languages set
   `rtl: true`; pages then get `dir="rtl"`. Take the digits CLDR gives as
   the language's default numbering system (`digits`: Bengali writes
   `০-৯`, Hindi `0-9`), and its grouping: `group2: 2` for the Indian
   lakh/crore grouping (`#,##,##0`: `12,34,567`), else 3. Add a test with
   a seven-digit number, a price and a long date, and test the plural
   rule with 0, 0.5, 1, 2 and 21.
6. **Bring the list of gaps up to date.** Run:

   ```sh
   HAMMERWRIGHT_BLESS=1 cargo test -p engine-core --lib i18n
   ```

   This writes `crates/engine-core/locales/untranslated.txt`: every
   English message each catalogue lacks. Commit it with your catalogue.
7. **Check.** `cargo test -p engine-core --lib i18n` parses every
   catalogue, refuses parse errors, and checks `untranslated.txt`. Then
   look at the admin in your language: sign in, follow the language
   switcher (or open `/_engine/lang/?set=<tag>&next=/admin/`), and read
   the screens you translated. Add the tag to the language loop in
   `scripts/check-a11y.sh`: it runs axe over the admin in each language
   and fails a page wider than a 360 px phone screen (longer words,
   taller scripts). Pages use the phone's own fonts; ship no web fonts.

## How gaps are caught

- **In CI:** the tests fail when English gains a message (or a
  catalogue loses one) and `untranslated.txt` is not updated. Nothing
  goes missing silently: each gap is either translated or written down.
- **On a running site:** `engine doctor` lists each language's missing
  messages and any catalogue problems (a parse error, with file and
  line).
- **When serving:** a missing message is answered in English. A broken
  message is left out and reported; the rest of the catalogue is used,
  and pages keep being served.

## Reviewing a machine-drafted catalogue

Read the catalogue against the English one, fix what reads wrong, and
check the plurals with real numbers (1, 2, 5, 21, 0). When a fluent
speaker has reviewed the whole file, remove its header and its tag from
`MACHINE_DRAFTED`.

## Sending it back

Open a pull request with the catalogue, `untranslated.txt` and any
plural rules or formats you added. Say which language you speak and how
much of the catalogue you reviewed.
