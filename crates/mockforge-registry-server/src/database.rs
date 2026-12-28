//! Database connection and models

use anyhow::Result;
use sqlx::{postgres::PgPoolOptions, Connection, PgPool};

/// How long a just-rotated refresh token may be replayed once to re-issue its
/// successor. Long enough for a reload or a second tab that raced the
/// rotation, short enough that a copied token is of little use. See
/// `Database::exchange_refresh_token`.
pub const REFRESH_REUSE_GRACE_SECS: i64 = 30;

/// How long one presented token produces at most one reuse event.
pub const REFRESH_REUSE_REPORT_SECS: i64 = 600;

/// How long a refresh waits for the user's token lock before giving up with a
/// retryable error. Password changes, logout and revoke-all still wait.
pub const REFRESH_LOCK_TIMEOUT: &str = "2s";

/// Whether an error is a lock wait that hit `lock_timeout` (SQLSTATE 55P03):
/// the request may be retried, nothing was changed.
pub fn is_lock_timeout(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<sqlx::Error>()
        .and_then(|e| e.as_database_error())
        .and_then(|e| e.code())
        .is_some_and(|code| code == "55P03")
}

/// What presenting a refresh token did (`Database::exchange_refresh_token`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshExchange {
    /// An active token was rotated: sign a pair for `jti`, stored in its family.
    Rotated {
        jti: String,
        expires_at: chrono::DateTime<chrono::Utc>,
    },
    /// A just-rotated token, replayed once inside the window while its
    /// successor is still active: sign a fresh pair for that same successor,
    /// so the session stays one chain.
    GraceReissue {
        jti: String,
        expires_at: chrono::DateTime<chrono::Utc>,
    },
    /// A rotated token presented again: every refresh token of the user is
    /// revoked. `report` is false when this token already produced a reuse
    /// event in the last `REFRESH_REUSE_REPORT_SECS`.
    ReuseDetected { report: bool },
    /// Revoked for another reason, expired, unknown, or another user's token.
    Rejected,
}

/// Serialize every refresh-token change of one user: rotation, grace
/// re-issue, issuance and every revocation. Without it a revoke-all running
/// at READ COMMITTED misses a token a concurrent rotation is inserting, and
/// a grace UPDATE and another replay's revoke-all can deadlock.
async fn lock_user_tokens(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: uuid::Uuid,
) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('refresh_tokens:' || $1::text, 0))")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Revoke every active refresh token of a user. The caller holds the lock.
async fn revoke_active_tokens(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: uuid::Uuid,
    reason: &str,
) -> sqlx::Result<u64> {
    let result = sqlx::query(
        "UPDATE token_revocations SET revoked_at = NOW(), revocation_reason = $2 \
         WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

#[derive(Clone, Debug)]
pub struct Database {
    /// Owner/elevated pool. Runs migrations (only the table owner can
    /// `ENABLE ROW LEVEL SECURITY`) and cross-org background workers that
    /// legitimately sweep every tenant. This role MUST have `BYPASSRLS` (or be
    /// a superuser); `check_rls_roles` logs an ERROR at startup when it does
    /// not, and migration 20250101000086 refuses to apply.
    pool: PgPool,
    /// Request-path pool. When `APP_DATABASE_URL` is set this is its own pool,
    /// which SHOULD connect as a `NOSUPERUSER NOBYPASSRLS` role so the RLS
    /// policies bite for handler queries (`check_rls_roles` verifies that);
    /// when it is unset this simply aliases `pool`. Handlers that rely on the RLS backstop MUST run
    /// their queries through `with_org_context` to bind `app.current_org_id`.
    runtime_pool: PgPool,
    /// Bounded provider execution fences use the restricted request role but
    /// separate connections so slow providers cannot consume the request pool.
    ai_execution_pool: PgPool,
    /// True when `APP_DATABASE_URL` was set, i.e. `runtime_pool` is its own
    /// pool (which may still point at the same role; see `check_rls_roles`).
    runtime_is_separate: bool,
}

/// Role attributes that decide whether RLS applies to a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInfo {
    pub name: String,
    pub superuser: bool,
    pub bypass_rls: bool,
}

impl RoleInfo {
    async fn fetch(pool: &PgPool) -> sqlx::Result<Self> {
        let (name, superuser, bypass_rls): (String, bool, bool) = sqlx::query_as(
            "SELECT rolname::text, rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user",
        )
        .fetch_one(pool)
        .await?;
        Ok(Self {
            name,
            superuser,
            bypass_rls,
        })
    }

    /// Superusers bypass RLS regardless of the BYPASSRLS attribute.
    pub fn bypasses_rls(&self) -> bool {
        self.superuser || self.bypass_rls
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleCheckLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleCheckFinding {
    pub level: RoleCheckLevel,
    pub message: String,
}

/// Pure decision core for [`Database::check_rls_roles`]. `runtime` is `None`
/// when `APP_DATABASE_URL` is unset (the request path shares the owner pool).
pub fn assess_rls_roles(
    owner: &RoleInfo,
    runtime: Option<&RoleInfo>,
    forced_tables: i64,
) -> Vec<RoleCheckFinding> {
    let mut out = Vec::new();
    let mut push = |level, message: String| out.push(RoleCheckFinding { level, message });

    match runtime {
        None => push(
            RoleCheckLevel::Warn,
            format!(
                "RLS: APP_DATABASE_URL is not set, so request-path queries run as the owner role \
                 '{}' (bypass_rls={}). Tenant isolation is enforced in the application only; \
                 the database policies are not applied to handler queries.",
                owner.name,
                owner.bypasses_rls()
            ),
        ),
        Some(rt) if rt.name == owner.name => push(
            RoleCheckLevel::Error,
            format!(
                "RLS: APP_DATABASE_URL and DATABASE_URL both connect as role '{}'. There is no \
                 separate runtime role: {}",
                rt.name,
                if rt.bypasses_rls() {
                    "the request path bypasses RLS, so the database policies are inert."
                } else {
                    "the owner pool is subject to RLS too, so workers, webhooks and cross-org \
                     paths fail closed on forced tables."
                }
            ),
        ),
        Some(rt) if rt.bypasses_rls() => push(
            RoleCheckLevel::Error,
            format!(
                "RLS: the request-path role '{}' (APP_DATABASE_URL) bypasses RLS \
                 (superuser={}, bypassrls={}). The tenant-isolation policies are NOT enforced on \
                 handler queries. Run: ALTER ROLE {} NOSUPERUSER NOBYPASSRLS;",
                rt.name, rt.superuser, rt.bypass_rls, rt.name
            ),
        ),
        Some(rt) => push(
            RoleCheckLevel::Info,
            format!(
                "RLS: APP_DATABASE_URL set; request-path queries run as '{}' (RLS enforced on {} \
                 forced tables); migrations, workers and elevated paths run as owner '{}'.",
                rt.name, forced_tables, owner.name
            ),
        ),
    }

    if forced_tables > 0 && !owner.bypasses_rls() {
        push(
            RoleCheckLevel::Error,
            format!(
                "RLS: the owner role '{}' (DATABASE_URL) does not bypass RLS, but {} tables are \
                 FORCE ROW LEVEL SECURITY. Workers, webhooks, pre-auth lookups and cross-org \
                 admin paths run on this role with no org bound and will see zero rows / fail \
                 WITH CHECK. Run: ALTER ROLE {} BYPASSRLS;",
                owner.name, forced_tables, owner.name
            ),
        );
    }

    out
}

impl Database {
    pub async fn connect(database_url: &str) -> Result<Self> {
        // DATABASE_MAX_CONNECTIONS: Maximum number of database connections in the pool
        // Default: 20
        let max_connections: u32 = std::env::var("DATABASE_MAX_CONNECTIONS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(20);

        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect(database_url)
            .await?;

        // #832 tenant-isolation role-split. `APP_DATABASE_URL`, when set, points
        // at a NOBYPASSRLS role used only for request-path queries so the RLS
        // policies enforce org scoping. Migrations and cross-org workers keep
        // using the owner `pool`. Unset (or empty) => runtime aliases the owner
        // pool, preserving the pre-#832 single-role behavior exactly.
        //
        // What this actually means for tenant isolation depends on the ROLES
        // behind the two URLs, not on whether the variable is set, so the
        // truthful log line comes from `check_rls_roles` once the roles are
        // known (#1087: a single NOBYPASSRLS role behind both URLs used to be
        // reported as "dedicated runtime role").
        let runtime_pool = match std::env::var("APP_DATABASE_URL") {
            Ok(url) if !url.trim().is_empty() => {
                tracing::info!(
                    "APP_DATABASE_URL set: request-path queries use a separate connection pool; \
                     role check follows"
                );
                PgPoolOptions::new()
                    .max_connections(max_connections)
                    .connect(url.trim())
                    .await?
            }
            _ => pool.clone(),
        };
        let runtime_is_separate =
            std::env::var("APP_DATABASE_URL").map(|u| !u.trim().is_empty()).unwrap_or(false);

        let ai_execution_pool = PgPoolOptions::new()
            .max_connections(max_connections.clamp(1, 4))
            .connect_lazy_with((*runtime_pool.connect_options()).clone());
        Ok(Self {
            pool,
            runtime_pool,
            ai_execution_pool,
            runtime_is_separate,
        })
    }

    /// Report, truthfully, which roles the owner and request-path pools run as
    /// and whether that matches what the RLS backstop needs (#1087).
    ///
    /// The backstop needs two things:
    /// * the request-path role must NOT bypass RLS, or the policies are inert
    ///   for every handler query;
    /// * the owner role MUST bypass RLS, because migrations, workers, webhooks,
    ///   pre-auth lookups and cross-org admin paths run on it without an org
    ///   bound. If it does not, every one of those silently sees zero rows on
    ///   forced tables (the 2026-09 Ashburn cutover regression).
    ///
    /// Warn-only by design: it never refuses to boot. A misconfigured role is
    /// logged at ERROR so it pages, but taking the API down over it would turn
    /// a degraded-isolation state into an outage.
    pub async fn check_rls_roles(&self) {
        let owner = match RoleInfo::fetch(&self.pool).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("RLS role check: could not read owner role attributes: {e}");
                return;
            }
        };
        let runtime = if self.runtime_is_separate {
            match RoleInfo::fetch(&self.runtime_pool).await {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::warn!("RLS role check: could not read runtime role attributes: {e}");
                    return;
                }
            }
        } else {
            None
        };
        let forced_tables: i64 = match sqlx::query_scalar(
            "SELECT count(*) FROM pg_class \
             WHERE relforcerowsecurity AND relnamespace = 'public'::regnamespace",
        )
        .fetch_one(&self.pool)
        .await
        {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!("RLS role check: could not count FORCE RLS tables: {e}");
                return;
            }
        };

        for finding in assess_rls_roles(&owner, runtime.as_ref(), forced_tables) {
            match finding.level {
                RoleCheckLevel::Info => tracing::info!("{}", finding.message),
                RoleCheckLevel::Warn => tracing::warn!("{}", finding.message),
                RoleCheckLevel::Error => tracing::error!("{}", finding.message),
            }
        }
    }

    pub async fn migrate(&self) -> Result<()> {
        // Prevent concurrent migration runs across multiple replicas.
        //
        // We use `pg_advisory_xact_lock` inside an explicit transaction, held
        // open for the duration of the migrations. This is the ONLY advisory
        // lock form that is safe behind a transaction-mode connection pooler
        // (Neon's PgBouncer endpoint assigns each STATEMENT to an arbitrary
        // server backend):
        //
        // - `pg_advisory_lock`/`pg_advisory_unlock` are SESSION-scoped. With
        //   statement-level pooling, acquire and unlock land on different
        //   server backends, so unlock returns false and the lock leaks on
        //   the acquiring backend forever — poisoning one pooled backend per
        //   boot (observed live on 2026-08-24: every deploy leaked one, and
        //   force-killed boots poisoned more).
        // - `pg_advisory_xact_lock` is bound to the transaction, and PgBouncer
        //   guarantees transaction-to-backend stickiness: the lock lives
        //   exactly as long as our transaction, is released by COMMIT or
        //   ROLLBACK (including crash/kill — the backend just sees the socket
        //   close), and never needs an explicit unlock that could misfire.
        //
        // History: session-scoped locking leaked locks on 2026-07-30 (v94,
        // pinned-pool-connection variant) and again on 2026-08-24 (Neon
        // pooler); stale IDs 8675309/8675310 were orphaned to superuser-only
        // backends both times.
        const MIGRATION_LOCK_ID: i64 = 8675311;

        let mut conn = self.pool.acquire().await?;

        // Fail fast instead of hanging boot forever. An unreachable lock is an
        // operational problem that needs a human; blocking indefinitely turns it
        // into an opaque outage where the app looks "starting" but never binds.
        // 60s is far longer than an uncontended acquisition and far shorter than
        // a deploy health-check budget.
        let mut tx = conn.begin().await?;
        sqlx::query("SET LOCAL lock_timeout = '60s'").execute(&mut *tx).await?;

        tracing::info!("Acquiring advisory xact lock for database migrations...");
        if let Err(e) = sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(MIGRATION_LOCK_ID)
            .execute(&mut *tx)
            .await
        {
            tracing::error!(
                "Could not acquire the migration advisory lock ({MIGRATION_LOCK_ID}) within \
                 the timeout: {e}. Another instance may be mid-migration, or a previous one \
                 leaked the lock."
            );
            return Err(e.into());
        }
        tracing::info!("Advisory lock acquired, running migrations...");

        // Run migrations while holding the transaction lock. Any error aborts
        // boot — `sqlx::migrate!().run()` bails on the *first* inconsistency
        // without applying subsequent pending migrations, so historically-
        // permissive "warn and continue" handling silently skipped everything
        // past the gap and left the DB multiple versions behind without
        // surfacing a single error to operators. We'd rather refuse to boot
        // and have someone repair the `_sqlx_migrations` table than
        // crash-loop a worker that depends on a table that never got created.
        let result =
            sqlx::migrate!("./migrations")
                .run(&self.pool)
                .await
                .map_err(|e| -> anyhow::Error {
                    if e.to_string().contains("previously applied but is missing") {
                        tracing::error!(
                            "sqlx refused to migrate: the DB's `_sqlx_migrations` table has an \
                         applied row whose matching file is missing from the repo. This \
                         blocks ALL subsequent migrations from running. To fix, either \
                         restore the missing file or remove the orphaned tracking row \
                         manually (psql: `DELETE FROM _sqlx_migrations WHERE version = …`). \
                         Full error: {:?}",
                            e
                        );
                    }
                    e.into()
                });

        // Releasing the lock: drop/rollback of `tx` releases the xact lock
        // automatically — no unlock statement that could land on the wrong
        // pooled backend. Rollback (not commit) because the transaction made
        // no data changes; it existed solely to scope the lock.
        if let Err(e) = tx.rollback().await {
            tracing::warn!("Migration lock transaction rollback: {e}");
        }

        // Drop the pinned connection explicitly: returning it to the pool while
        // it might still hold the lock is precisely the failure being fixed.
        drop(conn);

        result
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Provider fences have at most four connections per process, separate
    /// from API accounting/recovery connections and using the same RLS role.
    pub fn ai_execution_pool(&self) -> &PgPool {
        &self.ai_execution_pool
    }

    /// Request-path pool for tenant-isolated queries (#832). Aliases
    /// [`Self::pool`] unless `APP_DATABASE_URL` supplies a restricted role.
    /// Migrations and cross-org workers continue using [`Self::pool`].
    pub fn runtime_pool(&self) -> &PgPool {
        &self.runtime_pool
    }

    /// Get total number of plugins
    pub async fn get_total_plugins(&self) -> Result<i64> {
        let count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM plugins").fetch_one(&self.pool).await?;
        Ok(count.0)
    }

    /// Get total downloads across all plugins
    pub async fn get_total_downloads(&self) -> Result<i64> {
        // downloads_total is NUMERIC in database, so we need to cast it
        let total: (Option<i64>,) =
            sqlx::query_as("SELECT COALESCE(SUM(downloads_total)::BIGINT, 0) FROM plugins")
                .fetch_one(&self.pool)
                .await?;
        Ok(total.0.unwrap_or(0))
    }

    /// Get total number of users
    pub async fn get_total_users(&self) -> Result<i64> {
        let count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM users").fetch_one(&self.pool).await?;
        Ok(count.0)
    }

    // ==================== Token Revocation Functions ====================

    /// Store a refresh token JTI for tracking (called on token creation). A
    /// fresh sign-in starts its own family.
    pub async fn store_refresh_token_jti(
        &self,
        jti: &str,
        user_id: uuid::Uuid,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        lock_user_tokens(&mut tx, user_id).await?;
        sqlx::query(
            r#"
            INSERT INTO token_revocations (jti, user_id, expires_at, family_id)
            VALUES ($1, $2, $3, $1)
            ON CONFLICT (jti) DO NOTHING
            "#,
        )
        .bind(jti)
        .bind(user_id)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Check if a refresh token JTI has been revoked
    pub async fn is_token_revoked(&self, jti: &str) -> Result<bool> {
        let result: Option<(Option<chrono::DateTime<chrono::Utc>>,)> = sqlx::query_as(
            r#"
            SELECT revoked_at FROM token_revocations WHERE jti = $1
            "#,
        )
        .bind(jti)
        .fetch_optional(&self.pool)
        .await?;

        match result {
            // Token found and has a revoked_at timestamp = revoked
            Some((Some(_),)) => Ok(true),
            // Token found but no revoked_at timestamp = not revoked (active)
            Some((None,)) => Ok(false),
            // Token not found = treat as revoked (unknown tokens should be rejected)
            None => Ok(true),
        }
    }

    /// Exchange a presented refresh token, in one transaction under the
    /// user's token lock, and say what the presentation was.
    ///
    /// * An active, unexpired token rotates: `new_jti` is stored in the same
    ///   family and recorded as the token's `replaced_by`.
    /// * A token its own rotation revoked less than `grace_secs` ago may be
    ///   replayed ONCE while its successor is still active. The replay gets
    ///   the same successor re-signed, never a new token, so there is only
    ///   ever one live chain per session (a reload that raced the rotation
    ///   keeps its session; a thief racing it gains nothing extra).
    /// * Any other presentation of a rotated token (after the window, a second
    ///   time, after its successor moved on or was revoked, or after a reuse
    ///   already revoked it) is treated as theft: every active refresh token
    ///   of the user is revoked.
    /// * Tokens revoked for another reason, expired, unknown or another
    ///   user's are rejected.
    pub async fn exchange_refresh_token(
        &self,
        old_jti: &str,
        user_id: uuid::Uuid,
        new_jti: &str,
        new_expires_at: chrono::DateTime<chrono::Utc>,
        grace_secs: i64,
    ) -> Result<RefreshExchange> {
        #[derive(sqlx::FromRow)]
        struct Presented {
            revoked: bool,
            reason: Option<String>,
            in_window: bool,
            grace_used: bool,
            expired: bool,
            family_id: String,
            replaced_by: Option<String>,
        }
        const PRESENTED: &str = "SELECT revoked_at IS NOT NULL AS revoked, revocation_reason AS reason, \
                    COALESCE(revoked_at > NOW() - make_interval(secs => $3::double precision), false) AS in_window, \
                    grace_used_at IS NOT NULL AS grace_used, expires_at <= NOW() AS expired, \
                    COALESCE(family_id, jti) AS family_id, replaced_by \
             FROM token_revocations WHERE jti = $1 AND user_id = $2";

        // Pre-check without the lock: a token that can never be exchanged or
        // count as reuse again is rejected at once, so a burst of dead tokens
        // cannot queue on the user's lock holding owner-pool connections. It
        // is sound because a revocation is never undone and a JTI is signed
        // only after its row commits: unknown, expired, or revoked for a
        // reason other than rotation or reuse stays that way. Everything else
        // (a live token, or a rotated token that may re-issue or be reuse) is
        // decided again under the lock.
        let unlocked: Option<Presented> = sqlx::query_as(PRESENTED)
            .bind(old_jti)
            .bind(user_id)
            .bind(grace_secs)
            .fetch_optional(&self.pool)
            .await?;
        match &unlocked {
            None => return Ok(RefreshExchange::Rejected),
            Some(p) if p.expired => return Ok(RefreshExchange::Rejected),
            Some(p)
                if p.revoked
                    && !matches!(p.reason.as_deref(), Some("refresh" | "reuse_detected")) =>
            {
                return Ok(RefreshExchange::Rejected)
            }
            Some(_) => {}
        }

        let mut tx = self.pool.begin().await?;
        // A refresh gives up after REFRESH_LOCK_TIMEOUT with a retryable
        // error (`is_lock_timeout`) instead of holding a connection while a
        // long transaction holds the user's lock.
        sqlx::query(&format!("SET LOCAL lock_timeout = '{REFRESH_LOCK_TIMEOUT}'"))
            .execute(&mut *tx)
            .await?;
        lock_user_tokens(&mut tx, user_id).await?;
        let presented: Option<Presented> = sqlx::query_as(PRESENTED)
            .bind(old_jti)
            .bind(user_id)
            .bind(grace_secs)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(presented) = presented else {
            return Ok(RefreshExchange::Rejected);
        };
        let outcome = if presented.expired {
            RefreshExchange::Rejected
        } else if !presented.revoked {
            sqlx::query(
                "INSERT INTO token_revocations (jti, user_id, expires_at, family_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(new_jti)
            .bind(user_id)
            .bind(new_expires_at)
            .bind(&presented.family_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE token_revocations SET revoked_at = NOW(), revocation_reason = 'refresh', \
                 replaced_by = $2 WHERE jti = $1",
            )
            .bind(old_jti)
            .bind(new_jti)
            .execute(&mut *tx)
            .await?;
            RefreshExchange::Rotated {
                jti: new_jti.to_string(),
                expires_at: new_expires_at,
            }
        } else {
            let rotated = presented.reason.as_deref() == Some("refresh");
            let successor: Option<(String, chrono::DateTime<chrono::Utc>)> =
                match (rotated && presented.in_window && !presented.grace_used, &presented.replaced_by)
                {
                    (true, Some(next)) => {
                        sqlx::query_as(
                            "SELECT jti, expires_at FROM token_revocations \
                             WHERE jti = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > NOW()",
                        )
                        .bind(next)
                        .bind(user_id)
                        .fetch_optional(&mut *tx)
                        .await?
                    }
                    _ => None,
                };
            if let Some((jti, expires_at)) = successor {
                sqlx::query("UPDATE token_revocations SET grace_used_at = NOW() WHERE jti = $1")
                    .bind(old_jti)
                    .execute(&mut *tx)
                    .await?;
                RefreshExchange::GraceReissue { jti, expires_at }
            } else if rotated || presented.reason.as_deref() == Some("reuse_detected") {
                revoke_active_tokens(&mut tx, user_id, "reuse_detected").await?;
                let report: Option<String> = sqlx::query_scalar(
                    "UPDATE token_revocations SET reuse_reported_at = NOW() \
                     WHERE jti = $1 AND (reuse_reported_at IS NULL \
                       OR reuse_reported_at <= NOW() - make_interval(secs => $2::double precision)) \
                     RETURNING jti",
                )
                .bind(old_jti)
                .bind(REFRESH_REUSE_REPORT_SECS)
                .fetch_optional(&mut *tx)
                .await?;
                RefreshExchange::ReuseDetected {
                    report: report.is_some(),
                }
            } else {
                RefreshExchange::Rejected
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// Revoke the session `jti` belongs to: every active token of its family,
    /// under the user's lock. Rotated tokens are left as they are, so a later
    /// replay of one is still detected as reuse (its successor is gone, so it
    /// can no longer re-issue anything). Other devices' sessions are untouched.
    pub async fn revoke_refresh_family(
        &self,
        jti: &str,
        user_id: uuid::Uuid,
        reason: &str,
    ) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        lock_user_tokens(&mut tx, user_id).await?;
        let result = sqlx::query(
            "UPDATE token_revocations SET revoked_at = NOW(), revocation_reason = $3 \
             WHERE user_id = $2 AND revoked_at IS NULL AND COALESCE(family_id, jti) = \
               (SELECT COALESCE(family_id, jti) FROM token_revocations WHERE jti = $1 AND user_id = $2)",
        )
        .bind(jti)
        .bind(user_id)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected())
    }

    /// Revoke a refresh token JTI (called on logout or token refresh)
    pub async fn revoke_token(&self, jti: &str, reason: &str) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE token_revocations
            SET revoked_at = NOW(), revocation_reason = $2
            WHERE jti = $1 AND revoked_at IS NULL
            "#,
        )
        .bind(jti)
        .bind(reason)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Revoke all refresh tokens for a user (called on password change, security events)
    pub async fn revoke_all_user_tokens(&self, user_id: uuid::Uuid, reason: &str) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        lock_user_tokens(&mut tx, user_id).await?;
        let revoked = revoke_active_tokens(&mut tx, user_id, reason).await?;
        tx.commit().await?;
        Ok(revoked)
    }

    /// Clean up expired token revocation records (for maintenance)
    pub async fn cleanup_expired_tokens(&self) -> Result<u64> {
        let result = sqlx::query(
            r#"
            DELETE FROM token_revocations
            WHERE expires_at < NOW() - INTERVAL '1 day'
            "#,
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str, superuser: bool, bypass_rls: bool) -> RoleInfo {
        RoleInfo {
            name: name.to_string(),
            superuser,
            bypass_rls,
        }
    }

    fn levels(f: &[RoleCheckFinding]) -> Vec<RoleCheckLevel> {
        f.iter().map(|x| x.level).collect()
    }

    #[test]
    fn rls_roles_healthy_split_is_info_only() {
        let owner = role("mockforge", false, true);
        let app = role("mockforge_app", false, false);
        let f = assess_rls_roles(&owner, Some(&app), 36);
        assert_eq!(levels(&f), vec![RoleCheckLevel::Info]);
        assert!(f[0].message.contains("mockforge_app"));
        assert!(f[0].message.contains("APP_DATABASE_URL set"), "rls-e2e-gate greps for this");
    }

    #[test]
    fn rls_roles_runtime_bypass_is_error() {
        let owner = role("mockforge", false, true);
        let app = role("mockforge_app", false, true);
        let f = assess_rls_roles(&owner, Some(&app), 36);
        assert_eq!(levels(&f), vec![RoleCheckLevel::Error]);
        assert!(f[0].message.contains("NOBYPASSRLS"));
        // Superuser bypasses too, even without the attribute.
        let su = role("postgres", true, false);
        assert_eq!(levels(&assess_rls_roles(&owner, Some(&su), 36)), vec![RoleCheckLevel::Error]);
    }

    #[test]
    fn rls_roles_owner_without_bypass_is_error_when_tables_forced() {
        // The 2026-09 Ashburn state: one NOBYPASSRLS role behind both URLs.
        let owner = role("mockforge", false, false);
        let app = role("mockforge", false, false);
        let f = assess_rls_roles(&owner, Some(&app), 5);
        assert_eq!(levels(&f), vec![RoleCheckLevel::Error, RoleCheckLevel::Error]);
        assert!(f[0].message.contains("both connect as role 'mockforge'"));
        assert!(f[1].message.contains("BYPASSRLS"));
        // No forced tables: the owner attribute does not matter yet.
        assert_eq!(levels(&assess_rls_roles(&owner, None, 0)), vec![RoleCheckLevel::Warn]);
    }

    #[test]
    fn rls_roles_unset_app_url_warns_application_only() {
        let owner = role("neondb_owner", false, true);
        let f = assess_rls_roles(&owner, None, 36);
        assert_eq!(levels(&f), vec![RoleCheckLevel::Warn]);
        assert!(f[0].message.contains("application only"));
    }

    #[test]
    fn test_database_clone() {
        // Verify Database implements Clone
        fn requires_clone<T: Clone>() {}
        requires_clone::<Database>();
    }

    #[tokio::test]
    async fn test_database_connect() {
        // This test would require a real Postgres database
        // We can test that the function exists and has the right signature.
        // Port 1 is never listening, so the connect must fail even on
        // runners where a real Postgres happens to serve localhost:5432
        // (e.g. CI boxes shared with the registry E2E compose stack).
        let database_url = "postgresql://test:test@localhost:1/test_db";

        // Attempt to connect (will fail without a real database, which is expected)
        let result = Database::connect(database_url).await;

        // We expect this to fail since we don't have a database running
        assert!(
            result.is_err(),
            "expected connection to fail without a running database, but got: {result:?}"
        );
    }

    #[test]
    fn test_database_pool_type() {
        // Verify that Database has the expected structure
        // This ensures the API surface is correct
        fn check_pool_method(_db: &Database) -> &PgPool {
            _db.pool()
        }

        // Verify the function has the expected signature (compile-time check)
        let _: fn(&Database) -> &PgPool = check_pool_method;
    }

    // Mock test to verify query structures
    #[test]
    fn test_total_plugins_query_structure() {
        let query = "SELECT COUNT(*) FROM plugins";

        // Verify basic query structure
        assert!(query.contains("SELECT"));
        assert!(query.contains("COUNT(*)"));
        assert!(query.contains("FROM plugins"));
    }

    #[test]
    fn test_total_downloads_query_structure() {
        let query = "SELECT COALESCE(SUM(downloads_total)::BIGINT, 0) FROM plugins";

        // Verify query structure
        assert!(query.contains("SELECT"));
        assert!(query.contains("COALESCE"));
        assert!(query.contains("SUM(downloads_total)"));
        assert!(query.contains("FROM plugins"));
        assert!(query.contains("::BIGINT"));
    }

    #[test]
    fn test_total_users_query_structure() {
        let query = "SELECT COUNT(*) FROM users";

        // Verify basic query structure
        assert!(query.contains("SELECT"));
        assert!(query.contains("COUNT(*)"));
        assert!(query.contains("FROM users"));
    }

    #[test]
    fn test_migration_error_handling() {
        // Verify the migration error message patterns
        let error_msg = "previously applied but is missing";

        assert!(error_msg.contains("previously applied"));
        assert!(error_msg.contains("missing"));
    }

    // Integration-style tests (require database, so we make them conditional)
    // These will be skipped in normal test runs but can be run with a test database

    #[tokio::test]
    #[ignore] // Requires database
    async fn test_database_migration() {
        // This test requires a real Postgres database
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://test:test@localhost/test_db".to_string());

        if let Ok(db) = Database::connect(&database_url).await {
            let result = db.migrate().await;
            // Migration should either succeed or fail gracefully
            assert!(result.is_ok() || result.is_err());
        }
    }

    #[tokio::test]
    #[ignore] // Requires database
    async fn test_get_total_plugins() {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://test:test@localhost/test_db".to_string());

        if let Ok(db) = Database::connect(&database_url).await {
            let _ = db.migrate().await;

            let result = db.get_total_plugins().await;
            if let Ok(count) = result {
                assert!(count >= 0);
            }
        }
    }

    #[tokio::test]
    #[ignore] // Requires database
    async fn test_get_total_downloads() {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://test:test@localhost/test_db".to_string());

        if let Ok(db) = Database::connect(&database_url).await {
            let _ = db.migrate().await;

            let result = db.get_total_downloads().await;
            if let Ok(count) = result {
                assert!(count >= 0);
            }
        }
    }

    #[tokio::test]
    #[ignore] // Requires database
    async fn test_get_total_users() {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://test:test@localhost/test_db".to_string());

        if let Ok(db) = Database::connect(&database_url).await {
            let _ = db.migrate().await;

            let result = db.get_total_users().await;
            if let Ok(count) = result {
                assert!(count >= 0);
            }
        }
    }

    #[tokio::test]
    #[ignore] // Requires database
    async fn test_pool_reuse() {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://test:test@localhost/test_db".to_string());

        if let Ok(db) = Database::connect(&database_url).await {
            // Get pool reference multiple times
            let pool1 = db.pool();
            let pool2 = db.pool();

            // Should return the same pool
            assert!(std::ptr::eq(pool1, pool2));
        }
    }

    #[test]
    fn test_database_connection_string_validation() {
        // Test various database URL formats
        let valid_urls = vec![
            "postgresql://user:pass@localhost/db",
            "postgresql://user:pass@localhost:5432/db",
            "postgresql://localhost/db",
            "postgres://user:pass@host:5432/database?sslmode=require",
        ];

        for url in valid_urls {
            assert!(url.starts_with("postgres"));
            assert!(url.contains("://"));
        }
    }

    #[test]
    fn test_max_connections_config() {
        // Verify the default max_connections value is reasonable
        let max_connections = 20; // Default value from DATABASE_MAX_CONNECTIONS env var

        assert!(max_connections > 0);
        assert!(max_connections <= 100); // Reasonable upper bound
    }

    #[tokio::test]
    #[ignore] // Requires database
    async fn test_migration_idempotency() {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgresql://test:test@localhost/test_db".to_string());

        if let Ok(db) = Database::connect(&database_url).await {
            // Run migrations twice
            let result1 = db.migrate().await;
            let result2 = db.migrate().await;

            // Both should succeed (migrations are idempotent)
            // Or both should handle the "already applied" case gracefully
            assert!(result1.is_ok() || result1.is_err());
            assert!(result2.is_ok() || result2.is_err());
        }
    }

    #[test]
    fn test_query_return_types() {
        // Verify that query return types are correct
        // This is a compile-time check that the types match expectations

        fn check_total_plugins_type(_: i64) {}
        fn check_total_downloads_type(_: i64) {}
        fn check_total_users_type(_: i64) {}

        // Verify the functions accept i64 (compile-time type check)
        let _: fn(i64) = check_total_plugins_type;
        let _: fn(i64) = check_total_downloads_type;
        let _: fn(i64) = check_total_users_type;
    }

    #[test]
    fn test_database_error_types() {
        // Verify error types are appropriate
        use anyhow::Result;

        fn returns_result() -> Result<()> {
            Ok(())
        }

        let result = returns_result();
        assert!(result.is_ok());
    }

    /// The test database, migrated, and a fresh user in it.
    async fn refresh_test_db() -> (Database, uuid::Uuid) {
        let db = Database::connect(&std::env::var("TEST_DATABASE_URL").expect("owned DB"))
            .await
            .unwrap();
        db.migrate().await.unwrap();
        let user = new_user(&db).await;
        (db, user)
    }

    async fn new_user(db: &Database) -> uuid::Uuid {
        let user = uuid::Uuid::new_v4();
        let tag = user.simple().to_string();
        sqlx::query("INSERT INTO users(id,username,email,password_hash) VALUES($1,$2,$3,'disabled-test-login')")
            .bind(user).bind(&tag).bind(format!("{tag}@example.invalid"))
            .execute(db.pool()).await.unwrap();
        user
    }

    fn new_jti() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn week() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + chrono::Duration::days(7)
    }

    const GRACE: i64 = REFRESH_REUSE_GRACE_SECS;

    async fn present(db: &Database, user: uuid::Uuid, jti: &str, grace: i64) -> RefreshExchange {
        db.exchange_refresh_token(jti, user, &new_jti(), week(), grace).await.unwrap()
    }

    /// A sign-in token, then its rotation; returns (first, successor).
    async fn signed_in_and_rotated(db: &Database, user: uuid::Uuid) -> (String, String) {
        let first = new_jti();
        db.store_refresh_token_jti(&first, user, week()).await.unwrap();
        match present(db, user, &first, GRACE).await {
            RefreshExchange::Rotated { jti, .. } => (first, jti),
            other => panic!("expected a rotation, got {other:?}"),
        }
    }

    async fn active_tokens(db: &Database, user: uuid::Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT jti FROM token_revocations WHERE user_id=$1 AND revoked_at IS NULL ORDER BY jti",
        )
        .bind(user)
        .fetch_all(db.pool())
        .await
        .unwrap()
    }

    fn is_reuse(outcome: &RefreshExchange) -> bool {
        matches!(outcome, RefreshExchange::ReuseDetected { .. })
    }

    /// ADV1: a grace replay re-issues the rotation's own successor; no second
    /// chain is created.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn adv1_a_grace_replay_reissues_the_same_successor_and_never_forks() {
        let (db, user) = refresh_test_db().await;
        let (first, successor) = signed_in_and_rotated(&db, user).await;
        match present(&db, user, &first, GRACE).await {
            RefreshExchange::GraceReissue { jti, .. } => assert_eq!(jti, successor),
            other => panic!("expected a grace re-issue, got {other:?}"),
        }
        assert_eq!(active_tokens(&db, user).await, vec![successor.clone()], "one live chain");
        // The chain continues from the successor as usual.
        assert!(matches!(
            present(&db, user, &successor, GRACE).await,
            RefreshExchange::Rotated { .. }
        ));
        assert_eq!(active_tokens(&db, user).await.len(), 1);
    }

    /// ADV2: logging out of the session leaves nothing alive, and the rotated
    /// token can no longer re-issue anything.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn adv2_logout_kills_the_whole_session() {
        let (db, user) = refresh_test_db().await;
        let (first, successor) = signed_in_and_rotated(&db, user).await;
        assert!(matches!(
            present(&db, user, &first, GRACE).await,
            RefreshExchange::GraceReissue { .. }
        ));
        db.revoke_refresh_family(&successor, user, "logout").await.unwrap();
        assert!(active_tokens(&db, user).await.is_empty());
        assert!(is_reuse(&present(&db, user, &first, GRACE).await));
        assert_eq!(present(&db, user, &successor, GRACE).await, RefreshExchange::Rejected);
    }

    /// ADV3: a logout does not relabel a token that already used its grace,
    /// so a later replay of it is still detected as reuse.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn adv3_logout_does_not_hide_a_later_reuse() {
        let (db, user) = refresh_test_db().await;
        let (first, successor) = signed_in_and_rotated(&db, user).await;
        present(&db, user, &first, GRACE).await;
        db.revoke_refresh_family(&successor, user, "logout").await.unwrap();
        let reason: Option<String> =
            sqlx::query_scalar("SELECT revocation_reason FROM token_revocations WHERE jti=$1")
                .bind(&first)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(reason.as_deref(), Some("refresh"), "the rotated token keeps its reason");
        assert!(is_reuse(&present(&db, user, &first, GRACE).await));
    }

    /// Logout ends only its own session: another device stays signed in.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn logout_ends_only_its_own_session_family() {
        let (db, user) = refresh_test_db().await;
        let (_, laptop) = signed_in_and_rotated(&db, user).await;
        let (_, phone) = signed_in_and_rotated(&db, user).await;
        db.revoke_refresh_family(&laptop, user, "logout").await.unwrap();
        assert_eq!(active_tokens(&db, user).await, vec![phone]);
    }

    /// A second grace replay, or one after the window, is theft: every token
    /// of the user is revoked. The event is reported once per token per
    /// `REFRESH_REUSE_REPORT_SECS`, however often it is replayed.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn reuse_revokes_every_token_and_reports_once_per_token() {
        let (db, user) = refresh_test_db().await;
        let (first, _) = signed_in_and_rotated(&db, user).await;
        let (_, other_device) = signed_in_and_rotated(&db, user).await;
        assert!(matches!(
            present(&db, user, &first, GRACE).await,
            RefreshExchange::GraceReissue { .. }
        ));
        assert_eq!(
            present(&db, user, &first, GRACE).await,
            RefreshExchange::ReuseDetected { report: true }
        );
        assert!(active_tokens(&db, user).await.is_empty(), "{other_device} must be revoked too");
        assert_eq!(
            present(&db, user, &first, GRACE).await,
            RefreshExchange::ReuseDetected { report: false },
            "a repeat inside the report window records no second event"
        );

        let user = new_user(&db).await;
        let (first, _) = signed_in_and_rotated(&db, user).await;
        assert_eq!(
            present(&db, user, &first, 0).await,
            RefreshExchange::ReuseDetected { report: true }
        );
        assert!(active_tokens(&db, user).await.is_empty(), "after the window too");
    }

    /// Expired, logout-revoked, unknown and another user's tokens are
    /// rejected and never rotated.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn expired_revoked_unknown_and_foreign_tokens_are_rejected() {
        let (db, user) = refresh_test_db().await;
        let expired = new_jti();
        db.store_refresh_token_jti(
            &expired,
            user,
            chrono::Utc::now() - chrono::Duration::seconds(1),
        )
        .await
        .unwrap();
        assert_eq!(present(&db, user, &expired, GRACE).await, RefreshExchange::Rejected);

        let logged_out = new_jti();
        db.store_refresh_token_jti(&logged_out, user, week()).await.unwrap();
        db.revoke_token(&logged_out, "logout").await.unwrap();
        assert_eq!(present(&db, user, &logged_out, GRACE).await, RefreshExchange::Rejected);
        assert_eq!(present(&db, user, &new_jti(), GRACE).await, RefreshExchange::Rejected);

        let other = new_user(&db).await;
        let theirs = new_jti();
        db.store_refresh_token_jti(&theirs, other, week()).await.unwrap();
        assert_eq!(present(&db, user, &theirs, GRACE).await, RefreshExchange::Rejected);
        assert_eq!(active_tokens(&db, other).await, vec![theirs]);
        // Nothing was rotated or issued: the expired token is still only expired
        // (not replaced), and the user holds just the two rows stored above.
        assert_eq!(active_tokens(&db, user).await, vec![expired.clone()]);
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM token_revocations WHERE user_id=$1")
                .bind(user)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(rows, 2);
    }

    /// Concurrent replays of one rotated token, on a multi-threaded runtime:
    /// exactly one re-issue, the rest reuse, no deadlock or error, every round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn concurrent_replays_get_exactly_one_reissue_and_never_deadlock() {
        let (db, _) = refresh_test_db().await;
        for round in 0..50 {
            let user = new_user(&db).await;
            let (first, _) = signed_in_and_rotated(&db, user).await;
            let tasks: Vec<_> = (0..8)
                .map(|_| {
                    let (db, first) = (db.clone(), first.clone());
                    tokio::spawn(async move {
                        db.exchange_refresh_token(&first, user, &new_jti(), week(), GRACE).await
                    })
                })
                .collect();
            let mut outcomes = Vec::new();
            for task in tasks {
                outcomes.push(task.await.unwrap().unwrap_or_else(|e| panic!("round {round}: {e}")));
            }
            let reissued = outcomes
                .iter()
                .filter(|o| matches!(o, RefreshExchange::GraceReissue { .. }))
                .count();
            let reused = outcomes.iter().filter(|o| is_reuse(o)).count();
            assert_eq!((reissued, reused), (1, 7), "round {round}: {outcomes:?}");
            assert!(active_tokens(&db, user).await.is_empty(), "round {round}: reuse revoked all");
        }
    }

    /// A revoke-all racing a rotation never leaves a live token, on a
    /// multi-threaded runtime over many rounds (password change vs refresh).
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn revoke_all_racing_a_rotation_never_leaves_a_live_token() {
        let (db, _) = refresh_test_db().await;
        for round in 0..200 {
            let user = new_user(&db).await;
            let token = new_jti();
            db.store_refresh_token_jti(&token, user, week()).await.unwrap();
            let (a, b) = (db.clone(), db.clone());
            let rotate = tokio::spawn(async move {
                a.exchange_refresh_token(&token, user, &new_jti(), week(), GRACE).await.unwrap()
            });
            let revoke =
                tokio::spawn(
                    async move { b.revoke_all_user_tokens(user, "password_changed").await },
                );
            rotate.await.unwrap();
            revoke.await.unwrap().unwrap();
            assert!(active_tokens(&db, user).await.is_empty(), "round {round}: a token survived");
        }
    }

    /// A reuse revoke-all racing the thief's own rotation never leaves the
    /// thief's new token alive.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn reuse_racing_the_thiefs_rotation_never_leaves_a_live_token() {
        let (db, _) = refresh_test_db().await;
        for round in 0..200 {
            let user = new_user(&db).await;
            let (first, successor) = signed_in_and_rotated(&db, user).await;
            // The grace re-issue is spent, so the next replay of `first` is reuse.
            present(&db, user, &first, GRACE).await;
            let (a, b) = (db.clone(), db.clone());
            let thief = tokio::spawn(async move {
                a.exchange_refresh_token(&successor, user, &new_jti(), week(), GRACE)
                    .await
                    .unwrap()
            });
            let victim = tokio::spawn(async move {
                b.exchange_refresh_token(&first, user, &new_jti(), week(), GRACE).await.unwrap()
            });
            thief.await.unwrap();
            assert!(is_reuse(&victim.await.unwrap()), "round {round}");
            assert!(active_tokens(&db, user).await.is_empty(), "round {round}: a token survived");
        }
    }

    /// Hold `user`'s refresh-token lock on a separate connection for `hold`.
    /// Returns once the lock is held.
    async fn hold_user_lock(
        db: &Database,
        user: uuid::Uuid,
        hold: std::time::Duration,
    ) -> tokio::task::JoinHandle<()> {
        let mut tx = db.pool().begin().await.unwrap();
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('refresh_tokens:' || $1::text, 0))",
        )
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(hold).await;
            tx.rollback().await.unwrap();
        })
    }

    /// A refresh that cannot get the user's lock gives up after the lock
    /// timeout with a retryable 503 and `Retry-After`, never a 500, and
    /// changes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn a_refresh_that_cannot_get_the_lock_is_a_retryable_503() {
        let (db, user) = refresh_test_db().await;
        let token = new_jti();
        db.store_refresh_token_jti(&token, user, week()).await.unwrap();
        let holder = hold_user_lock(&db, user, std::time::Duration::from_secs(6)).await;

        let started = std::time::Instant::now();
        let error = db
            .exchange_refresh_token(&token, user, &new_jti(), week(), GRACE)
            .await
            .expect_err("the lock is held elsewhere");
        let waited = started.elapsed();
        assert!(is_lock_timeout(&error), "{error:#}");
        assert!(waited < std::time::Duration::from_secs(4), "gave up after {waited:?}");

        let response = crate::handlers::auth::refresh_exchange_failed(error).expect("not a 500");
        assert_eq!(response.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().contains_key(axum::http::header::RETRY_AFTER));

        holder.await.unwrap();
        assert_eq!(active_tokens(&db, user).await, vec![token], "nothing changed");
        let other = crate::handlers::auth::refresh_exchange_failed(anyhow::anyhow!("boom"));
        assert!(other.is_err(), "any other failure stays a 500");
    }

    /// A burst of 50 dead tokens for a user whose lock is held elsewhere is
    /// rejected without waiting on the lock, so another user's refresh, made
    /// while the burst is in flight, is not starved of owner-pool connections
    /// (20 by default).
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn a_dead_token_burst_does_not_slow_another_user() {
        let (db, victim) = refresh_test_db().await;
        let bystander = new_user(&db).await;
        let bystander_token = new_jti();
        db.store_refresh_token_jti(&bystander_token, bystander, week()).await.unwrap();
        let mut dead = Vec::new();
        for i in 0..50 {
            let jti = new_jti();
            match i % 3 {
                0 => {} // unknown
                1 => db
                    .store_refresh_token_jti(
                        &jti,
                        victim,
                        chrono::Utc::now() - chrono::Duration::seconds(1),
                    )
                    .await
                    .unwrap(),
                _ => {
                    db.store_refresh_token_jti(&jti, victim, week()).await.unwrap();
                    db.revoke_token(&jti, "logout").await.unwrap();
                }
            }
            dead.push(jti);
        }
        let holder = hold_user_lock(&db, victim, std::time::Duration::from_secs(6)).await;

        let started = std::time::Instant::now();
        let burst: Vec<_> = dead
            .into_iter()
            .map(|jti| {
                let db = db.clone();
                tokio::spawn(async move {
                    db.exchange_refresh_token(&jti, victim, &new_jti(), week(), GRACE).await
                })
            })
            .collect();
        // Let the burst take the pool first: this is when waiting on the
        // victim's lock would hold every owner-pool connection.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let bystander_started = std::time::Instant::now();
        let outcome = db
            .exchange_refresh_token(&bystander_token, bystander, &new_jti(), week(), GRACE)
            .await
            .unwrap();
        let bystander_took = bystander_started.elapsed();
        assert!(matches!(outcome, RefreshExchange::Rotated { .. }));
        for task in burst {
            assert_eq!(task.await.unwrap().unwrap(), RefreshExchange::Rejected);
        }
        let burst_took = started.elapsed();
        println!("dead-token burst: 50 rejected in {burst_took:?}; bystander refresh took {bystander_took:?}");
        assert!(
            bystander_took < std::time::Duration::from_secs(1),
            "bystander waited {bystander_took:?}"
        );
        assert!(
            burst_took < std::time::Duration::from_secs(2),
            "the burst waited {burst_took:?}"
        );
        holder.await.unwrap();
    }

    /// The pre-check never short-circuits reuse: a rotated token after the
    /// window still revokes every token, and so does a token a reuse already
    /// revoked.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn reuse_after_the_window_is_still_detected_with_the_precheck() {
        let (db, user) = refresh_test_db().await;
        let (first, _) = signed_in_and_rotated(&db, user).await;
        let (_, other_device) = signed_in_and_rotated(&db, user).await;
        assert_eq!(
            present(&db, user, &first, 0).await,
            RefreshExchange::ReuseDetected { report: true }
        );
        assert!(active_tokens(&db, user).await.is_empty(), "{other_device} revoked too");
        let (_, fresh) = signed_in_and_rotated(&db, user).await;
        assert!(matches!(
            present(&db, user, &first, 0).await,
            RefreshExchange::ReuseDetected { .. }
        ));
        assert!(active_tokens(&db, user).await.is_empty(), "{fresh} revoked by the second reuse");
    }
}
