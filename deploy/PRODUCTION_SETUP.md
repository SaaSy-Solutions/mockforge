# MockForge Production Setup Guide

Step-by-step guide to deploy the MockForge registry server, admin UI, and supporting infrastructure.

**Current public deployment:** the registry API and application UI run on Ashburn;
the marketing site can remain on Pages. See [Ashburn UI releases](../docs/ASHBURN_UI_RELEASE.md)
and [Ashburn image supply](../docs/ASHBURN_IMAGE_SUPPLY.md) for the supported release paths.
The Fly.io/Neon provisioning sections below describe an alternative deployment,
not the current production registry. Hosted customer mocks may still use Fly.io.

# Hosted mock runtime configuration

Set `MOCKFORGE_MULTITENANT_BASE_URL` to the public registry API origin used for
Free-plan mock URLs. It defaults to `https://api.mockforge.dev` and trailing
slashes are removed. Paid hosted mocks require either a usable Fly setup
(`FLYIO_API_TOKEN` and `FLYIO_ORG_SLUG`) or Cloudflare mocks configuration.
Requests that need an unavailable backend, protocol, or plugin image return
HTTP 503 before reserving deployment capacity.

To stop new Fly machines, set `MOCKFORGE_FLY_DEPLOYS=disabled` and keep
`FLYIO_API_TOKEN` and `FLYIO_ORG_SLUG` set (#1995). New Fly machines are
refused with HTTP 503 and HTTP-only mocks go to the shared runtime, while
existing Fly mocks can still be stopped, started and deleted and the cleanup
workers keep removing deleted ones. Do not remove the token as a kill switch:
the machines already on Fly keep billing and MockForge can no longer stop or
delete them. The registry logs an `OPS ALERT:` error at boot when the token or
org slug is missing while hosted mocks are still on Fly.

> **Launch block (#1975): do not set `FLYIO_API_TOKEN` on the production
> registry yet.** A Fly-hosted mock runs the full `mockforge serve`, whose
> request-chains API lets the mock's owner run their own JavaScript chain
> scripts. Until the bundled QuickJS engine is upgraded to `rquickjs` 0.15 or
> later (RUSTSEC-2026-0709, use-after-free bugs) and that build is deployed,
> enabling Fly machines would let tenants run scripts on an engine with known
> memory-safety bugs. The registry's in-process hosted runtime, used when no
> Fly token is set, runs no JavaScript. The fix is merged as #1978. Remove this
> note only after a registry build containing #1978 is **deployed** to production
> and `cargo audit` on that deployed commit is clean.

The historical Fly.io/Neon cost estimate was ~$8–10/month; it does not describe
the current Ashburn deployment's costs.

## Prerequisites

- [flyctl](https://fly.io/docs/flyctl/install/) installed and authenticated (`fly auth login`)
- [neonctl](https://neon.com/docs/reference/neon-cli) installed (`npm install -g neonctl`) and authenticated (`neonctl auth`)
- Cloudflare account authenticated via `pnpm dlx wrangler@latest login` (for Pages deploys from the Makefile)
- [Stripe CLI](https://stripe.com/docs/stripe-cli) installed (for webhook testing)
- [Cloudflare account](https://dash.cloudflare.com/) with R2 enabled (for spec/plugin storage)
- [Brevo account](https://www.brevo.com/) with sending domain verified (for transactional email)
- DNS control over `mockforge.dev`

## 1. Neon Postgres Database

### Create project

```bash
# Create a Neon project in US East (same region as Fly.io iad)
neonctl projects create --name mockforge --region-id aws-us-east-1

# Get the connection string (use the pooled endpoint for production)
neonctl connection-string --pooled
# Output: postgresql://neondb_owner:...@ep-xxx-pooler.us-east-1.aws.neon.tech/neondb?sslmode=require
```

Save the pooled connection string — you'll need it for the `DATABASE_URL` secret.

### Free tier limits

| Resource          | Limit                          |
|-------------------|--------------------------------|
| Storage           | 0.5 GB per project             |
| Compute           | 100 CU-hours/month             |
| Max compute size  | 2 CU (8 GB RAM)               |
| Auto-suspend      | After 5 min idle (not configurable on free) |
| Projects          | 100                            |

This is enough for launch. Upgrade to Neon Launch (~$10-15/mo, usage-based) when you get paying customers.

### Notes for SQLx

The registry server uses `sqlx` with `runtime-tokio-rustls`, which is compatible with Neon. Key points:

- Connection string **must** include `?sslmode=require`
- Use the **pooled** endpoint (`-pooler` in hostname) and keep `max_connections` low (5-10) since Neon's PgBouncer handles pooling
- Scale-to-zero means the first query after idle has ~500ms cold start; this is fine for an API server that stays active

## 2. Fly.io Registry Server

### Create app

```bash
# Create the registry server app
fly apps create mockforge-registry

# Allocate a shared IPv4 (needed for HTTPS)
fly ips allocate-v4 --shared -a mockforge-registry

# Allocate IPv6 (needed for certificate validation)
fly ips allocate-v6 -a mockforge-registry
```

### Set secrets

```bash
# Generate a JWT secret
JWT_SECRET=$(openssl rand -hex 32)

# Core secrets
# Free hosted-mock URLs use the registry API origin. Paid hosting requires a
# matching Fly token and organization slug, or Cloudflare mock settings.
# LAUNCH BLOCK (#1975): leave FLYIO_API_TOKEN unset until a registry build
# containing #1978 (rquickjs 0.15) is deployed. See "Hosted mock runtime configuration" above.
fly secrets set -a mockforge-registry \
  DATABASE_URL="postgresql://neondb_owner:PASSWORD@ep-xxx-pooler.us-east-1.aws.neon.tech/neondb?sslmode=require" \
  JWT_SECRET="$JWT_SECRET" \
  FLYIO_API_TOKEN="$(fly tokens create deploy -a mockforge-registry)" \
  FLYIO_ORG_SLUG="your-fly-org-slug" \
  CORS_ALLOWED_ORIGINS="https://app.mockforge.dev" \
  MOCKFORGE_MULTITENANT_BASE_URL="https://api.mockforge.dev"

# Cloudflare R2 storage (for spec/plugin uploads)
# Production uses the R2 bucket "mockforge-cloud-storage". Create it in the
# Cloudflare Dashboard if standing up a new environment.
# Then create an R2 API Token: R2 → Manage R2 API Tokens → Create API Token
#   - Permission: Object Read & Write
#   - Scope: mockforge-cloud-storage bucket only (never "all buckets" —
#     one account-wide key reached every product's storage until 2026-09-23)
# The token gives you an Access Key ID and Secret Access Key
fly secrets set -a mockforge-registry \
  S3_BUCKET="mockforge-cloud-storage" \
  S3_REGION="auto" \
  S3_ENDPOINT="https://<CLOUDFLARE_ACCOUNT_ID>.r2.cloudflarestorage.com" \
  AWS_ACCESS_KEY_ID="<R2_TOKEN_ACCESS_KEY_ID>" \
  AWS_SECRET_ACCESS_KEY="<R2_TOKEN_SECRET_ACCESS_KEY>"

# Stripe (configure after Step 5)
# Get your secret key from: https://dashboard.stripe.com/apikeys
# Get your webhook secret from: stripe listen --forward-to <url> (outputs whsec_...)
fly secrets set -a mockforge-registry \
  STRIPE_SECRET_KEY="sk_test_..." \
  STRIPE_WEBHOOK_SECRET="whsec_..."

# Brevo (transactional email — free: 300 emails/day)
# Get your SMTP key: Brevo Dashboard → your name (top right) → SMTP & API → SMTP tab → Generate
# Verify your sending domain in Brevo before sending
fly secrets set -a mockforge-registry \
  SMTP_HOST="smtp-relay.brevo.com" \
  SMTP_PORT="587" \
  SMTP_USERNAME="<YOUR_BREVO_LOGIN_EMAIL>" \
  SMTP_PASSWORD="<BREVO_SMTP_KEY>"
```

### Deploy

```bash
fly deploy --config fly.registry.toml

# Verify
curl https://mockforge-registry.fly.dev/metrics/health
```

### Check status

```bash
fly status -a mockforge-registry
fly logs -a mockforge-registry
```

## 3. DNS Setup

Add the following DNS records for `mockforge.dev`:

| Record   | Type  | Value                        | Purpose           |
|----------|-------|------------------------------|--------------------|
| `api`    | CNAME | `mockforge-registry.fly.dev` | Registry API       |
| `*.mocks`| CNAME | `mockforge-registry.fly.dev` | Customer mock subdomains |
| `app`    | CNAME | `mockforge-admin-ui.pages.dev` | Admin UI (Cloudflare Pages, proxied) |

### Add TLS certificates on Fly.io

```bash
# API subdomain
fly certs add api.mockforge.dev -a mockforge-registry

# Wildcard for customer mocks (quote to prevent shell glob expansion)
fly certs add "*.mocks.mockforge.dev" -a mockforge-registry
```

For the wildcard cert, Fly.io uses the DNS-01 challenge. Check the output of `fly certs add` for the `_acme-challenge` CNAME record you need to create:

```bash
# Check cert status and get the ACME challenge CNAME value
fly certs show "*.mocks.mockforge.dev" -a mockforge-registry
```

Add the required DNS record:

| Record                          | Type  | Value                               |
|---------------------------------|-------|--------------------------------------|
| `_acme-challenge.mocks`        | CNAME | `<value from fly certs show output>` |

Wait for DNS propagation, then verify:

```bash
fly certs check "*.mocks.mockforge.dev" -a mockforge-registry
```

## 4. Admin UI on Cloudflare Pages

The admin UI deploys to a Cloudflare Pages project named `mockforge-admin-ui`. Build and upload happen locally via `wrangler` — there is no CI pipeline for this (removed intentionally to avoid hosted-runner build minutes). Build is ~45s.

### One-time setup

```bash
# Authenticate wrangler against your Cloudflare account (writes ~/.wrangler/config)
pnpm dlx wrangler@latest login

# Confirm VITE_API_BASE_URL is set for the production build
cat crates/mockforge-ui/ui/.env.production
# Expected: VITE_API_BASE_URL=https://api.mockforge.dev
```

Create the Pages project (first deploy only — `wrangler pages deploy` will auto-create it if the name is unused on the account, but you can also pre-create via the Cloudflare dashboard). The `CLOUDFLARE_ACCOUNT_ID` is hard-coded in the Makefile targets.

### Deploy

```bash
# Production (main branch)
make deploy-ui

# Preview (deploys under the current git branch name)
make deploy-ui-preview
```

Both targets run `pnpm install --frozen-lockfile && pnpm build` then `wrangler pages deploy dist --project-name=mockforge-admin-ui`.

### Attach the custom domain

In the Cloudflare dashboard: **Pages → `mockforge-admin-ui` → Custom domains → Set up a custom domain → `app.mockforge.dev`**. Cloudflare auto-issues the TLS cert (propagation usually within a few minutes). The `app` CNAME from section 3 routes traffic.

### How routing works

The repo ships three Pages-native files that replace what a `vercel.json` would have done:

- `crates/mockforge-ui/ui/public/_redirects` — SPA fallback (`/* /index.html 200`), so deep links survive hard-refresh.
- `crates/mockforge-ui/ui/public/_headers` — security headers (`X-Frame-Options`, `X-Content-Type-Options`, `Referrer-Policy`).
- `crates/mockforge-ui/ui/functions/api/[[path]].ts` — a Pages Function that proxies `/api/*` requests to `https://api.mockforge.dev` (forwards method, headers, and body).

## 5. Stripe Products

### Create products in Stripe Dashboard

1. **MockForge Pro** — $29/month
   - Metadata: `plan=pro`, `max_hosted_mocks=3`
2. **MockForge Team** — $99/month
   - Metadata: `plan=team`, `max_hosted_mocks=-1`

### Configure webhook

```bash
# Create webhook endpoint via Stripe CLI
stripe webhook_endpoints create \
  --url https://api.mockforge.dev/api/v1/billing/webhook \
  --enabled-events checkout.session.completed,customer.subscription.updated,customer.subscription.deleted,invoice.payment_succeeded,invoice.payment_failed
```

Set the webhook secret and price IDs in the registry's protected configuration.
For Ashburn this is `/opt/saasy/env.d/mockforge-registry.env`, maintained through
the platform's secret-management and deployment procedure. Keep the file owned
by root with mode `0600`; do not put secret values in Git or paste them into logs.
Restart only the registry service through the supported deployment procedure
after updating and backing up its configuration.

These are the names read by `Config::load`:

| Variable | Meaning |
| --- | --- |
| `STRIPE_WEBHOOK_SECRET` | Signature secret for this deployment's webhook endpoint |
| `STRIPE_PRICE_ID_PRO` | Pro monthly recurring price ($29/month) |
| `STRIPE_PRICE_ID_TEAM` | Team monthly recurring price ($99/month) |
| `STRIPE_PRICE_ID_PRO_ANNUAL` | Pro annual recurring price ($290/year) |
| `STRIPE_PRICE_ID_TEAM_ANNUAL` | Team annual recurring price ($990/year) |
| `STRIPE_TRIAL_PERIOD_DAYS` | Free trial length; defaults to 14, set to 0 to disable |

Monthly and annual prices are separate Stripe objects. Verify their currency,
amount, recurring interval, and Stripe account/mode against the pricing page
before enabling checkout. An absent annual price disables that plan's annual
checkout; it never falls back to monthly billing. Configure both annual prices
before advertising annual billing for both plans.

For the alternative Fly.io deployment, set the same names:

```bash
fly secrets set -a mockforge-registry \
  STRIPE_WEBHOOK_SECRET="whsec_..." \
  STRIPE_PRICE_ID_PRO="price_pro_monthly_..." \
  STRIPE_PRICE_ID_TEAM="price_team_monthly_..." \
  STRIPE_PRICE_ID_PRO_ANNUAL="price_pro_annual_..." \
  STRIPE_PRICE_ID_TEAM_ANNUAL="price_team_annual_..." \
  STRIPE_TRIAL_PERIOD_DAYS=14
```

### Test checkout flow

```bash
# Forward Stripe events to your local or production server
stripe listen --forward-to https://api.mockforge.dev/api/v1/billing/webhook
```

## 6. CI/CD

### GitHub Actions secrets

Set these in Settings > Secrets and variables > Actions:

| Secret            | Description              |
|-------------------|--------------------------|
| `DOCKER_USERNAME` | Docker Hub username      |
| `DOCKER_PASSWORD` | Docker Hub password/token|
| `CRATES_IO_TOKEN` | crates.io API token      |

The `release.yml` workflow publishes release artifacts on version tags; it does not deploy to Fly.io.

## 7. Verification Checklist

```bash
# 1. API health
curl https://api.mockforge.dev/metrics/health

# 2. Register a user
curl -X POST https://api.mockforge.dev/api/v1/auth/register \
  -H 'Content-Type: application/json' \
  -d '{"username":"test","email":"test@example.com","password":"SecurePass123!"}'

# 3. Login
curl -X POST https://api.mockforge.dev/api/v1/auth/login \
  -H 'Content-Type: application/json' \
  -d '{"email":"test@example.com","password":"SecurePass123!"}'

# 4. CLI login
mockforge login --service-url https://api.mockforge.dev

# 5. Deploy a mock
mockforge cloud deploy --spec examples/openapi-demo.json --name "Test API" --wait

# 6. Verify the deployed mock responds
curl https://<slug>.mocks.mockforge.dev/pets

# 7. Admin UI
open https://app.mockforge.dev

# 8. Waitlist signup
curl -X POST https://api.mockforge.dev/api/v1/waitlist/subscribe \
  -H 'Content-Type: application/json' \
  -d '{"email":"beta@example.com","source":"test"}'
```

## Cost Breakdown

### At launch (0-10 customers)

| Component                          | Monthly Cost |
|------------------------------------|-------------|
| Fly.io registry server (shared-cpu-1x, 512MB) | ~$3.50 |
| Fly.io shared IPv4                 | ~$2.00      |
| Neon Postgres (Free tier)          | $0.00       |
| Cloudflare Pages (Free tier)       | $0.00       |
| Customer mocks (auto-stopped)      | ~$1-3       |
| **Total**                          | **~$7-9/mo** |

### At 50 paying customers

| Component                          | Monthly Cost |
|------------------------------------|-------------|
| Fly.io registry (shared-cpu-2x, 1GB) | ~$7        |
| Fly.io shared IPv4                 | ~$2          |
| Neon Launch (usage-based)          | ~$10-15      |
| Cloudflare Pages (Free or Pro)     | $0-20        |
| 50 customer mocks (most auto-stopped) | ~$20-30   |
| **Total**                          | **~$40-74/mo** |

### Scaling notes

- Neon Free → Launch is seamless, no migration needed (same connection string)
- If Neon latency becomes an issue, you can switch to Fly.io Managed Postgres ($38/mo) with zero code changes — just update `DATABASE_URL`
- Customer mock costs stay low because Fly.io auto-stops idle machines (you pay only $0.15/GB/month for stopped machine storage)
