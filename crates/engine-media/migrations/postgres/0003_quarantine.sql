-- Visitors' uploads are held until proven clean (DECISIONS.md, "Uploads:
-- user-content origin, scans, quarantine and moderation").
--
-- `quarantine` is NULL once a file is cleared; otherwise why it is held:
-- `unscanned` (no scanner configured) or `scan_failed` (the scanner did
-- not answer). A held file is never handed out, not even to the admin.
ALTER TABLE engine_media
    ADD COLUMN quarantine text CHECK (quarantine IN ('unscanned', 'scan_failed')),
    -- `clean` when a scanner passed it; the scanner's error otherwise.
    ADD COLUMN scan_note text NOT NULL DEFAULT '' CHECK (length(scan_note) <= 300),
    -- Who released it from quarantine (NULL: the scanner, or never held).
    ADD COLUMN cleared_by bigint,
    ADD COLUMN cleared_at timestamptz;
CREATE INDEX engine_media_quarantine ON engine_media (id DESC) WHERE quarantine IS NOT NULL;
