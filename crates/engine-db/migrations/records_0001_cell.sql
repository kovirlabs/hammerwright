-- Federation-ready records (D004): the site's cell identity, UUIDv7 record
-- ids and a hybrid logical clock, shared by every site-data table. The
-- owner login runs it (migrations always do).
--
-- The cell: generated once, never changed. A restored backup is the same
-- cell; a copy that becomes a new site needs a new identity.
CREATE TABLE engine_cell (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    id uuid NOT NULL,
    -- The site's owning organisation (the key row-level security uses);
    -- NULL while the site belongs to no organisation.
    owner bigint,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- A UUIDv7 (RFC 9562) for a time: 48 bits of Unix milliseconds, version 7,
-- then random bits. PostgreSQL 18 has uuidv7(); this works from 13 on, so
-- there is one code path.
CREATE FUNCTION engine_uuidv7_at(t timestamptz) RETURNS uuid
    LANGUAGE sql VOLATILE PARALLEL SAFE
    AS $$
    SELECT encode(
        set_bit(set_bit(
            overlay(uuid_send(gen_random_uuid())
                placing substring(int8send((extract(epoch FROM t) * 1000)::bigint) FROM 3)
                FROM 1 FOR 6),
            52, 1), 53, 1),
        'hex')::uuid
$$;
CREATE FUNCTION engine_uuidv7() RETURNS uuid
    LANGUAGE sql VOLATILE PARALLEL SAFE
    AS $$ SELECT engine_uuidv7_at(clock_timestamp()) $$;

INSERT INTO engine_cell (id) VALUES (engine_uuidv7());

-- The hybrid logical clock: Unix milliseconds << 16 | a counter, in one
-- bigint that sorts in time order. The sequence holds the last value
-- issued; it is persisted (WAL-logged, never goes back after a restart or
-- crash), so the clock stays monotonic even if the wall clock steps back.
-- Most calls are one nextval; when the wall clock has passed the counter,
-- the jump forward takes a session advisory lock for a moment (never held
-- to the end of the transaction, so writers don't queue behind each other).
CREATE SEQUENCE engine_hlc_seq AS bigint MINVALUE 0 START 0;

CREATE FUNCTION engine_hlc_wall(t timestamptz) RETURNS bigint
    LANGUAGE sql IMMUTABLE PARALLEL SAFE
    AS $$ SELECT ((extract(epoch FROM t) * 1000)::bigint) << 16 $$;

-- Move the clock to at least `floor` and return the value now held.
CREATE FUNCTION engine_hlc_raise(floor bigint) RETURNS bigint
    LANGUAGE plpgsql VOLATILE
    AS $$
DECLARE
    v bigint;
BEGIN
    -- 0x686c63 = 'hlc'
    PERFORM pg_advisory_lock(6843491);
    v := nextval('engine_hlc_seq');
    IF v < floor THEN
        PERFORM setval('engine_hlc_seq', floor);
        v := floor;
    END IF;
    PERFORM pg_advisory_unlock(6843491);
    RETURN v;
END
$$;

-- The next timestamp of this cell.
CREATE FUNCTION engine_hlc() RETURNS bigint
    LANGUAGE plpgsql VOLATILE
    AS $$
DECLARE
    w bigint := engine_hlc_wall(clock_timestamp());
    v bigint := nextval('engine_hlc_seq');
BEGIN
    IF v >= w THEN
        RETURN v;
    END IF;
    RETURN engine_hlc_raise(w);
END
$$;

-- A timestamp seen from another cell: this clock moves past it, so what
-- happens here next sorts after it (the HLC receive rule).
CREATE FUNCTION engine_hlc_observe(remote bigint) RETURNS bigint
    LANGUAGE sql VOLATILE
    AS $$ SELECT engine_hlc_raise(greatest(remote + 1, engine_hlc_wall(clock_timestamp()))) $$;

-- Stamps every write of a records table: a new row gets its record id,
-- this cell as origin, the site's owner and a timestamp unless the writer
-- gave them (a sync apply will); a changed row keeps its identity and
-- origin and gets a timestamp after its last one.
CREATE FUNCTION engine_record_stamp() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    c engine_cell;
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.origin_cell IS NULL OR NEW.owner IS NULL THEN
            SELECT * INTO c FROM engine_cell;
            NEW.origin_cell := coalesce(NEW.origin_cell, c.id);
            NEW.owner := coalesce(NEW.owner, c.owner);
        END IF;
        NEW.record_id := coalesce(NEW.record_id, engine_uuidv7());
        NEW.hlc := coalesce(NEW.hlc, engine_hlc());
    ELSE
        NEW.record_id := OLD.record_id;
        NEW.origin_cell := OLD.origin_cell;
        NEW.hlc := greatest(engine_hlc(), OLD.hlc + 1);
    END IF;
    RETURN NEW;
END
$$;

-- Makes a site-data table a records table: the columns, the backfill of
-- existing rows (ids from `created`, timestamps from `updated`, both
-- column names; this cell; the site's owner), the indexes and the stamp.
-- `published` is a boolean SQL expression over the row (a generated
-- column) or NULL for a plain column defaulting to `published_default`.
-- Runs again harmlessly on a table that already has the columns.
CREATE FUNCTION engine_records_adopt(
    t regclass, created text, updated text, published text, published_default boolean
) RETURNS void
    LANGUAGE plpgsql
    AS $$
DECLARE
    n text := (SELECT relname FROM pg_class WHERE oid = t);
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = t AND attname = 'record_id'
               AND NOT attisdropped) THEN
        RETURN;
    END IF;
    EXECUTE format('ALTER TABLE %s
        ADD COLUMN record_id uuid, ADD COLUMN origin_cell uuid, ADD COLUMN hlc bigint,
        ADD COLUMN deleted boolean NOT NULL DEFAULT false, ADD COLUMN owner bigint', t);
    IF published IS NULL THEN
        EXECUTE format('ALTER TABLE %s ADD COLUMN published boolean NOT NULL DEFAULT %L',
            t, published_default);
    ELSE
        EXECUTE format('ALTER TABLE %s ADD COLUMN published boolean NOT NULL
            GENERATED ALWAYS AS (%s) STORED', t, published);
    END IF;
    -- The backfill is no change: the change log and other triggers stay quiet.
    EXECUTE format('ALTER TABLE %s DISABLE TRIGGER USER', t);
    EXECUTE format('UPDATE %s AS r SET record_id = engine_uuidv7_at(r.%I),
        hlc = engine_hlc_wall(r.%I), origin_cell = c.id, owner = c.owner
        FROM engine_cell c', t, created, updated);
    EXECUTE format('ALTER TABLE %s ENABLE TRIGGER USER', t);
    EXECUTE format('ALTER TABLE %s ALTER COLUMN record_id SET NOT NULL,
        ALTER COLUMN origin_cell SET NOT NULL, ALTER COLUMN hlc SET NOT NULL', t);
    EXECUTE format('ALTER TABLE %s ADD CONSTRAINT %I UNIQUE (record_id)', t, n || '_record_id_key');
    EXECUTE format('CREATE INDEX %I ON %s (hlc)', n || '_hlc', t);
    EXECUTE format('CREATE TRIGGER %I BEFORE INSERT OR UPDATE ON %s
        FOR EACH ROW EXECUTE FUNCTION engine_record_stamp()', n || '_stamp', t);
    -- The clock never issues a timestamp below a backfilled one.
    PERFORM engine_hlc_raise(engine_hlc_wall(clock_timestamp()));
END
$$;

-- The undo of engine_records_adopt (the down steps).
CREATE FUNCTION engine_records_drop(t regclass) RETURNS void
    LANGUAGE plpgsql
    AS $$
DECLARE
    n text := (SELECT relname FROM pg_class WHERE oid = t);
BEGIN
    EXECUTE format('DROP TRIGGER IF EXISTS %I ON %s', n || '_stamp', t);
    EXECUTE format('ALTER TABLE %s DROP COLUMN IF EXISTS record_id,
        DROP COLUMN IF EXISTS origin_cell, DROP COLUMN IF EXISTS hlc,
        DROP COLUMN IF EXISTS deleted, DROP COLUMN IF EXISTS owner,
        DROP COLUMN IF EXISTS published', t);
END
$$;

REVOKE EXECUTE ON FUNCTION engine_records_adopt(regclass, text, text, text, boolean) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION engine_records_drop(regclass) FROM PUBLIC;

-- migrate:down
DROP FUNCTION engine_records_drop(regclass);
DROP FUNCTION engine_records_adopt(regclass, text, text, text, boolean);
DROP FUNCTION engine_record_stamp();
DROP FUNCTION engine_hlc_observe(bigint);
DROP FUNCTION engine_hlc();
DROP FUNCTION engine_hlc_raise(bigint);
DROP FUNCTION engine_hlc_wall(timestamptz);
DROP SEQUENCE engine_hlc_seq;
DROP FUNCTION engine_uuidv7();
DROP FUNCTION engine_uuidv7_at(timestamptz);
DROP TABLE engine_cell;
