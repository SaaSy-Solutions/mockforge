-- A refresh token that its own rotation just revoked may be exchanged ONE
-- more time inside the reuse grace window (handlers/auth.rs, refresh_token),
-- so a reload that raced the rotation keeps its session. grace_used_at records
-- that one exchange; a second presentation is treated as token theft and
-- revokes every refresh token of the user.
--
-- token_revocations is user-scoped auth data that pre-auth flows read by
-- user, and is deliberately left without RLS (see 20250101000087), so the new
-- column needs no policy.
ALTER TABLE token_revocations ADD COLUMN IF NOT EXISTS grace_used_at TIMESTAMPTZ;
