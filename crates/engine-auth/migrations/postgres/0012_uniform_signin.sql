-- Hammerwright `auth` v0.1: an emailed sign-in is stored the same way for
-- every address asked for, so wrong codes cost and count the same whether
-- or not the address has an account. Without one (or before the account
-- is looked up) `user_id` is null and both hashes are random bytes: no
-- link and no code matches.

ALTER TABLE engine_email_signins ALTER COLUMN user_id DROP NOT NULL;
-- The address asked for: wrong codes count against it.
ALTER TABLE engine_email_signins ADD COLUMN email text NOT NULL DEFAULT '';
UPDATE engine_email_signins s SET email = u.email FROM engine_users u WHERE u.id = s.user_id;
