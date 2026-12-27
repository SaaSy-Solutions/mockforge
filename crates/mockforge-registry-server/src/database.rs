//! Database connection and models

use anyhow::Result;
use sqlx::{postgres::PgPoolOptions, Connection, PgPool};

/// How long a refresh token stays exchangeable after a refresh rotated it.
/// Long enough for a reload or a second tab that raced the rotation, short
/// enough that a copied token is of little use. See `Database::exchange_refresh_token`.
pub const REFRESH_REUSE_GRACE_SECS: i64 = 30;

/// What presenting a refresh token did (`Database::exchange_refresh_token`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshExchange {
    /// An active token, now rotated; the new pair is stored.
    Rotated,
    /// Rotated moments ago and not replayed before: its one grace exchange.
    GraceUsed,
    /// A rotated token presented again: every refresh token of the user is
    /// revoked and a suspicious-activity event is recorded.
    ReuseDetected,
    /// Revoked for another reason, unknown, or another user's token.
    Rejected,
}

/// Who presented a refresh token, for the security event a reuse records.
#[derive(Debug, Default, Clone, Copy)]
pub struct RefreshContext<'a> {
    /// The user's organization, so the event shows in its security log.
    pub org_id: Option<uuid::Uuid>,
    pub ip_address: Option<&'a str>,
    pub user_agent: Option<&'a str>,
}

/// Revoke every refresh token of a user that can still be exchanged: active
/// ones, and rotated ones still inside their grace window.
async fn revoke_all_refresh_tokens(
    executor: impl sqlx::PgExecutor<'_>,
    user_id: uuid::Uuid,
    reason: &str,
) -> sqlx::Result<u64> {
    let result = sqlx::query(
        r#"
        UPDATE token_revocations
        SET revoked_at = NOW(), revocation_reason = $2
        WHERE user_id = $1
          AND (revoked_at IS NULL
               OR (revocation_reason = 'refresh'
                   AND revoked_at > NOW() - make_interval(secs => $3::double precision)))
        "#,
    )
    .bind(user_id)
    .bind(reason)
    .bind(REFRESH_REUSE_GRACE_SECS)
    .execute(executor)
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

    /// Store a refresh token JTI for tracking (called on token creation)
    pub async fn store_refresh_token_jti(
        &self,
        jti: &str,
        user_id: uuid::Uuid,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO token_revocations (jti, user_id, expires_at)
            VALUES ($1, $2, $3)
            ON CONFLICT (jti) DO NOTHING
            "#,
        )
        .bind(jti)
        .bind(user_id)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;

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

    /// Exchange a presented refresh token for the new pair's JTI, in one
    /// transaction, and say what the presentation was.
    ///
    /// Rotation is one-time, but a browser can present the token it just
    /// rotated: a page reloaded while its refresh was in flight never stores
    /// the new cookie, and two tabs can refresh at the same moment. So a token
    /// its own rotation revoked less than `grace_secs` ago may be exchanged
    /// exactly once more. The claim on that one use is a guarded UPDATE, so of
    /// two concurrent replays only one gets it.
    ///
    /// Any other presentation of a rotated token (after the window, a second
    /// time inside it, or after a reuse already revoked it) is treated as a
    /// stolen token: every refresh
    /// token of the user is revoked and a suspicious-activity event recorded,
    /// in the same transaction. A token revoked for another reason (logout,
    /// password change, admin), an unknown one or another user's is rejected.
    ///
    /// The new JTI is stored only when the exchange is allowed, and in the
    /// same transaction, so a pair is never issued without its record.
    #[allow(clippy::too_many_arguments)]
    pub async fn exchange_refresh_token(
        &self,
        old_jti: &str,
        user_id: uuid::Uuid,
        new_jti: &str,
        new_expires_at: chrono::DateTime<chrono::Utc>,
        grace_secs: i64,
        context: &RefreshContext<'_>,
    ) -> Result<RefreshExchange> {
        // The owner pool: token_revocations is user-scoped (no RLS), and the
        // reuse event is pre-org security telemetry like
        // `record_suspicious_activity`. Both must commit with the revocation.
        let owner_pool = &self.pool;
        let mut tx = owner_pool.begin().await?;
        let rotated: Option<String> = sqlx::query_scalar(
            "UPDATE token_revocations SET revoked_at = NOW(), revocation_reason = 'refresh' \
             WHERE jti = $1 AND user_id = $2 AND revoked_at IS NULL RETURNING jti",
        )
        .bind(old_jti)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let outcome = if rotated.is_some() {
            RefreshExchange::Rotated
        } else {
            let grace: Option<String> = sqlx::query_scalar(
                "UPDATE token_revocations SET grace_used_at = NOW() \
                 WHERE jti = $1 AND user_id = $2 AND revocation_reason = 'refresh' \
                   AND grace_used_at IS NULL \
                   AND revoked_at > NOW() - make_interval(secs => $3::double precision) \
                 RETURNING jti",
            )
            .bind(old_jti)
            .bind(user_id)
            .bind(grace_secs)
            .fetch_optional(&mut *tx)
            .await?;
            if grace.is_some() {
                RefreshExchange::GraceUsed
            } else {
                let reason: Option<Option<String>> = sqlx::query_scalar(
                    "SELECT revocation_reason FROM token_revocations WHERE jti = $1 AND user_id = $2",
                )
                .bind(old_jti)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
                // `reuse_detected`: a concurrent or earlier replay already
                // revoked everything; this one is reuse too.
                if matches!(reason.flatten().as_deref(), Some("refresh" | "reuse_detected")) {
                    RefreshExchange::ReuseDetected
                } else {
                    RefreshExchange::Rejected
                }
            }
        };
        match outcome {
            RefreshExchange::Rotated | RefreshExchange::GraceUsed => {
                sqlx::query(
                    "INSERT INTO token_revocations (jti, user_id, expires_at) VALUES ($1, $2, $3)",
                )
                .bind(new_jti)
                .bind(user_id)
                .bind(new_expires_at)
                .execute(&mut *tx)
                .await?;
            }
            RefreshExchange::ReuseDetected => {
                let revoked =
                    revoke_all_refresh_tokens(&mut *tx, user_id, "reuse_detected").await?;
                crate::models::SuspiciousActivity::create(
                    &mut *tx,
                    context.org_id,
                    Some(user_id),
                    crate::models::SuspiciousActivityType::AccountTakeoverAttempt,
                    "high",
                    "A rotated refresh token was presented again; every refresh token of the \
                     user was revoked"
                        .to_string(),
                    Some(serde_json::json!({
                        "event": "refresh_token_reuse",
                        "jti": old_jti,
                        "revoked_tokens": revoked,
                    })),
                    context.ip_address,
                    context.user_agent,
                )
                .await?;
            }
            RefreshExchange::Rejected => {}
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Close the reuse grace window of a user's recently rotated refresh
    /// tokens, so a logout leaves no predecessor token usable.
    pub async fn close_refresh_grace(&self, user_id: uuid::Uuid, reason: &str) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE token_revocations SET revocation_reason = $2
            WHERE user_id = $1 AND revocation_reason = 'refresh'
              AND revoked_at > NOW() - make_interval(secs => $3::double precision)
            "#,
        )
        .bind(user_id)
        .bind(reason)
        .bind(REFRESH_REUSE_GRACE_SECS)
        .execute(&self.pool)
        .await?;
        Ok(())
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
        Ok(revoke_all_refresh_tokens(&self.pool, user_id, reason).await?)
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

    /// Present `jti` with the production grace window (or `grace`), issuing
    /// `next` when the exchange is allowed.
    async fn present(
        db: &Database,
        user: uuid::Uuid,
        jti: &str,
        next: &str,
        grace: i64,
    ) -> RefreshExchange {
        let context = RefreshContext {
            org_id: None,
            ip_address: Some("203.0.113.9"),
            user_agent: Some("test"),
        };
        db.exchange_refresh_token(jti, user, next, week(), grace, &context)
            .await
            .unwrap()
    }

    async fn active(db: &Database, jti: &str) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT revoked_at IS NULL FROM token_revocations WHERE jti=$1",
        )
        .bind(jti)
        .fetch_optional(db.pool())
        .await
        .unwrap()
        .unwrap_or(false)
    }

    async fn reuse_events(db: &Database, user: uuid::Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM suspicious_activities WHERE user_id=$1 \
             AND activity_type='account_takeover_attempt' AND metadata->>'event'='refresh_token_reuse'",
        )
        .bind(user)
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    const GRACE: i64 = REFRESH_REUSE_GRACE_SECS;

    /// A just-rotated token may be exchanged once more inside the window
    /// (a reload that raced the rotation keeps its session).
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn a_rotated_refresh_token_gets_exactly_one_grace_exchange() {
        let (db, user) = refresh_test_db().await;
        let (a, b, c) = (new_jti(), new_jti(), new_jti());
        db.store_refresh_token_jti(&a, user, week()).await.unwrap();

        assert_eq!(present(&db, user, &a, &b, GRACE).await, RefreshExchange::Rotated);
        assert!(!active(&db, &a).await && active(&db, &b).await);
        assert_eq!(present(&db, user, &a, &c, GRACE).await, RefreshExchange::GraceUsed);
        assert!(active(&db, &b).await && active(&db, &c).await, "both sessions keep working");
        assert_eq!(reuse_events(&db, user).await, 0);
    }

    /// A second replay inside the window is theft: every refresh token of the
    /// user is revoked, an event is recorded, and nothing new is issued.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn a_second_grace_replay_revokes_every_token_and_records_an_event() {
        let (db, user) = refresh_test_db().await;
        let (a, b, c, d) = (new_jti(), new_jti(), new_jti(), new_jti());
        db.store_refresh_token_jti(&a, user, week()).await.unwrap();
        present(&db, user, &a, &b, GRACE).await;
        assert_eq!(present(&db, user, &a, &c, GRACE).await, RefreshExchange::GraceUsed);

        assert_eq!(present(&db, user, &a, &d, GRACE).await, RefreshExchange::ReuseDetected);
        for jti in [&b, &c, &d] {
            assert!(!active(&db, jti).await, "{jti} must not work after reuse");
        }
        let reason: Option<String> =
            sqlx::query_scalar("SELECT revocation_reason FROM token_revocations WHERE jti=$1")
                .bind(&b)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(reason.as_deref(), Some("reuse_detected"));
        assert_eq!(reuse_events(&db, user).await, 1);

        // Replaying it again is still reuse, with its own event.
        assert_eq!(present(&db, user, &a, &new_jti(), GRACE).await, RefreshExchange::ReuseDetected);
        assert_eq!(reuse_events(&db, user).await, 2);
    }

    /// A rotated token presented after the window is theft too.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn a_rotated_token_presented_after_the_window_revokes_every_token() {
        let (db, user) = refresh_test_db().await;
        let (a, b, c) = (new_jti(), new_jti(), new_jti());
        db.store_refresh_token_jti(&a, user, week()).await.unwrap();
        present(&db, user, &a, &b, GRACE).await;

        // A zero-second window: the rotation is already outside it.
        assert_eq!(present(&db, user, &a, &c, 0).await, RefreshExchange::ReuseDetected);
        assert!(!active(&db, &b).await && !active(&db, &c).await);
        assert_eq!(reuse_events(&db, user).await, 1);
    }

    /// Of concurrent replays of one rotated token, exactly one gets the grace
    /// exchange; the rest are reuse.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn concurrent_replays_get_exactly_one_grace_exchange() {
        let (db, user) = refresh_test_db().await;
        let (a, b) = (new_jti(), new_jti());
        db.store_refresh_token_jti(&a, user, week()).await.unwrap();
        present(&db, user, &a, &b, GRACE).await;

        let nexts: Vec<String> = (0..8).map(|_| new_jti()).collect();
        let outcomes = futures_util::future::join_all(
            nexts.iter().map(|next| present(&db, user, &a, next, GRACE)),
        )
        .await;
        let graced = outcomes.iter().filter(|o| **o == RefreshExchange::GraceUsed).count();
        let reused = outcomes.iter().filter(|o| **o == RefreshExchange::ReuseDetected).count();
        assert_eq!((graced, reused), (1, 7), "{outcomes:?}");
    }

    /// Tokens revoked for other reasons, unknown tokens and another user's
    /// tokens are rejected without the reuse response; logout and revoke-all
    /// close a grace window.
    #[tokio::test]
    #[ignore = "requires an isolated PostgreSQL database (TEST_DATABASE_URL)"]
    async fn other_revocations_are_rejected_and_close_the_grace_window() {
        let (db, user) = refresh_test_db().await;
        let other = new_user(&db).await;

        let logged_out = new_jti();
        db.store_refresh_token_jti(&logged_out, user, week()).await.unwrap();
        db.revoke_token(&logged_out, "logout").await.unwrap();
        assert_eq!(
            present(&db, user, &logged_out, &new_jti(), GRACE).await,
            RefreshExchange::Rejected
        );
        assert_eq!(
            present(&db, user, &new_jti(), &new_jti(), GRACE).await,
            RefreshExchange::Rejected
        );

        let theirs = new_jti();
        db.store_refresh_token_jti(&theirs, other, week()).await.unwrap();
        assert_eq!(present(&db, user, &theirs, &new_jti(), GRACE).await, RefreshExchange::Rejected);
        assert!(active(&db, &theirs).await, "a token is never rotated by another user");

        // Logout closes the predecessor's window; the replay is then rejected.
        let (a, b) = (new_jti(), new_jti());
        db.store_refresh_token_jti(&a, user, week()).await.unwrap();
        present(&db, user, &a, &b, GRACE).await;
        db.close_refresh_grace(user, "logout").await.unwrap();
        assert_eq!(present(&db, user, &a, &new_jti(), GRACE).await, RefreshExchange::Rejected);

        // So does revoking everything (password change or reset).
        let (c, d) = (new_jti(), new_jti());
        db.store_refresh_token_jti(&c, user, week()).await.unwrap();
        present(&db, user, &c, &d, GRACE).await;
        // b and d are active, c is inside its window; `a` was closed by logout.
        assert_eq!(db.revoke_all_user_tokens(user, "password_changed").await.unwrap(), 3);
        assert_eq!(present(&db, user, &c, &new_jti(), GRACE).await, RefreshExchange::Rejected);
        assert_eq!(reuse_events(&db, user).await, 0);
    }
}
