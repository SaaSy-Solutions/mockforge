-- Request usage the platform's own probes spent, December 2026 (#1941).
--
-- READ-ONLY. Run this first, as the registry's owner role:
--
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
--     -f crates/mockforge-registry-server/ops/2026-12-probe-inflated-usage/report.sql
--
-- Until the fix, the registry's health checker and metrics collector requested
-- each locally hosted mock through its public /mocks/{org}/{slug} route. That
-- route admits every request against the organization's Free allowance and
-- records it as a customer request. An idle Free mock spent about 4,300
-- requests a day on probes, was refusing its owner's calls within days, and
-- was marked failed 15 minutes after that.
--
-- One row per organization that needs something released, with what reset.sql
-- will do to it:
--
--   org_requests      usage_counters.requests for the period. reset.sql
--                     subtracts this once. This is the counter the hard cap
--                     reads.
--   owner_requests    free_hosted_request_periods.requests, the allowance the
--                     owner's organizations share. reset.sql subtracts it
--                     once.
--                     The same number shows on every organization of that
--                     owner, so do not total this column.
--   owner_granted     The allowance itself. Not changed.
--   failed_by_probes  Mocks the old checker marked failed because the refused
--                     probe looked like a liveness failure. reset.sql makes
--                     them active again.
--
-- The last line psql prints, "(N rows)", is the number of affected
-- organizations.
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
SELECT
    affected.org_id,
    o.plan,
    COALESCE(u.requests, 0) AS org_requests,
    COALESCE(p.requests, 0) AS owner_requests,
    p.granted_requests AS owner_granted,
    (SELECT COUNT(*) FROM stuck WHERE stuck.org_id = affected.org_id) AS failed_by_probes
FROM affected
JOIN organizations o ON o.id = affected.org_id
LEFT JOIN usage_counters u
       ON u.org_id = affected.org_id
      AND u.period_start = (SELECT start FROM period)
LEFT JOIN free_hosted_request_periods p
       ON p.owner_user_id = affected.owner_id
      AND p.period_start = (SELECT start FROM period)
WHERE (COALESCE(u.requests, 0) > 0
   OR COALESCE(p.requests, 0) > 0
   OR EXISTS (SELECT 1 FROM stuck WHERE stuck.org_id = affected.org_id))
ORDER BY o.plan, affected.org_id;
