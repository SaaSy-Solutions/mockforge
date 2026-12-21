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
--   1. usage_counters.requests for the period drops by what it was at the
--      start of the run (so to 0, keeping anything recorded during the run).
--   2. free_hosted_request_periods.requests for the period, the allowance the
--      owner's organizations share, drops the same way.
--   3. Mocks marked failed with 'Service unhealthy for more than 15 minutes'
--      are active again, if they still have reserved capacity. The registry's
--      health checker probes each within 30 seconds, marks it unhealthy if it
--      really is not working, and fails it again after 15 minutes, with the
--      reason in its log.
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
-- All or nothing, and once per period: the first run records itself in
-- probe_inflated_usage_repair_runs, and any later run for December 2026
-- changes nothing. An organization that only became Free, or only started,
-- after the first run keeps its usage, which is real by then.
BEGIN;

CREATE TABLE IF NOT EXISTS probe_inflated_usage_repair_runs (
    period_start DATE PRIMARY KEY,
    ran_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
-- A concurrent second run blocks on this key until the first commits, then
-- inserts nothing.
CREATE TEMP TABLE probe_inflated_this_run ON COMMIT DROP AS
WITH claimed AS (
    INSERT INTO probe_inflated_usage_repair_runs (period_start)
    VALUES (DATE '2026-12-01')
    ON CONFLICT (period_start) DO NOTHING
    RETURNING period_start
)
SELECT period_start FROM claimed;

CREATE TABLE IF NOT EXISTS probe_inflated_usage_repair_audit (
    period_start DATE NOT NULL,
    org_id UUID NOT NULL,
    owner_id UUID NOT NULL,
    org_requests_at_repair BIGINT NOT NULL,
    repaired_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (period_start, org_id)
);
CREATE TABLE IF NOT EXISTS probe_inflated_usage_owner_repair_audit (
    period_start DATE NOT NULL,
    owner_id UUID NOT NULL,
    requests_at_repair BIGINT NOT NULL,
    repaired_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (period_start, owner_id)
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
    SELECT hm.id, hm.org_id, hm.status, hm.error_message, hm.deleted_at, hm.deletion_requested_at,
           hm.capacity_reserved
    FROM hosted_mocks hm
    WHERE hm.metadata_json->>'hosting_backend' = 'multitenant'
       OR hm.deployment_url LIKE '%/mocks/%'
       OR hm.health_check_url LIKE '%/mocks/%'
),
affected AS (
    -- Match resolve_effective_plan: Free stays Free; paid plans without a
    -- subscription stay paid; active/trialing and in-grace past_due stay paid.
    SELECT o.id AS org_id, o.owner_id
    FROM organizations o
    WHERE NOT o.billing_exempt
      AND (
          o.plan = 'free'
          OR (EXISTS (SELECT 1 FROM subscriptions s WHERE s.org_id = o.id)
              AND NOT EXISTS (
                  SELECT 1 FROM subscriptions s
                  WHERE s.org_id = o.id
                    AND (s.status IN ('active', 'trialing')
                         OR (s.status = 'past_due' AND s.updated_at >= NOW() - INTERVAL '24 hours'))
              ))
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
          SELECT 1 FROM deployment_logs l
          WHERE l.hosted_mock_id = probed.id
            AND l.created_at >= TIMESTAMPTZ '2026-12-01 00:00:00+00'
            -- The exact text the old checker logged (health_check.rs before #1941).
            -- The new checker's "after being unhealthy" message is a real
            -- failure after the fix and must stay failed.
            AND l.message LIKE '%Service marked as failed due to prolonged unhealthy status%'
      )
      AND EXISTS (
          SELECT 1 FROM usage_counters u
          JOIN free_hosted_request_periods p
            ON p.owner_user_id = affected.owner_id AND p.period_start = DATE '2026-12-01'
          WHERE u.org_id = probed.org_id AND u.period_start = DATE '2026-12-01'
            AND u.requests >= p.granted_requests
      )
      AND probed.deleted_at IS NULL
      AND probed.deletion_requested_at IS NULL
      -- Without reserved capacity it would sit active, refusing requests.
      AND probed.capacity_reserved
)
-- affected-orgs: end
SELECT affected.org_id, affected.owner_id, stuck.id AS stuck_mock_id
FROM affected
LEFT JOIN stuck ON stuck.org_id = affected.org_id
WHERE EXISTS (SELECT 1 FROM probe_inflated_this_run)
  AND NOT EXISTS (SELECT 1 FROM probe_inflated_usage_repair_audit a
                  WHERE a.period_start = DATE '2026-12-01' AND a.org_id = affected.org_id);

CREATE TEMP TABLE probe_inflated_usage_new_audit ON COMMIT DROP AS
WITH inserted AS (
INSERT INTO probe_inflated_usage_repair_audit
    (period_start, org_id, owner_id, org_requests_at_repair)
SELECT DISTINCT DATE '2026-12-01', released.org_id, released.owner_id,
       COALESCE(u.requests, 0)
FROM probe_inflated_usage released
LEFT JOIN usage_counters u ON u.org_id = released.org_id AND u.period_start = DATE '2026-12-01'
ON CONFLICT (period_start, org_id) DO NOTHING
RETURNING period_start, org_id, owner_id, org_requests_at_repair
)
SELECT * FROM inserted;

CREATE TEMP TABLE probe_inflated_owner_new_audit ON COMMIT DROP AS
WITH inserted AS (
    INSERT INTO probe_inflated_usage_owner_repair_audit (period_start, owner_id, requests_at_repair)
    SELECT DATE '2026-12-01', owners.owner_id, COALESCE(p.requests, 0)
    FROM (SELECT DISTINCT owner_id FROM probe_inflated_usage_new_audit) owners
    LEFT JOIN free_hosted_request_periods p
      ON p.owner_user_id = owners.owner_id AND p.period_start = DATE '2026-12-01'
    ON CONFLICT (period_start, owner_id) DO NOTHING
    RETURNING period_start, owner_id, requests_at_repair
)
SELECT * FROM inserted;

UPDATE usage_counters u
SET requests = GREATEST(u.requests - audit.org_requests_at_repair, 0)
FROM probe_inflated_usage released
JOIN probe_inflated_usage_new_audit audit
  ON audit.period_start = DATE '2026-12-01' AND audit.org_id = released.org_id
WHERE u.org_id = released.org_id
  AND u.period_start = DATE '2026-12-01'
  AND u.requests > 0;

UPDATE free_hosted_request_periods p
SET requests = GREATEST(p.requests - audit.requests_at_repair, 0)
FROM (SELECT owner_id, requests_at_repair
      FROM probe_inflated_owner_new_audit a
      WHERE a.period_start = DATE '2026-12-01'
        AND a.requests_at_repair > 0) audit
WHERE p.owner_user_id = audit.owner_id
  AND p.period_start = DATE '2026-12-01'
  AND p.requests > 0;

UPDATE hosted_mocks hm
SET status = 'active',
    error_message = NULL,
    health_status = 'unknown',
    updated_at = NOW()
FROM probe_inflated_usage released
JOIN probe_inflated_usage_new_audit audit
  ON audit.period_start = DATE '2026-12-01' AND audit.org_id = released.org_id
WHERE hm.id = released.stuck_mock_id;

COMMIT;
