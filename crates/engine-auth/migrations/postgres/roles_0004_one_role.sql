-- One role per account (D039). Each role a person holds is its own
-- account, with its own email address and passkeys; every pair of roles
-- is refused from now on. An account that holds several chooses one on
-- its next admin visit (the R14 `choose` flag); until then it has only
-- the rights of its lowest role.
UPDATE engine_user_roles SET choose = true
WHERE user_id IN (
    SELECT user_id FROM engine_user_roles GROUP BY user_id HAVING count(*) > 1
);
