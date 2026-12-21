-- Release the December 2026 request usage the platform's own probes spent,
-- and put back the mocks those probes failed (#1941).
--
-- Run report.sql first and read it. Deploy the registry fix before this: the
-- old probes would spend the released allowance again within days.
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
--     -f crates/mockforge-registry-server/ops/2026-12-probe-inflated-usage/reset.sql
--
-- For exactly the organizations report.sql lists, in one transaction:
--
--   1. usage_counters.requests for the period is set to 0.
--   2. free_hosted_request_periods.requests for the period, the allowance the
--      owner's organizations share, is set to 0.
--   3. Mocks marked failed with 'Service unhealthy for more than 15 minutes'
--      are active again. The registry's health checker looks at each within 30
--      seconds and fails it again, with the reason in its log, if it really is
--      not working.
--
-- Real requests from the period are released along with the probes: nothing
-- recorded which was which. That favors the customer, and only for Free usage,
-- which is not billed.
--
-- Unchanged: every other period, organizations outside the report (paid plans
-- with a live subscription, organizations with no probed mock, billing-exempt
-- organizations), egress bytes, granted requests, per-mock metrics, request
-- captures and deployment logs.
--
-- All or nothing. The audit row prevents a later run from touching new usage.
BEGIN;

CREATE TABLE IF NOT EXISTS probe_inflated_usage_repair_audit (
    period_start DATE NOT NULL,
    org_id UUID NOT NULL,
    owner_id UUID NOT NULL,
    org_requests_at_repair BIGINT NOT NULL,
    owner_requests_at_repair BIGINT NOT NULL,
    repaired_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (period_start, org_id)
);

-- The block between the markers is the one report.sql lists rows with.
CREATE TEMP TABLE probe_inflated_usage ON COMMIT DROP AS
WITH
-- affected-orgs: begin
period AS (
    SELECT DATE '2026-12-01' AS start
),
probed AS (
    -- Mocks the registry served itself, so requested through its metered route.
    SELECT hm.id, hm.org_id, hm.status, hm.error_message, hm.deleted_at, hm.deletion_requested_at
    FROM hosted_mocks hm
    WHERE hm.metadata_json->>'hosting_backend' = 'multitenant'
       OR hm.deployment_url LIKE '%/mocks/%'
       OR hm.health_check_url LIKE '%/mocks/%'
),
affected AS (
    -- Match resolve_effective_plan, including its 24h past_due grace window.
    SELECT o.id AS org_id, o.owner_id
    FROM organizations o
    WHERE NOT o.billing_exempt
      AND (
          o.plan = 'free'
          OR EXISTS (SELECT 1 FROM subscriptions s WHERE s.org_id = o.id
                     AND s.status NOT IN ('active', 'trialing', 'past_due'))
          OR EXISTS (SELECT 1 FROM subscriptions s WHERE s.org_id = o.id
                     AND s.status = 'past_due'
                     AND s.updated_at < NOW() - INTERVAL '24 hours')
      )
      AND EXISTS (SELECT 1 FROM probed WHERE probed.org_id = o.id)
),
stuck AS (
    -- Mocks the old checker failed because its own probe was refused.
    SELECT probed.id, probed.org_id
    FROM probed
    JOIN affected ON affected.org_id = probed.org_id
    WHERE probed.status = 'failed'
      AND probed.error_message = 'Service unhealthy for more than 15 minutes'
      AND EXISTS (
          SELECT 1 FROM usage_counters u
          JOIN free_hosted_request_periods p
            ON p.owner_user_id = affected.owner_id AND p.period_start = DATE '2026-12-01'
          WHERE u.org_id = probed.org_id AND u.period_start = DATE '2026-12-01'
            AND u.requests >= p.granted_requests
      )
      AND probed.deleted_at IS NULL
      AND probed.deletion_requested_at IS NULL
)
-- affected-orgs: end
SELECT affected.org_id, affected.owner_id, stuck.id AS stuck_mock_id
FROM affected
LEFT JOIN stuck ON stuck.org_id = affected.org_id
WHERE NOT EXISTS (SELECT 1 FROM probe_inflated_usage_repair_audit a
                  WHERE a.period_start = DATE '2026-12-01' AND a.org_id = affected.org_id);

INSERT INTO probe_inflated_usage_repair_audit
    (period_start, org_id, owner_id, org_requests_at_repair, owner_requests_at_repair)
SELECT DISTINCT DATE '2026-12-01', released.org_id, released.owner_id,
       COALESCE(u.requests, 0), COALESCE(p.requests, 0)
FROM probe_inflated_usage released
LEFT JOIN usage_counters u ON u.org_id = released.org_id AND u.period_start = DATE '2026-12-01'
LEFT JOIN free_hosted_request_periods p ON p.owner_user_id = released.owner_id AND p.period_start = DATE '2026-12-01'
ON CONFLICT (period_start, org_id) DO NOTHING;

UPDATE usage_counters u
SET requests = 0
FROM probe_inflated_usage released
WHERE u.org_id = released.org_id
  AND u.period_start = DATE '2026-12-01'
  AND u.requests > 0;

UPDATE free_hosted_request_periods p
SET requests = 0
FROM probe_inflated_usage released
WHERE p.owner_user_id = released.owner_id
  AND p.period_start = DATE '2026-12-01'
  AND p.requests > 0;

UPDATE hosted_mocks hm
SET status = 'active',
    error_message = NULL,
    health_status = 'unknown',
    updated_at = NOW()
FROM probe_inflated_usage released
WHERE hm.id = released.stuck_mock_id;

COMMIT;
