# MockForge Environment Variables Reference

This document provides a comprehensive reference for all environment variables used across the MockForge ecosystem.

## Quick Reference

| Category | Variables | Required |
|----------|-----------|----------|
| [Registry Server](#registry-server) | 30+ | DATABASE_URL, JWT_SECRET |
| [Core Configuration](#core-configuration) | 50+ | None |
| [HTTP Server](#http-server) | 20+ | None |
| [CLI](#cli) | 10+ | None |
| [AI/RAG Features](#airag-features) | 15+ | None (API keys for features) |

---

## Registry Server

These variables configure the MockForge Plugin Registry server.

### Required Variables

| Variable | Description | Example |
|----------|-------------|---------|
| `DATABASE_URL` | Database connection URL (PostgreSQL/SQLite) | `postgres://user:pass@localhost/mockforge` |
| `JWT_SECRET` | Secret key for JWT token signing (min 32 chars) | `your-secure-secret-key-min-32-chars` |
| `JWT_ISSUER` | JWT issuer claim for token validation | `mockforge-registry` (default) |
| `JWT_AUDIENCE` | JWT audience claim for token validation | `mockforge-api` (default) |

### Server Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `PORT` | `8080` | Server port |
| `CORS_ALLOWED_ORIGINS` | None | Comma-separated CORS allowed origins |
| `MAX_REQUEST_BODY_SIZE` | None | Maximum request body size |
| `SHUTDOWN_TIMEOUT_SECS` | `30` | Graceful shutdown timeout in seconds |
| `ENVIRONMENT` | Strict mode | Deployment environment. Defaults to strict (production) mode for security. Set to "development" to enable permissive CSP and disable HSTS. |

### Database

| Variable | Default | Description |
|----------|---------|-------------|
| `DATABASE_MAX_CONNECTIONS` | None | Maximum database connection pool size |
| `TEST_DATABASE_URL` | None | Test database URL for integration tests |
| `ANALYTICS_DB_PATH` | None | Path to analytics SQLite database |

### Storage (S3/MinIO)

| Variable | Default | Description |
|----------|---------|-------------|
| `S3_BUCKET` | `mockforge-plugins` | S3 bucket for plugin storage |
| `S3_REGION` | `us-east-1` | AWS S3 region |
| `S3_ENDPOINT` | None | Custom S3 endpoint (MinIO compatible) |
| `AWS_ACCESS_KEY_ID` | None | AWS S3 access key |
| `AWS_SECRET_ACCESS_KEY` | None | AWS S3 secret access key |
| `MAX_PLUGIN_SIZE` | `52428800` (50MB) | Maximum plugin upload size in bytes |

### Caching

| Variable | Default | Description |
|----------|---------|-------------|
| `REDIS_URL` | None | Redis connection URL for caching |

### Security Features

| Variable | Default | Description |
|----------|---------|-------------|
| `TWO_FACTOR_ENABLED` | `false` | Enable two-factor authentication (requires Redis) |

### Rate Limiting

| Variable | Default | Description |
|----------|---------|-------------|
| `RATE_LIMIT_PER_MINUTE` | `60` | Global rate limit per minute |
| `RATE_LIMIT_PER_USER` | None | Per-user rate limit |
| `RATE_LIMIT_CLEANUP_INTERVAL_SECS` | None | Rate limit cleanup interval |

### Email Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `EMAIL_PROVIDER` | `disabled` | Email provider (`postmark`, `brevo`, `smtp`, `disabled`) |
| `EMAIL_FROM` | `noreply@mockforge.dev` | From email address |
| `EMAIL_FROM_NAME` | `MockForge` | From email display name |
| `EMAIL_API_KEY` | None | Email service API key (Postmark/Brevo) |
| `SMTP_HOST` | None | SMTP server hostname |
| `SMTP_PORT` | `587` | SMTP server port |
| `SMTP_USERNAME` | None | SMTP username |
| `SMTP_PASSWORD` | None | SMTP password |

### OAuth Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `OAUTH_GITHUB_CLIENT_ID` | None | GitHub OAuth application client ID |
| `OAUTH_GITHUB_CLIENT_SECRET` | None | GitHub OAuth application client secret |
| `OAUTH_GOOGLE_CLIENT_ID` | None | Google OAuth client ID |
| `OAUTH_GOOGLE_CLIENT_SECRET` | None | Google OAuth client secret |

### Stripe Billing

| Variable | Default | Description |
|----------|---------|-------------|
| `STRIPE_SECRET_KEY` | None | Stripe API secret key |
| `STRIPE_WEBHOOK_SECRET` | None | Stripe webhook signing secret |
| `STRIPE_PRICE_ID_PRO` | None | Stripe price ID for Pro plan (monthly) |
| `STRIPE_PRICE_ID_TEAM` | None | Stripe price ID for Team plan (monthly) |
| `STRIPE_PRICE_ID_PRO_ANNUAL` | None | Stripe price ID for Pro billed annually. Set the Stripe price to 10× monthly to honor "2 months free". Unset = annual Pro not offered (annual checkout rejected, never charged monthly). |
| `STRIPE_PRICE_ID_TEAM_ANNUAL` | None | Stripe price ID for Team billed annually (same semantics as the Pro annual var). |

### Deployment

| Variable | Default | Description |
|----------|---------|-------------|
| `APP_BASE_URL` | `http://localhost:3000` | Base URL for OAuth callbacks and email links |
| `MOCKFORGE_BASE_URL` | None | MockForge API base URL |
| `MOCKFORGE_MULTITENANT_BASE_URL` | `https://api.mockforge.dev` | Public registry API origin for Free hosted-mock URLs |
| `FLYIO_API_TOKEN` | None | Fly.io API token for deployments. **Launch block (#1975):** do not set in production until a registry build containing #1978 (rquickjs 0.15) is deployed; see `deploy/PRODUCTION_SETUP.md`. |
| `FLYIO_ORG_SLUG` | None | Fly.io organization slug |
| `MOCKFORGE_FLY_DEPLOYS` | `enabled` | Kill switch for new hosted Fly machines (#1995). `disabled` refuses every new Fly machine while the Fly token stays set: a create that needs a Fly-only protocol (gRPC, SMTP, MQTT, Kafka, AMQP, TCP) gets HTTP 503 "Hosted capacity is paused" before anything is written or sent to Fly, the deployer and a Cloudflare-to-Fly move refuse to provision, and `GET /api/v1/hosted-mocks/capabilities` reports `protocols_beyond_http: false`. HTTP-only mocks go to the shared runtime, as they do without a token. Stop, start and redeploy of an existing Fly machine, delete, and the cleanup workers keep working. Use this, not removing `FLYIO_API_TOKEN`, to turn Fly off: without the token, existing machines keep billing and cannot be stopped or deleted from MockForge, and the registry logs an `OPS ALERT:` error at boot naming how many hosted mocks are left that way. Values are case-insensitive; any value other than `enabled` or `disabled` logs a warning and counts as `disabled`. Read on every request. |
| `MOCKFORGE_FLY_MAX_LIVE_MACHINES` | `25` | Platform-wide ceiling on live Fly machines (#1985). Counts every hosted mock that holds capacity on Fly, stopped ones included, plus mocks admitted for Fly and not yet placed. A mock whose Fly deploy failed before it asked Fly for a machine stops counting once Fly confirms it holds none; after a failed machine request it keeps counting, since Fly may have created the machine. A deploy retry adopts a machine an earlier attempt left behind instead of creating a second one, and destroys any further machines with an ops alert. Checked under one lock in the same transaction as the per-organization plan check, so concurrent creates cannot overshoot. At the ceiling, new Fly-bound mocks (and Fly restarts or Cloudflare-to-Fly moves) get HTTP 503 "Hosted capacity is full" and an ops alert that lists the organizations holding the most live Fly machines. `0` refuses every new Fly machine. A value that is not a non-negative integer logs an error and uses 25. |
| `MOCKFORGE_FLY_SPEND_STOP_USD` | `250` | Month-to-date Fly compute estimate, in US dollars, at which the registry sets the persistent Fly spend stop (#1985). The spend worker checks every 15 minutes across all Fly deployments, including those deleted this month. While the stop is set, on every replica, no new Fly machine is created and a stopped Fly mock cannot be started from the API (HTTP 503). It does not stop running machines: existing mocks keep serving, a redeploy of an existing Fly mock (which updates and restarts its machine) still goes through, and Fly autostart can still start a machine on incoming traffic. It stays set until a site admin clears it with `DELETE /api/v1/admin/fly/spend-stop`, which is audit-logged; `GET` on the same path shows the stop and its trip and clear history. After four failed checks in a row (an hour) the worker raises an ops alert that the stop is not being evaluated. Raise the value before clearing mid-month, or the next check sets it again. `off` disables the stop; any other value that is not a positive amount logs an error and uses 250. |
| `FLY_SPEND_ALERT_INTERVAL_SECS` | `86400` | How often the per-organization Fly spend email (2x plan price) runs. Minimum 60. |
| `SUPPORT_EMAIL` | `support@mockforge.dev` | Support inbox. Also receives the ops alerts for a full Fly capacity and the Fly spend stop (at most one per alert kind per 15 minutes per replica; every alert is also logged at error level with `OPS ALERT:`). |
| `MOCKFORGE_CF_MOCKS_URL` | None | Public base of the hosted-mocks Worker (e.g. `https://mocks.mockforge.dev`). With `MOCKFORGE_CF_MOCKS_EDGE_TOKEN`, HTTP/WebSocket/GraphQL hosted mocks without plugins run on Cloudflare Containers; others stay on Fly. See `deploy/cloudflare/hosted-mocks/README.md` |
| `MOCKFORGE_CF_MOCKS_EDGE_TOKEN` | None | Shared secret the registry sends to the hosted-mocks Worker's admin endpoints; must equal the Worker's `EDGE_TOKEN` |
| `MOCKFORGE_DOCKER_IMAGE` | None | Docker image for deployments |

---

## Core Configuration

These variables configure the core MockForge mock server functionality.

### Server Ports

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_HTTP_PORT` | `3000` | HTTP server port |
| `MOCKFORGE_HTTP_HOST` | `0.0.0.0` | HTTP server bind host (an IP address or `localhost`; other hostnames bind `0.0.0.0`) |
| `MOCKFORGE_WS_PORT` | None | WebSocket server port |
| `MOCKFORGE_GRPC_PORT` | None | gRPC server port |
| `MOCKFORGE_ADMIN_PORT` | None | Admin interface port |
| `MOCKFORGE_TCP_PORT` | None | TCP proxy port |
| `MOCKFORGE_TCP_HOST` | None | TCP proxy bind host |

### Protocol Enable Flags

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_TCP_ENABLED` | `false` | Enable TCP proxy |
| `MOCKFORGE_ADMIN_ENABLED` | `false` | Enable admin interface |
| `MOCKFORGE_ADMIN_API_ENABLED` | `false` | Enable admin API endpoints |
| `MOCKFORGE_CUSTOM_FIXTURES_ENABLED` | `false` | Enable custom fixtures |

### SMTP Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_SMTP_ENABLED` | `false` | Enable SMTP server |
| `MOCKFORGE_SMTP_PORT` | None | SMTP server port |
| `MOCKFORGE_SMTP_HOST` | None | SMTP server host |
| `MOCKFORGE_SMTP_HOSTNAME` | None | SMTP hostname for MAIL FROM |

### Traffic Control

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_LATENCY_ENABLED` | `false` | Enable latency injection |
| `MOCKFORGE_FAILURES_ENABLED` | `false` | Enable failure injection |
| `MOCKFORGE_TRAFFIC_SHAPING_ENABLED` | `false` | Enable traffic shaping |

### Bandwidth Control

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_BANDWIDTH_ENABLED` | `false` | Enable bandwidth limiting |
| `MOCKFORGE_BANDWIDTH_MAX_BYTES_PER_SEC` | None | Max bandwidth in bytes/sec |
| `MOCKFORGE_BANDWIDTH_BURST_CAPACITY_BYTES` | None | Burst capacity in bytes |

### Packet Loss Simulation

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_BURST_LOSS_ENABLED` | `false` | Enable packet loss bursts |
| `MOCKFORGE_BURST_LOSS_PROBABILITY` | None | Probability of loss burst (0-1) |
| `MOCKFORGE_BURST_LOSS_DURATION_MS` | None | Burst loss duration in ms |
| `MOCKFORGE_BURST_LOSS_RATE` | None | Packet loss rate (0-1) |
| `MOCKFORGE_BURST_LOSS_RECOVERY_MS` | None | Recovery time after burst loss |

### Response Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_RESPONSE_TEMPLATE_EXPAND` | `false` | Expand response templates |
| `MOCKFORGE_RESPONSE_SELECTION_MODE` | None | Response selection strategy |
| `MOCKFORGE_REALITY_LEVEL` | None | Mock response realism (0-100) |

### Validation

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_REQUEST_VALIDATION` | None | Request validation mode |
| `MOCKFORGE_RESPONSE_VALIDATION` | `false` | Validate responses |
| `MOCKFORGE_AGGREGATE_ERRORS` | `false` | Aggregate validation errors |
| `MOCKFORGE_VALIDATION_STATUS` | None | Validation status code |
| `MOCKFORGE_VALIDATION_OVERRIDES_JSON` | None | Validation overrides as JSON |

### File Paths

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_MOCK_FILES_DIR` | `mock-files` | Directory for mock files |
| `MOCKFORGE_FIXTURES_DIR` | `fixtures` | Directory for test fixtures |
| `MOCKFORGE_SNAPSHOT_DIR` | None | Snapshot storage directory |
| `MOCKFORGE_HTTP_OVERRIDES_GLOB` | None | Comma-separated globs or absolute paths of YAML response-override rule files |
| `MOCKFORGE_HTTP_OVERRIDES` | None | JSON array of response-override rules, applied after file rules |
| `MOCKFORGE_COVERAGE_UI_PATH` | None | Coverage UI path |

### Logging

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_LOG_LEVEL` | None | Log level (debug/info/warn/error) |
| `RUST_LOG` | None | Rust logging level (standard) |

---

## HTTP Server

### Rate Limiting

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_RATE_LIMIT_RPM` | None | Requests per minute rate limit |
| `MOCKFORGE_RATE_LIMIT_BURST` | None | Burst rate limit |

### Management API

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_MANAGEMENT_API_URL` | `http://localhost:3000/management` | Management API URL |
| `MOCKFORGE_MANAGEMENT_TOKEN` | None | Credential (32+ characters) for MockForge's control routes on the HTTP port (`/__mockforge/*`, `/api/chaos`, `/api/recorder`, `/api/verification` and the other management APIs), reads and writes. Send it as `X-MockForge-Management-Token`. Unset, the control plane answers 401 |
| `MOCKFORGE_INSECURE_MANAGEMENT` | None | `1` opens the control plane without a credential. Only with a loopback `MOCKFORGE_HTTP_HOST`; otherwise the server refuses to start |

### Recording

| Variable | Default | Description |
|----------|---------|-------------|
| `DATABASE_URL` | None | Database URL for recording |
| `RECORDER_DATABASE_PATH` | None | Recorder SQLite database path |
| `BEHAVIORAL_CLONING_ENABLED` | `false` | Enable behavioral cloning |

### WebSocket

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_WS_REPLAY_FILE` | None | WebSocket replay file path |
| `MOCKFORGE_WS_HOTRELOAD` | `false` | Enable hot reload for WS |
| `MOCKFORGE_WS_PROXY_UPSTREAM_URL` | None | Upstream WebSocket URL to proxy |

---

## AI/RAG Features

### RAG Provider Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_RAG_PROVIDER` | `openai` | RAG provider (`openai`/`anthropic`/`ollama`) |
| `MOCKFORGE_RAG_API_ENDPOINT` | Provider-specific | RAG API endpoint |
| `MOCKFORGE_RAG_API_KEY` | None | RAG service API key |
| `MOCKFORGE_RAG_MODEL` | Provider-specific | RAG model name |
| `MOCKFORGE_RAG_MAX_TOKENS` | None | Max tokens for RAG |
| `MOCKFORGE_RAG_TEMPERATURE` | None | RAG temperature parameter |
| `MOCKFORGE_RAG_TIMEOUT` | None | RAG request timeout |
| `MOCKFORGE_RAG_CONTEXT_WINDOW` | None | RAG context window size |
| `MOCKFORGE_RAG_TIMEOUT_SECONDS` | None | RAG timeout in seconds |
| `MOCKFORGE_RAG_MAX_RETRIES` | None | Max RAG retries |

### AI Generation

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_AI_PROVIDER` | `openai` | AI provider for generation |
| `MOCKFORGE_AI_API_KEY` | None | AI service API key |
| `MOCKFORGE_AI_MODEL` | Provider-specific | AI model name |
| `MOCKFORGE_AI_ENDPOINT` | Provider-specific | AI API endpoint |
| `MOCKFORGE_AI_TEMPERATURE` | None | AI temperature |
| `MOCKFORGE_AI_MAX_TOKENS` | None | Max AI response tokens |
| `OPENAI_API_KEY` | None | OpenAI API key (fallback) |

### Semantic Search

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_SEMANTIC_SEARCH` | `false` | Enable semantic search |
| `MOCKFORGE_EMBEDDING_PROVIDER` | `openai` | Embedding provider |
| `MOCKFORGE_EMBEDDING_MODEL` | `text-embedding-3-small` | Embedding model |
| `MOCKFORGE_EMBEDDING_ENDPOINT` | None | Embedding API endpoint |
| `MOCKFORGE_SIMILARITY_THRESHOLD` | `0.7` | Similarity threshold (0-1) |
| `MOCKFORGE_MAX_CHUNKS` | None | Max context chunks |

---

## CLI

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_MANAGEMENT_URL` | None | Management API URL |
| `MOCKFORGE_API_KEY` | None | MockForge cloud API key |
| `MOCKFORGE_REGISTRY_TOKEN` | None | Registry authentication token |
| `MOCKFORGE_RECORDER_DB` | `recordings.db` | Recorder database path |
| `USER` | `unknown` | Current user for authoring |

### Speech-to-Text (Voice Commands)

| Variable | Default | Description |
|----------|---------|-------------|
| `OPENAI_API_KEY` | None | OpenAI API key for STT |
| `GOOGLE_CLOUD_API_KEY` | None | Google Cloud API key for STT |
| `GOOGLE_APPLICATION_CREDENTIALS` | None | Google Cloud credentials file |
| `VOSK_MODEL_PATH` | None | Vosk model directory |

---

## Collaboration Server

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_JWT_SECRET` | `change-me-in-production` | JWT signing secret |
| `MOCKFORGE_DATABASE_URL` | `sqlite://mockforge-collab.db` | Database URL |
| `MOCKFORGE_BIND_ADDRESS` | `127.0.0.1:8080` | Server bind address |

---

## Tunnel Server

| Variable | Default | Description |
|----------|---------|-------------|
| `TUNNEL_SERVER_PORT` | None | Tunnel server port |
| `TUNNEL_SERVER_BIND` | None | Tunnel server bind address |
| `TUNNEL_DATABASE_PATH` | None | Tunnel database file path |
| `TUNNEL_USE_IN_MEMORY_STORAGE` | `false` | Use in-memory storage |
| `TUNNEL_TLS_CERT` | None | TLS certificate path |
| `TUNNEL_TLS_KEY` | None | TLS private key path |
| `TUNNEL_RATE_LIMIT_ENABLED` | `false` | Enable rate limiting |
| `TUNNEL_RATE_LIMIT_RPM` | None | Tunnel rate limit per minute |
| `TUNNEL_AUDIT_LOG_ENABLED` | `false` | Enable audit logging |
| `TUNNEL_AUDIT_LOG_PATH` | None | Audit log file path |

---

## Runtime Daemon

Auto-generation features for development workflows.

| Variable | Default | Description |
|----------|---------|-------------|
| `MOCKFORGE_RUNTIME_DAEMON_ENABLED` | `false` | Enable runtime daemon |
| `MOCKFORGE_RUNTIME_DAEMON_AUTO_CREATE_ON_404` | `true` | Auto-create mocks on 404 |
| `MOCKFORGE_RUNTIME_DAEMON_AI_GENERATION` | `false` | Enable AI mock generation |
| `MOCKFORGE_RUNTIME_DAEMON_GENERATE_TYPES` | `false` | Generate TypeScript types |
| `MOCKFORGE_RUNTIME_DAEMON_GENERATE_CLIENT_STUBS` | `false` | Generate client stubs |
| `MOCKFORGE_RUNTIME_DAEMON_UPDATE_OPENAPI` | `false` | Auto-update OpenAPI spec |
| `MOCKFORGE_RUNTIME_DAEMON_CREATE_SCENARIO` | `false` | Auto-create scenarios |
| `MOCKFORGE_RUNTIME_DAEMON_WORKSPACE_DIR` | None | Workspace directory |
| `MOCKFORGE_RUNTIME_DAEMON_EXCLUDE_PATTERNS` | `/health,/metrics,/__mockforge` | Comma-separated exclusion patterns |

---

## Notifications (Slack)

| Variable | Default | Description |
|----------|---------|-------------|
| `SLACK_METHOD` | `disabled` | Slack integration method |
| `SLACK_WEBHOOK_URL` | None | Slack webhook URL |
| `SLACK_BOT_TOKEN` | None | Slack bot token |
| `SLACK_DEFAULT_CHANNEL` | None | Default Slack channel |
| `SLACK_CHANNEL` | None | Alternative Slack channel var |

---

## Kubernetes Operator

| Variable | Default | Description |
|----------|---------|-------------|
| `WATCH_NAMESPACE` | None | Kubernetes namespace to watch |

---

## Docker Detection

| Variable | Description |
|----------|-------------|
| `DOCKER_CONTAINER` | Set to indicate running in Docker (affects defaults) |
| `container` | Alternative Docker detection variable |

---

## Example .env File

```bash
# Required for Registry Server
DATABASE_URL=postgres://mockforge:password@localhost:5432/mockforge
JWT_SECRET=your-secure-jwt-secret-at-least-32-characters

# Server Configuration
PORT=8080
MOCKFORGE_HTTP_PORT=3000

# Optional: Redis for caching
REDIS_URL=redis://localhost:6379

# Optional: S3 for plugin storage
S3_BUCKET=my-plugins-bucket
S3_REGION=us-west-2
AWS_ACCESS_KEY_ID=your-access-key
AWS_SECRET_ACCESS_KEY=your-secret-key

# Optional: AI Features
MOCKFORGE_RAG_PROVIDER=openai
OPENAI_API_KEY=sk-your-openai-key

# Optional: Email
EMAIL_PROVIDER=smtp
SMTP_HOST=smtp.example.com
SMTP_PORT=587
SMTP_USERNAME=user
SMTP_PASSWORD=pass

# Logging
MOCKFORGE_LOG_LEVEL=info
RUST_LOG=info
```

---

*Last Updated: 2025-12-27*
