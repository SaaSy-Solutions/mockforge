# Production probes of the hosted platform

How to verify a hosted-platform behavior on api.mockforge.dev end to end, with
throwaway resources, without touching customer data. The first probe of this
kind (2026-12-21) verified hosted auth enforcement (#1921, #1932, #1947, #1952).

## Rules

- **Use a mailbox we can read.** Register the probe account with a plus-alias
  of a team mailbox we actually receive mail at (for example
  `support+mf-smoke-<date>@` on our own domain), and verify its email through
  the real verification email. Free-plan hosted deploys require a verified
  owner email. Do **not** read a verification, reset or invite token out of the
  database to get past that check, even for our own account: that bypasses an
  anti-abuse gate.
- **Only the public API writes.** Create, change and delete through
  `https://api.mockforge.dev/api/v1/...`. The database is read-only for probes
  (`begin transaction read only; ... commit;`), and only for counts and the
  probe's own rows. Never hard-delete with SQL.
- **Never touch another org's resources.** Record the live `hosted_mocks`
  count before and after.
- **Keep the record in plain text:** each probe's path, credentials (none or
  scheme only), setting, expected status and actual status. Never record raw
  bodies, tokens or passwords.
- **Clean up through the product.** Delete mocks with
  `DELETE /api/v1/hosted-mocks/{id}`, which is a soft delete: rows keep
  `deleted_at` for 30 days, so compare live rows, not `count(*)`. Delete the
  probe account with `DELETE /api/v1/gdpr/erase` while still logged in. Keep
  the credentials until that call succeeds.

## Hosted auth enforcement probe

Spec: OpenAPI 3 with an `http`/`bearer` scheme, one GET path secured by it and
one unsecured GET path as a control. Mock URL:
`https://api.mockforge.dev/mocks/{org_id}/{slug}/{path}`.

| enforce_auth | path | credentials | expected |
|---|---|---|---|
| true | secured | none | 401 with `WWW-Authenticate: Bearer` |
| true | secured | `Bearer <anything>` | 200 (presence-only check) |
| true | secured | Basic (wrong scheme) | 401 |
| true | open | none | 200 |
| false | secured | none | 200 |

`enforce_auth` is set only at create time (#1968), so test the `false` case
with a second mock. The Free plan allows one mock at a time, so deploy, probe
and delete in sequence.

## Known test fixtures

Left from the 2026-12-21 probe, which used an unreachable `.invalid` address
and discarded the credentials, so it cannot be erased through the API. It owns
no live resources.

| user id | org id | note |
|---|---|---|
| `249ba81f-4799-460c-87a3-b20ef1f51649` | `6bcb3a4f-a7b8-4b4e-932a-88886f244c8d` | auth-enforcement probe 2026-12-21; both mocks deleted |

Earlier smoke runs (`scripts/rls-prod-smoke.sh`, `.github/workflows/production-smoke.yml`)
leave accounts on the `smoke.mockforge.dev` and `mockforge-smoke.invalid` domains.
