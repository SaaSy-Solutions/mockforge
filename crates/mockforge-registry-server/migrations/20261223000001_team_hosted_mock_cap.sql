-- Team hosted mocks are capped at 10 per organization (#1985). Each paid
-- hosted mock can become a Fly machine, so an unlimited plan cap left the
-- platform's machine count bounded by nothing.
--
-- `organizations.limits_json` is a copy of the plan defaults taken when the
-- plan was assigned, and enforcement reads that copy. Team orgs assigned
-- before this change carry the old `-1` (unlimited); rewrite exactly that
-- value so the new default applies to them too. Any other stored value is
-- left alone, and per-org admin overrides live in `org_settings` ('quota'),
-- which this does not touch. Billing-exempt orgs never read `limits_json`.
--
-- Orgs already above 10 keep their mocks: admission compares the reserved
-- count against the cap, so they cannot add more until they are below it.
-- The running binary reads the same column, so it enforces the new value as
-- soon as this commits; nothing else changes shape.
UPDATE organizations
SET limits_json = jsonb_set(limits_json, '{max_hosted_mocks}', '10'::jsonb),
    updated_at = NOW()
WHERE plan = 'team'
  AND limits_json -> 'max_hosted_mocks' = '-1'::jsonb;
