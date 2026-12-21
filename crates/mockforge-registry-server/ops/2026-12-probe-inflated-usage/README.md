# Releasing the request usage the platform's probes spent (December 2026)

Issue #1941. The registry's own health checker and metrics collector requested
each locally hosted mock through its public `/mocks/{org}/{slug}` route. That
route admits every request against the organization's Free allowance and
records it as a customer request. An idle Free mock spent about 4,300 requests
a day on probes, refused its owner's calls once the allowance was gone, and was
marked failed 15 minutes later.

The code fix stops the probes from being metered. These two files release what
the old probes already spent. They are plain SQL so they can be read before
they are run, and `tests/integration/free_hosted_quota/usage_repair.rs` runs
them, unchanged, against fixture rows.

## Order

1. Deploy the registry fix. The old probes spend a released allowance again
   within days.
2. Read the counters:

   ```sh
   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
     -f crates/mockforge-registry-server/ops/2026-12-probe-inflated-usage/report.sql
   ```

   `report.sql` is read-only. It lists one row per affected organization, with
   the counts it carries and how many of its mocks the probes failed. The last
   line psql prints is the number of affected organizations.

3. Release:

   ```sh
   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 \
     -f crates/mockforge-registry-server/ops/2026-12-probe-inflated-usage/reset.sql
   ```

4. Run it once. The first run records itself in
   `probe_inflated_usage_repair_runs`, and running `reset.sql` again for
   December 2026 changes nothing, so usage recorded after the repair, including
   that of organizations that became Free or started later, is never released.
   A later report showing usage is expected.

Both files connect as the registry's owner role (`DATABASE_URL`), which is the
role that bypasses row-level security. The period is written into the files as
`2026-12-01`: this repair is for that month only.

## Who is affected

An organization is affected when all three hold:

- it is held to the Free hard cap: its stored plan is Free, or it has a
  subscription that is neither active nor trialing nor past due within its
  24-hour grace period. A paid plan with no subscription remains paid;
- it owns a mock the registry served itself, so probed through its metered
  route (`hosting_backend` is `multitenant`, or one of its URLs is a
  `/mocks/...` address);
- something still needs releasing: a request count above zero for December, in
  the organization's counter or in the allowance its owner's organizations
  share, or a mock marked failed by the probes.

The rule for who is affected is written once, between the `affected-orgs`
markers, and both files carry the same block. The test fails if they diverge.

## What `reset.sql` changes

One transaction, nothing else:

| Table and column | Change |
| --- | --- |
| `usage_counters.requests`, December 2026 | subtract the first-run count, once per affected organization |
| `free_hosted_request_periods.requests`, December 2026 | subtract the first-run count, once per owner |
| `hosted_mocks` | `active` again for mocks marked failed with `Service unhealthy for more than 15 minutes` |

The last row undoes the other half of the bug: the old checker read its own
refused probe as a liveness failure. The new checker looks at each reactivated
mock within 30 seconds, marks it unhealthy if it really is not working, and
fails it again after 15 minutes, with the reason in its deployment log. Mocks
without reserved capacity are left failed.

Not changed:

- any other period;
- organizations outside the report, including paid plans with no subscription,
  paid plans with an active/trialing subscription or in-grace `past_due`, and
  billing-exempt organizations;
- `egress_bytes`, `granted_requests`, `deployment_metrics`,
  `runtime_captures` and `deployment_logs`.

## Limits

- Real requests from December are released along with the probes. Nothing
  recorded which was which, and Free usage is not billed, so the customer is
  favored.
- Paid organizations also had probes counted against their soft limit (one per
  30 seconds per locally hosted mock). This includes manual paid plans without
  a subscription and plans in the `past_due` grace period. They are left
  alone: resetting them would erase real usage from a paid account. The
  inflation is bounded and expires with the period.
- If request capture (#1933) ran in production before the fix, probe requests
  may also appear in those mocks' request logs and per-mock metrics. They
  cannot be told apart from an owner's own health checks, so they are left.
- The Redis usage keys (`usage:{org}:{period}:requests`) are write-only and
  expire on their own.
