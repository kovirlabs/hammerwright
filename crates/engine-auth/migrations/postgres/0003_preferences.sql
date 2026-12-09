-- Internationalisation: an account's language and time zone, chosen in its
-- profile. Set at sign-in as the visitor's choice (a cookie), so the
-- engine's pages, mail and times follow it. NULL: the site's default.
ALTER TABLE engine_users ADD COLUMN locale text;
ALTER TABLE engine_users ADD COLUMN time_zone text;
