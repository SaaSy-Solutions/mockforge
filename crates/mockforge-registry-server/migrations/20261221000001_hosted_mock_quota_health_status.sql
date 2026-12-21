-- A refused probe is not a liveness failure (#1941).
--
-- When the registry's own health probe was answered with the org's quota 429,
-- the checker stored 'unhealthy' and failed the deployment 15 minutes later.
-- That outcome is now stored as its own state, 'quota_exhausted', which the
-- checker never escalates and the dashboard shows as an allowance problem.
ALTER TABLE hosted_mocks DROP CONSTRAINT IF EXISTS hosted_mocks_health_status_check;
ALTER TABLE hosted_mocks ADD CONSTRAINT hosted_mocks_health_status_check
    CHECK (health_status IN ('healthy', 'unhealthy', 'unknown', 'quota_exhausted'));
