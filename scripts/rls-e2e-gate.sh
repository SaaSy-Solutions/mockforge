#!/usr/bin/env bash
# RLS coverage gate (#832 / #960, design step (b)).
#
# Runs the registry-server E2E suite with the request-path pool bound to a
# NOSUPERUSER / NOBYPASSRLS role, so the RLS policies from migration
# `20250101000082_rls_tenant_isolation` are ACTIVE for every request-path
# query. Any covered-table query (projects, audit_logs, hosted_mocks,
# templates, scenarios) that runs without `app.current_org_id` bound
# fail-closes to 0 rows and the E2E assertion that depends on it fails.
#
# That is the point: this script is the forcing function for
# request-path RLS coverage. A pre-cutover audit found ~20 covered-table
# queries the store delegates to model methods on the shared pool with no
# GUC — activating the runtime role in production without covering them
# would have fail-closed live org queries. This gate makes that class of
# gap a test failure instead of an outage.
#
# Usage:
#   scripts/rls-e2e-gate.sh all            # up + test + down (CI shape)
#   scripts/rls-e2e-gate.sh up             # bring the stack up, leave it running
#   scripts/rls-e2e-gate.sh test [args..]  # run the suite against a live stack
#   scripts/rls-e2e-gate.sh control        # re-point the server at the owner pool
#                                          #   (RLS inert) to attribute a failure
#   scripts/rls-e2e-gate.sh rearm          # put it back on the NOBYPASSRLS role
#   scripts/rls-e2e-gate.sh psql-app       # psql shell as the NOBYPASSRLS role
#   scripts/rls-e2e-gate.sh fly-limits     # hosted-mock Fly limit DB tests (#1985)
#                                          #   with the request pool on that role
#   scripts/rls-e2e-gate.sh down           # tear everything down
#
# Attribution matters more than it sounds: several of these E2E suites are
# `#[ignore]`d and never run in CI, so they can carry pre-existing failures.
# `up -> test` vs `control -> test` is how you tell "RLS broke this" from
# "this was already broken".
#
# `up` + `test` is the dev loop: bring the stack up once, then re-run `test`
# after each coverage change without paying the docker/migration cost again.
#
# Requires: docker (compose v2), cargo, curl, psql.

set -euo pipefail

# `unset CDPATH` + redirect: with CDPATH set (common in interactive shells that
# export it), `cd` echoes the resolved directory on stdout, which would end up
# concatenated into REPO_ROOT via the command substitution.
unset CDPATH
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." >/dev/null && pwd)"
cd "$REPO_ROOT" >/dev/null

# ---------------------------------------------------------------------------
# Configuration. This gate owns a separate Compose project so it cannot
# contend with the baseline registry suite or another gate invocation.
# The old fixed-port/base-stack design broke required checks on PR #965;
# both lanes now use project-owned names and Docker-assigned loopback ports.
# See docker-compose.rls-gate.yml.
COMPOSE_FILE_GATE="${COMPOSE_FILE_GATE:-docker-compose.rls-gate.yml}"

# Keep concurrent runs of THIS job apart. The CI host runs several runners side
# by side, so two PRs can be in this script at the same moment. Anything global
# to the docker daemon (a fixed container name) or to the host (a fixed port) is
# a collision waiting to happen — the first version of this gate used both and
# knocked over a run with `No such container` when one teardown raced another's
# `up`.
# Ports are ephemeral, so `up` must hand them to the later `test` / `down`
# invocations — otherwise each process picks different ones and `test` looks for
# a server that isn't there. `up`/`all` allocate fresh and write this file;
# every other subcommand reads it.
STATE_FILE="${STATE_FILE:-$REPO_ROOT/.rls-gate-state}"
__SUBCMD="${1:-all}"
# Ownership is established only by this process's exclusive state claim. An
# inherited environment variable must never authorize cleanup after refusal.
OWNS_GATE_STATE=false
if { [ "$__SUBCMD" = "up" ] || [ "$__SUBCMD" = "all" ]; } && [ -e "$STATE_FILE" ]; then
  echo "error: gate state already exists at $STATE_FILE; use the recorded gate or run down first" >&2
  exit 1
fi
if [ "$__SUBCMD" != "up" ] && [ "$__SUBCMD" != "all" ] && [ -f "$STATE_FILE" ]; then
  # shellcheck disable=SC1090
  . "$STATE_FILE"
fi

# Compose project names allow only [a-z0-9_-]; hosted runners are named
# like "GitHub Actions 1000072017".
runner_slug="$(printf '%s' "${RUNNER_NAME:-local}" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9_-' '-')"
# A PID can be reused after a killed job leaves Docker resources behind.
# Keep a durable run/attempt identity plus randomness; later local subcommands
# reuse the exact project read from STATE_FILE above.
if [ -z "${COMPOSE_PROJECT_NAME:-}" ]; then
  project_uuid="$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
  [[ "$project_uuid" =~ ^[a-f0-9]{32}$ ]] || { echo "error: invalid project UUID" >&2; exit 1; }
  COMPOSE_PROJECT_NAME="rlsgate-${GITHUB_RUN_ID:-local}-${GITHUB_RUN_ATTEMPT:-0}-${project_uuid}-${runner_slug}"
fi
export COMPOSE_PROJECT_NAME

# Docker allocates service ports atomically when the requested host port is 0.
# Explicit ports still win for local use. The native server gets a free-port
# candidate and fails closed if another process binds it before startup.
pick_free_port() {
  python3 - <<'PYPORT'
import socket
s = socket.socket()
s.bind(('', 0))
print(s.getsockname()[1])
s.close()
PYPORT
}
PG_PORT="${PG_PORT:-0}"
MINIO_PORT="${MINIO_PORT:-0}"
MINIO_CONSOLE_PORT="${MINIO_CONSOLE_PORT:-0}"
REGISTRY_PORT="${REGISTRY_PORT:-$(pick_free_port)}"
export PG_PORT MINIO_PORT MINIO_CONSOLE_PORT

PG_SUPERUSER="postgres"
PG_SUPERPASS="password"
PG_DB="mockforge_registry"

# The unprivileged request-path role. Mirrors the prod role name in the #960
# rollout plan and the constant in tests/tenant_isolation_rls.rs.
APP_ROLE="${APP_ROLE:-mockforge_app}"
APP_ROLE_PASSWORD="${APP_ROLE_PASSWORD:-rls_app_pw}"

OWNER_URL="postgres://${PG_SUPERUSER}:${PG_SUPERPASS}@localhost:${PG_PORT}/${PG_DB}"
APP_URL="postgres://${APP_ROLE}:${APP_ROLE_PASSWORD}@localhost:${PG_PORT}/${PG_DB}"

STORAGE_PATH="${STORAGE_PATH:-${TMPDIR:-/tmp}/mf-rls-gate-storage}"
SERVER_LOG="${SERVER_LOG:-$REPO_ROOT/rls-gate-registry-server.log}"
SERVER_PID_FILE="${SERVER_PID_FILE:-$REPO_ROOT/rls-gate-registry-server.json}"

# Honor a shared CARGO_TARGET_DIR (worktrees commonly point at one target dir
# to avoid recompiling every registry dependency per checkout).
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
SERVER_BIN="$TARGET_DIR/debug/mockforge-registry-server"

# libtest filters (one module each in the single tests/integration binary,
# #1451) for the E2E targets the required "Registry E2E (Postgres + MinIO)" check runs.
# Kept in sync with the `Run E2E tests` step in .github/workflows/registry-e2e.yml.
E2E_TESTS=(
  workspace_content_e2e::
  signup_flow_e2e::
  marketplace_e2e::
  cloud_verification_e2e::
  cloud_ai_contract_diff_e2e::
  cloud_conformance_e2e::
  paid_flow_e2e::
  stripe_webhook_e2e::
  hosted_mock_overrides_e2e::
  audit_integrity_e2e::
  rls_coverage_e2e::
  hosted_mock_rls_routes_e2e::
  rls_join_coverage_e2e::
  query_token_e2e::
  cross_tenant_chaos_capture_e2e::
  token_scope_e2e::
  usage_attribution_e2e::
)

# Server + test env. Values are literals from registry-e2e.yml; none are secret.
export DATABASE_URL="$OWNER_URL"
export JWT_SECRET="e2e-jwt-secret-do-not-use-in-prod"
export S3_BUCKET="mockforge-plugins"
export S3_REGION="us-east-1"
export S3_ENDPOINT="http://localhost:${MINIO_PORT}"
export AWS_ACCESS_KEY_ID="minioadmin"
export AWS_SECRET_ACCESS_KEY="minioadmin"
export REGISTRY_URL="http://localhost:${REGISTRY_PORT}"
export MOCKFORGE_INTERNAL_API_TOKEN="e2e-internal-token-do-not-use-in-prod"
export STRIPE_WEBHOOK_SECRET="whsec_e2e_test_secret"
# Webhook prices map by exact id only (#1456); these are the e2e test ids.
export STRIPE_PRICE_ID_PRO="price_test_pro"
export STRIPE_PRICE_ID_TEAM="price_test_team"
export RATE_LIMIT_PER_MINUTE="100000"
export RATE_LIMIT_PER_USER="100000"

log()  { printf '\n\033[1;36m==> %s\033[0m\n' "$*"; }
warn() { printf '\033[1;33mwarn: %s\033[0m\n' "$*" >&2; }
die()  { printf '\033[1;31merror: %s\033[0m\n' "$*" >&2; exit 1; }

psql_owner() { PGPASSWORD="$PG_SUPERPASS" psql -h localhost -p "$PG_PORT" -U "$PG_SUPERUSER" -d "$PG_DB" "$@"; }
psql_app()   { PGPASSWORD="$APP_ROLE_PASSWORD" psql -h localhost -p "$PG_PORT" -U "$APP_ROLE" -d "$PG_DB" "$@"; }

# ---------------------------------------------------------------------------

require_tools() {
  local missing=()
  for t in docker cargo curl psql python3 timeout; do
    command -v "$t" >/dev/null 2>&1 || missing+=("$t")
  done
  [ ${#missing[@]} -eq 0 ] || die "missing required tools: ${missing[*]}"
}

# Health of a compose SERVICE, resolved through the project rather than a fixed
# container name.
svc_health() {
  local cid
  cid="$(docker compose -f "$COMPOSE_FILE_GATE" ps -q "$1" 2>/dev/null | head -1)"
  [ -n "$cid" ] || { echo "missing"; return; }
  docker inspect --format='{{.State.Health.Status}}' "$cid" 2>/dev/null || echo "unknown"
}

write_state() {
  local destination="$STATE_FILE"
  if [ "${1:-}" = new ]; then
    # Atomically claim the state path: a concurrent local up must not overwrite
    # another invocation's project locator or tear it down in its EXIT trap.
    (set -o noclobber; : > "$STATE_FILE") || return 1
    OWNS_GATE_STATE=true
  fi
  destination="$(mktemp "${STATE_FILE}.XXXXXX")"
  cat >"$destination" <<EOF
COMPOSE_PROJECT_NAME="$COMPOSE_PROJECT_NAME"
PG_PORT="$PG_PORT"
MINIO_PORT="$MINIO_PORT"
MINIO_CONSOLE_PORT="$MINIO_CONSOLE_PORT"
REGISTRY_PORT="$REGISTRY_PORT"
EOF
  mv -- "$destination" "$STATE_FILE"
}

require_fresh_project() {
  [[ "$COMPOSE_PROJECT_NAME" =~ ^[a-z0-9][a-z0-9_-]{1,180}$ ]] || die "invalid Compose project identity"
  local kind format existing
  # Refuse residual resources before claiming this invocation's state. Never
  # adopt or tear down a prior run's containers, networks, or volumes.
  for kind in container network volume; do
    format='{{.ID}}'
    [ "$kind" != volume ] || format='{{.Name}}'
    local args=("$kind" ls)
    [ "$kind" != container ] || args+=(--all)
    existing="$(timeout --signal=KILL 20s docker "${args[@]}" \
      --filter "label=com.docker.compose.project=$COMPOSE_PROJECT_NAME" --format "$format")" \
      || die "cannot establish fresh Compose project ownership"
    [ -z "$existing" ] || die "Compose project already exists; refusing to adopt it"
  done
}

compose_up() {
  log "Starting Postgres + MinIO ($COMPOSE_FILE_GATE)"
  # A fresh project requires no pre-emptive teardown of anything on the host.
  docker compose -f "$COMPOSE_FILE_GATE" up -d
  FIXTURE_DB_CID="$(docker compose -f "$COMPOSE_FILE_GATE" ps -q db)"
  FIXTURE_MINIO_CID="$(docker compose -f "$COMPOSE_FILE_GATE" ps -q minio)"
  local endpoint
  endpoint="$(docker compose -f "$COMPOSE_FILE_GATE" port db 5432)"
  [[ "$endpoint" =~ ^127\.0\.0\.1:[0-9]+$ ]] || die "invalid database endpoint: $endpoint"
  PG_PORT="${endpoint##*:}"
  endpoint="$(docker compose -f "$COMPOSE_FILE_GATE" port minio 9000)"
  [[ "$endpoint" =~ ^127\.0\.0\.1:[0-9]+$ ]] || die "invalid MinIO endpoint: $endpoint"
  MINIO_PORT="${endpoint##*:}"
  endpoint="$(docker compose -f "$COMPOSE_FILE_GATE" port minio 9001)"
  [[ "$endpoint" =~ ^127\.0\.0\.1:[0-9]+$ ]] || die "invalid MinIO console endpoint: $endpoint"
  MINIO_CONSOLE_PORT="${endpoint##*:}"
  export PG_PORT MINIO_PORT MINIO_CONSOLE_PORT
  OWNER_URL="postgres://${PG_SUPERUSER}:${PG_SUPERPASS}@localhost:${PG_PORT}/${PG_DB}"
  APP_URL="postgres://${APP_ROLE}:${APP_ROLE_PASSWORD}@localhost:${PG_PORT}/${PG_DB}"
  export DATABASE_URL="$OWNER_URL"
  export S3_ENDPOINT="http://localhost:${MINIO_PORT}"
  write_state

  local i
  for i in $(seq 1 60); do
    if [ "$(svc_health db)" = "healthy" ]; then
      break
    fi
    sleep 1
  done
  [ "$(svc_health db)" = "healthy" ] || die "postgres never became healthy"

  for i in $(seq 1 60); do
    if [ "$(svc_health minio)" = "healthy" ]; then
      break
    fi
    sleep 1
  done
  [ "$(svc_health minio)" = "healthy" ] || die "minio never became healthy"
  docker compose -f "$COMPOSE_FILE_GATE" logs minio-init 2>/dev/null | tail -3 || true
}

build_server() {
  log "Building mockforge-registry-server (debug)"
  cargo build -p mockforge-registry-server
}

stop_server() {
  # Only the PID and kernel start time recorded by this invocation may receive
  # a signal. A selected port is not ownership: another process can bind it.
  python3 "$REPO_ROOT/scripts/ci-owned-process.py" stop "$SERVER_PID_FILE"
}

# Boot the server and wait for /health. $1 = human label. Any extra env the
# caller exports (notably APP_DATABASE_URL) is inherited.
boot_server() {
  local label="$1"
  mkdir -p "$STORAGE_PATH"
  log "Booting registry-server ($label)"
  local pid
  pid="$(PORT="$REGISTRY_PORT" HOST="127.0.0.1" STORAGE_PATH="$STORAGE_PATH" \
    python3 "$REPO_ROOT/scripts/ci-owned-process.py" start \
      --receipt "$SERVER_PID_FILE" --log "$SERVER_LOG" -- "$SERVER_BIN")"

  local i
  for i in $(seq 1 60); do
    if ! kill -0 "$pid" 2>/dev/null; then
      tail -60 "$SERVER_LOG" || true
      die "registry-server (pid $pid) exited during startup"
    fi
    if curl -sfS "http://localhost:${REGISTRY_PORT}/health" >/dev/null 2>&1; then
      echo "registry-server healthy (pid $pid)"
      return 0
    fi
    sleep 1
  done
  tail -60 "$SERVER_LOG" || true
  die "registry-server never became healthy"
}

# Create the NOSUPERUSER / NOBYPASSRLS request-path role and grant it CRUD on
# everything the migrations created. Idempotent.
#
# Must run AFTER migrations: `GRANT .. ON ALL TABLES` only covers tables that
# exist at grant time. `ALTER DEFAULT PRIVILEGES` additionally covers anything
# a later migration adds within the same stack.
provision_app_role() {
  log "Provisioning $APP_ROLE (NOSUPERUSER NOBYPASSRLS) + grants"
  psql_owner -v ON_ERROR_STOP=1 <<SQL
DO \$\$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '${APP_ROLE}') THEN
    CREATE ROLE ${APP_ROLE} LOGIN PASSWORD '${APP_ROLE_PASSWORD}' NOSUPERUSER NOBYPASSRLS;
  END IF;
END \$\$;

-- Re-assert attributes in case a stale role survived a prior run. Without
-- NOBYPASSRLS the role silently ignores every policy and the gate false-passes.
ALTER ROLE ${APP_ROLE} NOSUPERUSER NOBYPASSRLS;

GRANT USAGE ON SCHEMA public TO ${APP_ROLE};
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ${APP_ROLE};
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO ${APP_ROLE};
ALTER DEFAULT PRIVILEGES FOR ROLE ${PG_SUPERUSER} IN SCHEMA public
  GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO ${APP_ROLE};
ALTER DEFAULT PRIVILEGES FOR ROLE ${PG_SUPERUSER} IN SCHEMA public
  GRANT USAGE, SELECT ON SEQUENCES TO ${APP_ROLE};
SQL
}

# Fail loudly if the gate is not actually armed. Without these checks a
# misprovisioned role (BYPASSRLS, or policies missing because the migration
# didn't run) produces a GREEN run that proves nothing.
verify_gate_armed() {
  log "Verifying the gate is armed"

  local bypass
  bypass="$(psql_owner -tAc "SELECT rolbypassrls FROM pg_roles WHERE rolname = '${APP_ROLE}'")"
  [ "$bypass" = "f" ] || die "$APP_ROLE has rolbypassrls=$bypass — RLS would be bypassed and the gate would false-pass"

  # Every table the migrations FORCE RLS on, as the coverage scanner reads them.
  # Checking a hard-coded handful (the original five) let the 30+ tables added
  # later go unverified: a migration that silently failed to force one of them
  # would still arm the gate.
  local tables
  tables="$(python3 "$REPO_ROOT/scripts/check_rls_coverage.py" --print-forced-tables)" \
    || die "could not read the forced-table list from scripts/check_rls_coverage.py"
  local expected
  expected="$(printf '%s\n' "$tables" | grep -c .)"
  [ "$expected" -gt 0 ] || die "scanner returned no forced tables"
  local in_list
  in_list="$(printf "'%s'," $tables)"
  in_list="${in_list%,}"

  local covered forced with_policy
  covered="$(psql_owner -tAc "SELECT count(*) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relrowsecurity AND relname IN ($in_list)")"
  [ "$covered" = "$expected" ] || die "expected RLS enabled on $expected tables, found $covered — did every RLS migration run?"
  forced="$(psql_owner -tAc "SELECT count(*) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relforcerowsecurity AND relname IN ($in_list)")"
  [ "$forced" = "$expected" ] || die "expected FORCE RLS on $expected tables, found $forced"
  with_policy="$(psql_owner -tAc "SELECT count(DISTINCT tablename) FROM pg_policies WHERE schemaname = 'public' AND tablename IN ($in_list)")"
  [ "$with_policy" = "$expected" ] || die "expected a policy on each of $expected forced tables, found $with_policy"

  # Seed one row the app role must NOT see, in a parent-scoped (join-policy)
  # table, so the probe below is a real positive control even on a freshly
  # migrated database: an EXISTS policy that matched everything would leak it.
  psql_owner -v ON_ERROR_STOP=1 -q <<'SQL' >/dev/null
DO $$
DECLARE u uuid; o uuid; w uuid;
BEGIN
  IF NOT EXISTS (SELECT 1 FROM users WHERE username = 'rls_gate_probe') THEN
    INSERT INTO users (username, email, password_hash)
      VALUES ('rls_gate_probe', 'rls-gate-probe@e2e-test.local', 'x') RETURNING id INTO u;
    INSERT INTO organizations (name, slug, owner_id) VALUES ('rls gate probe', 'rls-gate-probe', u)
      RETURNING id INTO o;
    INSERT INTO workspaces (org_id, name, created_by) VALUES (o, 'rls gate probe', u) RETURNING id INTO w;
    INSERT INTO flows (workspace_id, kind, name) VALUES (w, 'scenario', 'rls gate probe');
    INSERT INTO user_public_keys (user_id, algorithm, public_key_b64, label)
      VALUES (u, 'ed25519', 'cmxzLWdhdGUtcHJvYmUtcHVibGljLWtleS1ieXRlcyE=', 'rls gate probe');
  END IF;
  IF NOT EXISTS (SELECT 1 FROM resilience_patterns WHERE name = 'rls gate platform probe') THEN
    INSERT INTO resilience_patterns (workspace_id, kind, name, config)
      VALUES (NULL, 'retry', 'rls gate platform probe', '{}');
  END IF;
END $$;
SQL

  # Positive control on EVERY forced table: as the app role with no GUC bound
  # (org or user), each must return 0 rows. `resilience_patterns` platform rows
  # (workspace_id IS NULL) are public by design and excluded from its count.
  local t leaked
  for t in $tables; do
    if [ "$t" = "resilience_patterns" ]; then
      leaked="$(psql_app -tAc "SELECT count(*) FROM resilience_patterns WHERE workspace_id IS NOT NULL")"
    else
      leaked="$(psql_app -tAc "SELECT count(*) FROM $t")"
    fi
    [ "$leaked" = "0" ] || die "app role saw $leaked $t rows with no GUC bound — RLS is not enforcing on $t"
  done
  # Platform resilience patterns (workspace_id IS NULL) are readable by every
  # tenant but must never be writable from the request path: with or without
  # an org bound, UPDATE and DELETE must touch 0 rows.
  local probe_org pw
  probe_org="$(psql_owner -tAc "SELECT id FROM organizations WHERE slug = 'rls-gate-probe'")"
  # Runs one statement as the app role inside a rolled-back transaction with
  # app.current_org_id = $1 and prints the single integer it returns.
  app_count_as_org() {
    printf "BEGIN;\nDO \$\$ BEGIN PERFORM set_config('app.current_org_id', '%s', true); END \$\$;\n%s\nROLLBACK;\n" "$1" "$2" \
      | psql_app -tAq -v ON_ERROR_STOP=1 | grep -E '^[0-9]+$'
  }
  for pw in "" "$probe_org"; do
    local seen upd del
    seen="$(app_count_as_org "$pw" "SELECT count(*) FROM resilience_patterns WHERE name = 'rls gate platform probe';")"
    [ "$seen" = "1" ] || die "app role (org='${pw}') cannot READ the platform resilience pattern (saw $seen)"
    upd="$(app_count_as_org "$pw" "WITH u AS (UPDATE resilience_patterns SET name = 'claimed' WHERE name = 'rls gate platform probe' RETURNING 1) SELECT count(*) FROM u;")"
    [ "$upd" = "0" ] || die "app role (org='${pw}') UPDATED a platform resilience pattern ($upd rows)"
    del="$(app_count_as_org "$pw" "WITH d AS (DELETE FROM resilience_patterns WHERE name = 'rls gate platform probe' RETURNING 1) SELECT count(*) FROM d;")"
    [ "$del" = "0" ] || die "app role (org='${pw}') DELETED a platform resilience pattern ($del rows)"
  done

  local probe_flows probe_keys
  probe_flows="$(psql_owner -tAc "SELECT count(*) FROM flows WHERE name = 'rls gate probe'")"
  probe_keys="$(psql_owner -tAc "SELECT count(*) FROM user_public_keys WHERE label = 'rls gate probe'")"
  [ "$probe_flows" -ge 1 ] && [ "$probe_keys" -ge 1 ] || die "probe rows missing; the 0-row checks above prove nothing"

  echo "gate armed: $APP_ROLE is NOBYPASSRLS, $expected/$expected forced tables ENABLE+FORCE RLS with a policy, unbound reads see 0 rows on every one"
}

cmd_up() {
  require_tools
  require_fresh_project
  write_state new
  compose_up
  build_server

  # Phase 1: boot on the owner pool only. This applies the migrations (the
  # server runs them at startup) and creates every table the grants below need.
  # APP_DATABASE_URL is deliberately unset here — `Database::new` then aliases
  # runtime_pool to the owner pool, i.e. today's production behavior.
  unset APP_DATABASE_URL
  boot_server "phase 1: owner pool, applying migrations"
  stop_server

  provision_app_role
  verify_gate_armed

  # Phase 2: the real thing. Request-path queries now run as NOBYPASSRLS.
  export APP_DATABASE_URL="$APP_URL"
  boot_server "phase 2: request path on $APP_ROLE (RLS ACTIVE)"

  cat <<EOF

Stack is up with RLS ACTIVE on the request path.
  registry:  $REGISTRY_URL
  owner DB:  $OWNER_URL
  app DB:    $APP_URL
  log:       $SERVER_LOG

Next: scripts/rls-e2e-gate.sh test          (run the full suite)
      scripts/rls-e2e-gate.sh test marketplace_e2e::   (one module)
      scripts/rls-e2e-gate.sh down
EOF
}

# Re-point the ALREADY-RUNNING stack's server at the owner pool (RLS inert),
# keeping the same database and data. This is the control for attribution:
#
#   up      -> test   : does the suite pass with RLS ACTIVE?
#   control -> test   : does it pass with RLS INACTIVE?
#
# A test that fails in BOTH is a pre-existing bug, not an RLS coverage gap.
# Without this, every pre-existing failure in a suite that CI never runs
# (the marketplace ones are `#[ignore]`) looks like it was caused by RLS.
cmd_control() {
  require_tools
  stop_server
  unset APP_DATABASE_URL
  boot_server "control: owner pool, RLS INACTIVE"
  echo
  echo "Control stack up (RLS inert). Run: scripts/rls-e2e-gate.sh test [args]"
  echo "Re-arm RLS with: scripts/rls-e2e-gate.sh rearm"
}

# Put the running stack back on the NOBYPASSRLS role without redoing docker or
# migrations.
cmd_rearm() {
  require_tools
  stop_server
  verify_gate_armed
  export APP_DATABASE_URL="$APP_URL"
  boot_server "re-armed: request path on $APP_ROLE (RLS ACTIVE)"
}

cmd_test() {
  require_tools
  curl -sfS "http://localhost:${REGISTRY_PORT}/health" >/dev/null 2>&1 \
    || die "no registry-server on :${REGISTRY_PORT} — run 'scripts/rls-e2e-gate.sh up' first"

  # Confirm the running server is actually the RLS-active one. A stale server
  # from a non-gate run would make this pass for the wrong reason.
  if ! grep -q "APP_DATABASE_URL set" "$SERVER_LOG" 2>/dev/null; then
    warn "server log has no 'APP_DATABASE_URL set' line — the running server may not be RLS-active"
  fi

  local filters=()
  if [ "$#" -gt 0 ]; then
    filters=("$@")
  else
    filters=("${E2E_TESTS[@]}")
  fi

  log "Running E2E suite against the RLS-active server"
  # --test-threads=1 for the same reason as CI: the suites create orgs with
  # slugs that can collide when run concurrently.
  #
  # --no-fail-fast is important for a COVERAGE gate specifically: without it
  # cargo stops at the first failing test target, so one uncovered query hides
  # every other one behind it and you discover the gaps one slow run at a time.
  # We want the complete list in a single pass.
  cargo test --no-fail-fast -p mockforge-registry-server --test integration \
    -- --ignored --nocapture --test-threads=1 "${filters[@]}"
}

# Hosted-mock limits (#1985) are enforced in SQL that request handlers call
# on the runtime pool, so run their DB tests with that pool on the
# NOBYPASSRLS role. They share platform-wide state, hence one thread.
cmd_fly_limits() {
  require_tools
  # A running registry server's deployer would race these tests.
  if curl -sfS "http://localhost:${REGISTRY_PORT}/health" >/dev/null 2>&1; then
    die "a registry-server is up on :${REGISTRY_PORT}; its deployer races these tests. Stop it first"
  fi
  log "Running hosted mock Fly limit tests with APP_DATABASE_URL on $APP_ROLE"
  TEST_DATABASE_URL="$OWNER_URL" APP_DATABASE_URL="$APP_URL" \
    cargo test --locked -p mockforge-registry-server --lib fly_limit_tests \
    -- --ignored --nocapture --test-threads=1
}

start_evidence() {
  # Optional for the local dev loop; CI supplies a unique per-run output path.
  [ -n "${EVIDENCE_OUTPUT:-}" ] || return 0
  local args=(--project "$COMPOSE_PROJECT_NAME" --compose "$COMPOSE_FILE_GATE"
    --run-id "$GITHUB_RUN_ID" --output "$EVIDENCE_OUTPUT"
    --port "$REGISTRY_PORT" --receipt "$SERVER_PID_FILE"
    --db-cid "$FIXTURE_DB_CID" --minio-cid "$FIXTURE_MINIO_CID")
  python3 "$REPO_ROOT/scripts/ci-fixture-evidence.py" sample "${args[@]}"
  python3 "$REPO_ROOT/scripts/ci-owned-process.py" start \
    --receipt "${SERVER_PID_FILE}.monitor.json" --log "${SERVER_PID_FILE}.monitor.log" \
    -- python3 "$REPO_ROOT/scripts/ci-fixture-evidence.py" monitor "${args[@]}"
}

cmd_down() {
  log "Tearing down owned project $COMPOSE_PROJECT_NAME"
  local cleanup_rc=0
  # Attempt both narrow cleanup operations even when one fails. Keep the
  # locator/receipt if cleanup is incomplete instead of hiding a leaked stack.
  if [ -n "${EVIDENCE_OUTPUT:-}" ]; then
    python3 "$REPO_ROOT/scripts/ci-owned-process.py" stop "${SERVER_PID_FILE}.monitor.json" || cleanup_rc=$?
  fi
  stop_server || cleanup_rc=$?
  timeout --signal=KILL 60s docker compose -f "$COMPOSE_FILE_GATE" down --timeout 10 -v >/dev/null 2>&1 || cleanup_rc=$?
  if [ -n "${EVIDENCE_OUTPUT:-}" ] && [ -f "$EVIDENCE_OUTPUT" ]; then
    python3 "$REPO_ROOT/scripts/ci-fixture-evidence.py" cleaned \
      --project "$COMPOSE_PROJECT_NAME" --compose "$COMPOSE_FILE_GATE" \
      --run-id "$GITHUB_RUN_ID" --output "$EVIDENCE_OUTPUT" || cleanup_rc=$?
    python3 "$REPO_ROOT/scripts/ci-fixture-evidence.py" verify \
      --project "$COMPOSE_PROJECT_NAME" --output "$EVIDENCE_OUTPUT" || cleanup_rc=$?
  fi
  if [ "$cleanup_rc" -eq 0 ]; then
    rm -f "$STATE_FILE"
    echo "done"
  else
    warn "owned cleanup failed; retain $STATE_FILE for project $COMPOSE_PROJECT_NAME"
  fi
  return "$cleanup_rc"
}

cleanup_on_exit() {
  local original_rc=$?
  local cleanup_rc=0
  trap - EXIT
  trap '' INT TERM
  if [ "${OWNS_GATE_STATE:-false}" = true ]; then
    cmd_down || cleanup_rc=$?
  fi
  # Never turn a failed suite/setup into success or replace its diagnosis.
  if [ "$original_rc" -ne 0 ]; then
    exit "$original_rc"
  fi
  exit "$cleanup_rc"
}

cmd_psql_app() {
  log "psql as $APP_ROLE (NOBYPASSRLS). Bind an org with:"
  echo "  SELECT set_config('app.current_org_id', '<uuid>', false);"
  PGPASSWORD="$APP_ROLE_PASSWORD" psql -h localhost -p "$PG_PORT" -U "$APP_ROLE" -d "$PG_DB"
}

cmd_all() {
  local rc=0
  # set -e failures in setup and cancellation also tear down only this run.
  trap cleanup_on_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  cmd_up
  start_evidence
  cmd_test || rc=$?
  if [ "$rc" -ne 0 ]; then
    log "E2E failed under RLS — dumping server log tail"
    tail -200 "$SERVER_LOG" || true
  fi
  # The server's deployer polls pending rows and would race the Fly limit
  # tests' fixtures, so stop it first. The evidence monitor watches the
  # server's receipt and records a health_error once it is gone, so stop the
  # monitor before the server, as cmd_down does. Both stops are idempotent:
  # cmd_down in the EXIT trap still tears the stack down.
  if [ -n "${EVIDENCE_OUTPUT:-}" ]; then
    python3 "$REPO_ROOT/scripts/ci-owned-process.py" stop "${SERVER_PID_FILE}.monitor.json" || rc=$?
  fi
  stop_server || rc=$?
  cmd_fly_limits || rc=$?
  return "$rc"
}

cmd_up_transaction() {
  # Standalone setup leaves a live reusable gate only after success. A failed
  # or cancelled setup must use the same ownership-guarded cleanup as CI all.
  trap cleanup_on_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  cmd_up
  trap - EXIT INT TERM
}

case "${1:-all}" in
  up)       shift; cmd_up_transaction "$@" ;;
  test)     shift; cmd_test "$@" ;;
  control)  shift; cmd_control "$@" ;;
  rearm)    shift; cmd_rearm "$@" ;;
  down)     shift; cmd_down "$@" ;;
  psql-app) shift; cmd_psql_app "$@" ;;
  fly-limits) shift; cmd_fly_limits "$@" ;;
  all)      shift; cmd_all "$@" ;;
  *)        die "unknown subcommand '$1' (expected: all|up|test|control|rearm|down|psql-app|fly-limits)" ;;
esac
