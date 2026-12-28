-- Refresh-token families and the one grace re-issue (handlers/auth.rs,
-- refresh_token; database.rs, exchange_refresh_token).
--
-- family_id    every token of one sign-in session; a rotation inherits it.
--              NULL on rows written before this migration, which are read as
--              COALESCE(family_id, jti), i.e. each its own family.
-- replaced_by  the successor a rotation created. A just-rotated token replayed
--              inside the grace window re-issues THIS successor, so a session
--              never forks into two live chains.
-- grace_used_at the one grace re-issue a rotated token gets; a second replay
--              is treated as theft and revokes every token of the user.
-- reuse_reported_at  rate-limits the security event a reused token records.
--
-- token_revocations is user-scoped auth data that pre-auth flows read by
-- user, and is deliberately left without RLS (see 20250101000087), so the new
-- columns need no policy.
ALTER TABLE token_revocations
    ADD COLUMN IF NOT EXISTS family_id VARCHAR(36),
    ADD COLUMN IF NOT EXISTS replaced_by VARCHAR(36),
    ADD COLUMN IF NOT EXISTS grace_used_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS reuse_reported_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_token_revocations_user_family
    ON token_revocations (user_id, family_id);
