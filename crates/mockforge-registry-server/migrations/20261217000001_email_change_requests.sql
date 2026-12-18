-- A pending change of a user's email address (#1904).
--
-- The email address is where password-reset links go. `PATCH /api/v1/users/me`
-- used to rewrite `users.email` on the strength of a session alone, so a
-- stolen session could move the address and then take the account over with a
-- password reset. The address now changes in two steps. The signed-in user
-- asks for the change with their password, which stores the address asked for
-- here and mails a single-use token to it. `users.email` only moves, in one
-- transaction, when that token comes back.
--
-- ── SHAPE ────────────────────────────────────────────────────────────────
--   user_id     the account, and the primary key: an account has at most one
--               pending change, so a new request retires the one before it.
--   new_email   the address asked for, trimmed and lower-cased.
--   token_hash  SHA-256 of the raw confirmation token. The raw token is never
--               stored; it exists only in the link mailed to `new_email`.
--   expires_at  one hour after the request or its last resend.
--
-- A row is deleted when the change is confirmed, when it is cancelled, and
-- when it can no longer be confirmed (expired, or another account took the
-- address in the meantime). ON DELETE CASCADE erases a pending address with
-- the account: GDPR erasure deletes the `users` row.
--
-- ── RLS ──────────────────────────────────────────────────────────────────
-- User-scoped, not tenant data, so the policy reads `app.current_user_id`
-- (the GUC migration 20250101000088 introduced for `user_public_keys`), not
-- `app.current_org_id`:
--
--   user_isolation
--       USING      (user_id = nullif(current_setting('app.current_user_id', true), '')::uuid)
--       WITH CHECK (user_id = nullif(current_setting('app.current_user_id', true), '')::uuid)
--
-- Unbound connection -> NULL -> no row matches -> zero rows / WITH CHECK
-- failure. Fail closed.
--
-- ── WHO IS AFFECTED ──────────────────────────────────────────────────────
-- Only the NOBYPASSRLS runtime role (`APP_DATABASE_URL`).
--
--   Request-path (bound):      set / read / cancel a pending change run inside
--                              `with_current_user`, bound to the signed-in
--                              user. The confirm step runs inside
--                              `with_user_context`, bound to the user the token
--                              named.
--   OWNER POOL (unbound):      `find_email_change_request_by_token`. The
--                              confirmation link is opened without a session,
--                              so there is no user to bind and the token itself
--                              names the user. This lookup produces the
--                              binding for everything after it.
--
-- The owner role (`DATABASE_URL`) MUST have BYPASSRLS, or that lookup fails
-- closed and no email change can ever be confirmed. The guard below enforces
-- that at migration time, as 20250101000086 and 20250101000088 do.
--
-- ── ROLLBACK ─────────────────────────────────────────────────────────────
-- sqlx has no down migrations. To revert, run as the table owner:
--   DROP TABLE IF EXISTS email_change_requests;
--   (the policy is dropped with the table)

DO $$
DECLARE
    r record;
BEGIN
    SELECT rolsuper, rolbypassrls INTO r FROM pg_roles WHERE rolname = current_user;
    IF NOT (r.rolsuper OR r.rolbypassrls) THEN
        RAISE EXCEPTION
            'email_change_requests (#1904): migrating role "%" has neither SUPERUSER nor BYPASSRLS. '
            'The owner pool (DATABASE_URL) must bypass RLS, or the token lookup of the confirm step '
            'fails closed and no email change can be confirmed. Run: ALTER ROLE % BYPASSRLS; then redeploy.',
            current_user, quote_ident(current_user);
    END IF;
END $$;

CREATE TABLE email_change_requests (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    new_email TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- The confirm link looks the request up by token hash without knowing the user.
CREATE UNIQUE INDEX email_change_requests_token_hash_unique ON email_change_requests(token_hash);

ALTER TABLE email_change_requests ENABLE ROW LEVEL SECURITY;
ALTER TABLE email_change_requests FORCE ROW LEVEL SECURITY;
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_policies
                   WHERE schemaname = 'public' AND tablename = 'email_change_requests' AND policyname = 'user_isolation') THEN
        CREATE POLICY user_isolation ON email_change_requests
            USING (user_id = nullif(current_setting('app.current_user_id', true), '')::uuid)
            WITH CHECK (user_id = nullif(current_setting('app.current_user_id', true), '')::uuid);
    END IF;
END $$;
