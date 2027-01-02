//! The `search` feature's statements (see `engine_db::sql`). `$1` is the
//! text search configuration.

engine_db::statements! {
    UPSERT = "INSERT INTO engine_search
                (content_type, item_id, title, body, path, published_at, updated_at, lang, locale,
                 facets, typos)
            VALUES ($2, $3, $4, $5, $6, $7, $8, $1::regconfig, $9,
                    string_to_array(NULLIF($10, ''), chr(31)), $11)
            ON CONFLICT (content_type, item_id) DO UPDATE SET
                title = excluded.title, body = excluded.body, path = excluded.path,
                published_at = excluded.published_at, updated_at = excluded.updated_at,
                lang = excluded.lang, locale = excluded.locale, facets = excluded.facets,
                typos = excluded.typos";
    // A whole reindex: every document in one statement (parallel
    // arrays), and a row is written only when it differs from what the
    // index holds, so rebuilding a current index writes nothing.
    // Each document with its own text search configuration and language
    // ($1 and $9: arrays like the rest).
    BULK_UPSERT = "INSERT INTO engine_search
                (content_type, item_id, title, body, path, published_at, updated_at, lang, locale,
                 facets, typos)
            SELECT t, i, ti, b, NULLIF(p, ''), CAST(NULLIF(pa, '') AS TIMESTAMPTZ),
                   CAST($8 AS TIMESTAMPTZ), CAST(l AS regconfig), NULLIF(lo, ''),
                   string_to_array(NULLIF(fa, ''), chr(31)), $11
            FROM unnest(CAST($2 AS TEXT[]), CAST($3 AS BIGINT[]), CAST($4 AS TEXT[]),
                        CAST($5 AS TEXT[]), CAST($6 AS TEXT[]), CAST($7 AS TEXT[]),
                        CAST($1 AS TEXT[]), CAST($9 AS TEXT[]),
                        CAST($10 AS TEXT[]))
                 AS x(t, i, ti, b, p, pa, l, lo, fa)
            ON CONFLICT (content_type, item_id) DO UPDATE SET
                title = excluded.title, body = excluded.body, path = excluded.path,
                published_at = excluded.published_at, updated_at = excluded.updated_at,
                lang = excluded.lang, locale = excluded.locale, facets = excluded.facets,
                typos = excluded.typos
            WHERE (engine_search.title, engine_search.body, engine_search.path,
                   engine_search.published_at, engine_search.lang, engine_search.locale,
                   engine_search.facets, engine_search.typos)
                IS DISTINCT FROM (excluded.title, excluded.body, excluded.path,
                   excluded.published_at, excluded.lang, excluded.locale, excluded.facets,
                   excluded.typos)";
    // ...and the documents of items that are gone or no longer published.
    PRUNE = "DELETE FROM engine_search s WHERE NOT EXISTS (
                SELECT 1 FROM unnest(CAST($1 AS TEXT[]), CAST($2 AS BIGINT[])) AS x(t, i)
                WHERE x.t = s.content_type AND x.i = s.item_id)";
    ANY_DOCS = "SELECT EXISTS (SELECT 1 FROM engine_search)";
    REMOVE = "DELETE FROM engine_search WHERE content_type = $1 AND item_id = $2";
    COUNT_DOCS = "SELECT count(*) FROM engine_search";
    // Postgres, one round trip per page of results: the matches ranked,
    // their number (a window count over the same scan: ranking already
    // visits every match, so the total costs no second scan), and for the
    // page's rows only their text and the query's lexemes, from which the
    // engine cuts the snippets (`snippet.rs`; `ts_headline` parses and
    // stems each document again, ten times the cost of the rest). The
    // ranking carries narrow rows (id, rank) through the window and the
    // sort; the text is read for the page's rows only, by primary key.
    PAGE = "SELECT s.content_type, s.item_id, s.title, s.path, s.published_at,
                s.body AS snippet, r.rank, r.total, r.lexemes
            FROM (SELECT s.id, s.published_at, ts_rank(s.tsv, q)::float8 AS rank,
                    count(*) OVER () AS total, q::text AS lexemes
                FROM engine_search s, websearch_to_tsquery($1::regconfig, $2) q
                WHERE s.tsv @@ q AND ($3::text IS NULL OR s.content_type = $3)
                ORDER BY rank DESC, s.published_at DESC NULLS LAST, s.id DESC
                LIMIT $4 OFFSET $5) r
            JOIN engine_search s ON s.id = r.id
            ORDER BY r.rank DESC, r.published_at DESC NULLS LAST, r.id DESC";
    // The same with `ts_headline`, for text search configurations the
    // engine has no stemmer for (only for the page's rows, as above).
    PAGE_HEADLINE = "SELECT s.content_type, s.item_id, s.title, s.path, s.published_at,
                ts_headline($1::regconfig, s.body, websearch_to_tsquery($1::regconfig, $2),
                    'MaxFragments=2, MaxWords=24, MinWords=10, FragmentDelimiter= … , StartSel='
                    || chr(1) || ', StopSel=' || chr(2)) AS snippet,
                r.rank, r.total, ''::text AS lexemes
            FROM (SELECT s.id, s.published_at, ts_rank(s.tsv, q)::float8 AS rank,
                    count(*) OVER () AS total
                FROM engine_search s, websearch_to_tsquery($1::regconfig, $2) q
                WHERE s.tsv @@ q AND ($3::text IS NULL OR s.content_type = $3)
                ORDER BY rank DESC, s.published_at DESC NULLS LAST, s.id DESC
                LIMIT $4 OFFSET $5) r
            JOIN engine_search s ON s.id = r.id
            ORDER BY r.rank DESC, r.published_at DESC NULLS LAST, r.id DESC";
    COUNT = "SELECT count(*) FROM engine_search s, websearch_to_tsquery($1::regconfig, $2) q
            WHERE s.tsv @@ q AND ($3::text IS NULL OR s.content_type = $3)";
    // A multilingual site's search in one language ($6): its documents and
    // those of no language; otherwise the same as PAGE and PAGE_HEADLINE.
    PAGE_LOCALE = "SELECT s.content_type, s.item_id, s.title, s.path, s.published_at,
                s.body AS snippet, r.rank, r.total, r.lexemes
            FROM (SELECT s.id, s.published_at, ts_rank(s.tsv, q)::float8 AS rank,
                    count(*) OVER () AS total, q::text AS lexemes
                FROM engine_search s, websearch_to_tsquery($1::regconfig, $2) q
                WHERE s.tsv @@ q AND ($3::text IS NULL OR s.content_type = $3)
                  AND (s.locale = $6 OR s.locale IS NULL)
                ORDER BY rank DESC, s.published_at DESC NULLS LAST, s.id DESC
                LIMIT $4 OFFSET $5) r
            JOIN engine_search s ON s.id = r.id
            ORDER BY r.rank DESC, r.published_at DESC NULLS LAST, r.id DESC";
    PAGE_HEADLINE_LOCALE = "SELECT s.content_type, s.item_id, s.title, s.path, s.published_at,
                ts_headline($1::regconfig, s.body, websearch_to_tsquery($1::regconfig, $2),
                    'MaxFragments=2, MaxWords=24, MinWords=10, FragmentDelimiter= … , StartSel='
                    || chr(1) || ', StopSel=' || chr(2)) AS snippet,
                r.rank, r.total, ''::text AS lexemes
            FROM (SELECT s.id, s.published_at, ts_rank(s.tsv, q)::float8 AS rank,
                    count(*) OVER () AS total
                FROM engine_search s, websearch_to_tsquery($1::regconfig, $2) q
                WHERE s.tsv @@ q AND ($3::text IS NULL OR s.content_type = $3)
                  AND (s.locale = $6 OR s.locale IS NULL)
                ORDER BY rank DESC, s.published_at DESC NULLS LAST, s.id DESC
                LIMIT $4 OFFSET $5) r
            JOIN engine_search s ON s.id = r.id
            ORDER BY r.rank DESC, r.published_at DESC NULLS LAST, r.id DESC";
    COUNT_LOCALE = "SELECT count(*) FROM engine_search s, websearch_to_tsquery($1::regconfig, $2) q
            WHERE s.tsv @@ q AND ($3::text IS NULL OR s.content_type = $3)
              AND (s.locale = $4 OR s.locale IS NULL)";
    // A page of results for a site with facets, relevance settings or a
    // synonym in the query; the statements above answer everyone else. Still
    // one round trip, and always at least one row, so the total and the
    // facets arrive on a page without hits too.
    //   $1 configuration, $2 the query, $3 type, $4 limit, $5 offset,
    //   $6 language (NULL: the site has one), $7 the query with synonyms as
    //   `to_tsquery` text (NULL: none applied), $8 whether `ts_headline`
    //   cuts the snippet, $9 weights {D,C,B,A}, $10/$11 boosted types and
    //   their factors, $12/$13 the boost of a new item and the days that
    //   halve it, $14 facets, $15 those of them that are vocabularies,
    //   $16 filters by choice fields (checked), $17 by terms (used when a
    //   published document has the term), $18 values per facet.
    // `m` holds the narrow rows of every match that passes all filters
    // (`missing` empty) or all but one: the latter count for that filter's
    // own facet, whose numbers say what choosing another value would show.
    // Half-lives are capped because power() raises an error on underflow.
    PAGE_TUNED = "WITH q AS MATERIALIZED (
                SELECT CASE WHEN $7::text IS NULL THEN websearch_to_tsquery($1::regconfig, $2)
                    ELSE to_tsquery($1::regconfig, $7) END AS q),
            k AS MATERIALIZED (
                SELECT ARRAY(SELECT v FROM unnest($16::text[]) v
                    UNION ALL
                    SELECT v FROM unnest($17::text[]) v
                    WHERE EXISTS (SELECT 1 FROM engine_search e WHERE e.facets @> ARRAY[v])
                ) AS want),
            m AS MATERIALIZED (
                SELECT s.id, s.published_at, s.facets, x.missing,
                    CASE WHEN cardinality(x.missing) = 0 THEN
                        ts_rank($9::text[]::real[], s.tsv, (SELECT q FROM q))::float8
                        * COALESCE(b.factor, 1)
                        * CASE WHEN $12::float8 > 0 AND s.published_at IS NOT NULL
                            THEN 1 + $12 * power(0.5::float8, LEAST(1000, GREATEST(0,
                                extract(epoch FROM now() - s.published_at)::float8
                                / 86400 / $13::float8)))
                            ELSE 1 END
                    END AS rank
                FROM engine_search s
                CROSS JOIN LATERAL (SELECT CASE WHEN (SELECT want FROM k) = '{}'::text[]
                    THEN '{}'::text[]
                    ELSE ARRAY(SELECT w FROM unnest((SELECT want FROM k)) w
                        WHERE (s.facets @> ARRAY[w]) IS NOT TRUE) END AS missing OFFSET 0) x
                LEFT JOIN unnest($10::text[], $11::text[]::float8[]) b(name, factor)
                    ON b.name = s.content_type
                WHERE s.tsv @@ (SELECT q FROM q)
                  AND ($3::text IS NULL OR s.content_type = $3)
                  AND ($6::text IS NULL OR s.locale = $6 OR s.locale IS NULL)
                  AND cardinality(x.missing) <= 1),
            r AS (
                SELECT id, rank, row_number() OVER (
                    ORDER BY rank DESC, published_at DESC NULLS LAST, id DESC) AS n
                FROM m WHERE cardinality(missing) = 0
                ORDER BY n LIMIT $4 OFFSET $5),
            f AS (
                SELECT split_part(token, ':', 1) AS facet,
                    substr(token, strpos(token, ':') + 1) AS value,
                    sum(n)::bigint AS n, bool_or(chosen) AS chosen
                FROM (SELECT v AS token, count(*) AS n, false AS chosen
                        FROM m, unnest(m.facets) v
                        WHERE cardinality(m.missing) = 0
                           OR split_part(v, ':', 1) = split_part(m.missing[1], ':', 1)
                        GROUP BY v
                    UNION ALL
                    SELECT v, 0, true FROM k, unnest(k.want) v) c
                GROUP BY token),
            l AS (
                SELECT f.facet, f.value, COALESCE(t.name, f.value) AS label, f.n, f.chosen,
                    row_number() OVER (PARTITION BY f.facet
                        ORDER BY f.chosen DESC, f.n DESC, COALESCE(t.name, f.value), f.value) AS o
                FROM f LEFT JOIN engine_terms t ON f.facet = ANY($15::text[])
                    AND t.vocabulary = f.facet AND t.slug = f.value
                WHERE f.facet = ANY($14::text[])
                  AND (t.id IS NOT NULL OR f.facet <> ALL($15::text[])))
            SELECT (SELECT count(*) FROM m WHERE cardinality(missing) = 0) AS total,
                CASE WHEN r.n IS NULL OR r.n = $5 + 1 THEN (SELECT q::text FROM q) END AS lexemes,
                CASE WHEN r.n IS NULL OR r.n = $5 + 1 THEN
                    (SELECT json_agg(json_build_array(facet, value, label, n, chosen)
                        ORDER BY n DESC, label, value) FROM l WHERE o <= $18) END AS facets,
                s.content_type, s.item_id, s.title, s.path, s.published_at, r.rank,
                CASE WHEN $8 THEN ts_headline($1::regconfig, s.body, (SELECT q FROM q),
                    'MaxFragments=2, MaxWords=24, MinWords=10, FragmentDelimiter= … , StartSel='
                    || chr(1) || ', StopSel=' || chr(2)) ELSE s.body END AS snippet
            FROM (SELECT 1) one
            LEFT JOIN (r JOIN engine_search s ON s.id = r.id) ON true
            ORDER BY r.n";
    // Why hits rank where they do (`engine search query`): the parts of
    // `PAGE_TUNED`'s rank for some documents ($3 types, $4 ids).
    WHY = "SELECT s.content_type, s.item_id,
                ts_rank($5::text[]::real[], s.tsv, q.q)::float8 AS words,
                ts_rank(ARRAY[0, 0, 0, ($5::text[])[4]::real], s.tsv, q.q)::float8 AS title,
                ts_rank(ARRAY[0, 0, ($5::text[])[3]::real, 0], s.tsv, q.q)::float8 AS body,
                COALESCE(b.factor, 1) AS type_boost,
                CASE WHEN $8::float8 > 0 AND s.published_at IS NOT NULL
                    THEN 1 + $8 * power(0.5::float8, LEAST(1000, GREATEST(0,
                        extract(epoch FROM now() - s.published_at)::float8 / 86400 / $9::float8)))
                    ELSE 1 END AS newer,
                q.q::text AS query
            FROM unnest($3::text[], $4::bigint[]) AS h(t, i)
            JOIN engine_search s ON s.content_type = h.t AND s.item_id = h.i
            CROSS JOIN (SELECT CASE WHEN $10::text IS NULL
                    THEN websearch_to_tsquery($1::regconfig, $2)
                    ELSE to_tsquery($1::regconfig, $10) END AS q) q
            LEFT JOIN unnest($6::text[], $7::text[]::float8[]) b(name, factor)
                ON b.name = s.content_type";
    // Typo tolerance (`typos.rs`), run only after a query found nothing:
    // for each word of $2 that no document has ($1 configuration, $3
    // language) and that is no stop word, the published words that share
    // the word itself or all but one letter, at most $4.
    NEAR = "SELECT t.n, c.word, c.docs
            FROM unnest($2::text[]) WITH ORDINALITY t(word, n)
            CROSS JOIN LATERAL (
                SELECT websearch_to_tsquery($1::regconfig, t.word) AS q OFFSET 0) q
            CROSS JOIN LATERAL (
                SELECT w.word, sum(w.docs)::bigint AS docs FROM engine_search_words w
                WHERE engine_search_near(w.word) && engine_search_near(t.word)
                  AND ($3::text IS NULL OR w.locale IN ($3, ''))
                GROUP BY w.word ORDER BY docs DESC, w.word LIMIT $4) c
            WHERE numnode(q.q) > 0 AND NOT EXISTS (
                SELECT 1 FROM engine_search s WHERE s.tsv @@ q.q
                  AND ($3::text IS NULL OR s.locale = $3 OR s.locale IS NULL))";
    // `engine doctor`: the words, and the documents whose words are not
    // counted (indexed before migration 0006, or with `typos` off).
    WORDS = "SELECT (SELECT count(*) FROM engine_search_words),
                (SELECT count(*) FROM engine_search WHERE NOT typos)";
    // One document's write holds the lock with others of its kind; a whole
    // reindex alone, as its two statements take words in two rounds and
    // could otherwise wait for a save that waits for them.
    LOCK_ONE = "SELECT pg_advisory_xact_lock_shared(hashtextextended('engine_search', 0))";
    LOCK_ALL = "SELECT pg_advisory_xact_lock(hashtextextended('engine_search', 0))";
    TS_CONFIGS = "SELECT cfgname::text FROM pg_ts_config";
}
