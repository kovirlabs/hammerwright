-- Typo tolerance: the distinct words of the indexed documents, by language
-- ('' for documents of no language), with the number of documents that have
-- each. Triggers on `engine_search` keep the numbers, in the transaction
-- that writes the document, whichever engine version writes it; a word goes
-- when its last document does, so the list never holds a word that is not
-- published now. Unlogged, like the index, and emptied with it by a crash.
CREATE UNLOGGED TABLE engine_search_words (
    locale text NOT NULL,
    word text COLLATE "C" NOT NULL,
    docs integer NOT NULL,
    PRIMARY KEY (locale, word)
) WITH (fillfactor = 80);

-- A word and the word without each one of its letters, hashed. Two words one
-- slip apart (a letter missing, added or wrong, or two swapped) share one.
CREATE FUNCTION engine_search_near(w text) RETURNS integer[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    AS $$ SELECT ARRAY(SELECT hashtext(substr(w, 1, i - 1) || substr(w, i + 1))
        FROM generate_series(1, length(w) + 1) i) $$;
CREATE INDEX engine_search_words_near ON engine_search_words
    USING gin (engine_search_near(word));

-- The words of a text as the text search parser sees them: letters only (no
-- numbers, addresses or file names), and the parts of a hyphenated word.
CREATE FUNCTION engine_search_words_of(t text) RETURNS SETOF text
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$ SELECT DISTINCT lower(token) FROM ts_parse('default', t)
        WHERE tokid IN (1, 2, 10, 11) AND length(token) BETWEEN 3 AND 40 $$;

-- Whether a document's words are counted: not those indexed before this
-- migration (the next `engine search reindex` or `engine build` writes them
-- again), nor any while `[search] typos` is off.
ALTER TABLE engine_search ADD COLUMN typos boolean NOT NULL DEFAULT false;
ALTER TABLE engine_search ALTER COLUMN typos SET DEFAULT true;

CREATE FUNCTION engine_search_count_words() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    l text[];
    w text[];
    n integer[];
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        DELETE FROM engine_search_words;
        RETURN NULL;
    ELSIF TG_OP = 'INSERT' THEN
        SELECT array_agg(x.l), array_agg(x.w), array_agg(x.n) INTO l, w, n
        FROM (SELECT COALESCE(d.locale, '') AS l, v AS w, count(*) AS n
            FROM came d, engine_search_words_of(d.title || ' ' || d.body) v
            WHERE d.typos GROUP BY 1, 2) x;
    ELSIF TG_OP = 'DELETE' THEN
        SELECT array_agg(x.l), array_agg(x.w), array_agg(x.n) INTO l, w, n
        FROM (SELECT COALESCE(d.locale, '') AS l, v AS w, -count(*) AS n
            FROM gone d, engine_search_words_of(d.title || ' ' || d.body) v
            WHERE d.typos GROUP BY 1, 2) x;
    ELSE
        -- Only what differs: a save that changes three words writes three.
        SELECT array_agg(x.l), array_agg(x.w), array_agg(x.n) INTO l, w, n
        FROM (SELECT d.l, v AS w, sum(d.n) AS n
            FROM gone o JOIN came c ON c.id = o.id
            CROSS JOIN LATERAL (VALUES
                (COALESCE(o.locale, ''), o.title || ' ' || o.body, o.typos, -1),
                (COALESCE(c.locale, ''), c.title || ' ' || c.body, c.typos, 1)) d(l, t, typos, n)
            CROSS JOIN LATERAL engine_search_words_of(d.t) v
            WHERE d.typos AND (o.title, o.body, o.locale, o.typos)
                IS DISTINCT FROM (c.title, c.body, c.locale, c.typos)
            GROUP BY 1, 2 HAVING sum(d.n) <> 0) x;
    END IF;
    IF w IS NULL THEN
        RETURN NULL;
    END IF;
    -- In one order, so that two saves never wait for each other's words.
    INSERT INTO engine_search_words AS x (locale, word, docs)
        SELECT d.l, d.w, d.n FROM unnest(l, w, n) d(l, w, n)
        ORDER BY d.l, d.w COLLATE "C"
        ON CONFLICT (locale, word) DO UPDATE SET docs = x.docs + excluded.docs;
    IF TG_OP <> 'INSERT' THEN
        DELETE FROM engine_search_words x USING unnest(l, w, n) d(l, w, n)
            WHERE d.n < 0 AND x.locale = d.l AND x.word = d.w AND x.docs <= 0;
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER engine_search_words_insert AFTER INSERT ON engine_search
    REFERENCING NEW TABLE AS came
    FOR EACH STATEMENT EXECUTE FUNCTION engine_search_count_words();
CREATE TRIGGER engine_search_words_update AFTER UPDATE ON engine_search
    REFERENCING OLD TABLE AS gone NEW TABLE AS came
    FOR EACH STATEMENT EXECUTE FUNCTION engine_search_count_words();
CREATE TRIGGER engine_search_words_delete AFTER DELETE ON engine_search
    REFERENCING OLD TABLE AS gone
    FOR EACH STATEMENT EXECUTE FUNCTION engine_search_count_words();
CREATE TRIGGER engine_search_words_truncate AFTER TRUNCATE ON engine_search
    FOR EACH STATEMENT EXECUTE FUNCTION engine_search_count_words();

-- migrate:down
DROP TRIGGER engine_search_words_truncate ON engine_search;
DROP TRIGGER engine_search_words_delete ON engine_search;
DROP TRIGGER engine_search_words_update ON engine_search;
DROP TRIGGER engine_search_words_insert ON engine_search;
DROP FUNCTION engine_search_count_words();
DROP TABLE engine_search_words;
DROP FUNCTION engine_search_words_of(text);
DROP FUNCTION engine_search_near(text);
ALTER TABLE engine_search DROP COLUMN typos;
