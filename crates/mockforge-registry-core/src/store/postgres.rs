//! PostgreSQL implementation of [`RegistryStore`].
//!
//! This is a thin adapter over the existing inherent methods on
//! [`crate::models::api_token::ApiToken`]. Later phases will move the SQL
//! directly into these impls and delete the inherent methods.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::{email_change_refusal, parse_modified_str};

use super::{
    AdminAnalyticsSnapshot, ConversionFunnelSnapshot, OrgSettingRow, ProjectRow, RegistryStore,
    StoreResult, SubscriptionRow, UserSettingRow,
};
use crate::error::StoreError;
use crate::models::api_token::{ApiToken, TokenScope};
use crate::models::attestation::{UserPublicKey, UserPublicKeyWithUsage};
use crate::models::audit_log::{record_audit_event, AuditEventType, AuditLog};
use crate::models::cloud_fixture::CloudFixture;
use crate::models::cloud_service::CloudService;
use crate::models::cloud_workspace::Workspace as CloudWorkspace;
use crate::models::email_change::{EmailChangeOutcome, EmailChangeRequest};
use crate::models::feature_usage::{FeatureType, FeatureUsage};
use crate::models::federation::Federation;
use crate::models::federation_scenario_activation::FederationScenarioActivation;
use crate::models::hosted_mock::{DeploymentStatus, HealthStatus, HostedMock};
use crate::models::org_template::OrgTemplate;
use crate::models::organization::{OrgMember, OrgRole, Organization, Plan};
use crate::models::osv::{OsvImportRecord, OsvMatch};
use crate::models::plugin::{PendingScanJob, Plugin, PluginSecurityScan, PluginVersion};
use crate::models::review::Review;
use crate::models::saml_assertion::SAMLAssertionId;
use crate::models::scenario::Scenario;
use crate::models::scenario_review::ScenarioReview;
use crate::models::scenario_star::ScenarioStar;
use crate::models::settings::OrgSetting;
use crate::models::sso::{SSOConfiguration, SSOProvider};
use crate::models::subscription::UsageCounter;
use crate::models::suspicious_activity::{
    record_suspicious_activity, SuspiciousActivity, SuspiciousActivityType,
};
use crate::models::template::{Template, TemplateCategory};
use crate::models::template_review::TemplateReview;
use crate::models::template_star::TemplateStar;
use crate::models::user::User;
use crate::models::verification_token::VerificationToken;
use crate::models::waitlist::WaitlistSubscriber;

/// Postgres-backed [`RegistryStore`] implementation.
#[derive(Clone)]
pub struct PgRegistryStore {
    /// Request-path pool. When the binary wires a `NOBYPASSRLS` runtime role
    /// (via `APP_DATABASE_URL`), the #832 RLS policies enforce org scoping on
    /// queries run here. Org-scoped reads route through `with_org_context` so
    /// `app.current_org_id` is bound.
    pool: PgPool,
    /// Elevated pool for the handful of legitimately cross-org queries (e.g.
    /// platform-admin analytics that count every tenant). This is the owner
    /// role, which bypasses RLS. Defaults to `pool` unless
    /// [`with_owner_pool`](Self::with_owner_pool) is called, so single-role
    /// deployments and tests are unchanged.
    owner_pool: PgPool,
}

impl PgRegistryStore {
    /// Wrap an existing [`PgPool`] in a registry store.
    ///
    /// The elevated (cross-org) pool defaults to the same pool; call
    /// [`with_owner_pool`](Self::with_owner_pool) to supply a distinct owner
    /// role when the request-path pool is a `NOBYPASSRLS` role (#832).
    pub fn new(pool: PgPool) -> Self {
        let owner_pool = pool.clone();
        Self { pool, owner_pool }
    }

    /// Supply the elevated (RLS-bypassing) owner pool used for legitimately
    /// cross-org queries. When `APP_DATABASE_URL` puts request-path queries on
    /// a `NOBYPASSRLS` role, cross-org admin analytics would otherwise
    /// fail-closed to zero; routing them here keeps them working (#832).
    #[must_use]
    pub fn with_owner_pool(mut self, owner_pool: PgPool) -> Self {
        self.owner_pool = owner_pool;
        self
    }

    /// Borrow the underlying pool. Exposed so the binary bootstrap can still
    /// share the pool with SaaS-only subsystems (deployment orchestrator,
    /// worker tasks, etc.) that have not yet been migrated to the trait.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    // ── RLS-backed tenant-isolated reads (#832) ────────────────────────────
    //
    // These mirror the existing `list_org_projects_raw` / `list_scenarios_*`
    // methods, but route through [`with_org_context`] so the query runs under
    // the `app.current_org_id` GUC and is enforced by the Postgres RLS
    // policies (migration 20250101000082). They are the demonstration that
    // real handler-style queries work through the backstop.
    //
    // Note: the `WHERE org_id = $1` filter is INTENTIONALLY OMITTED here to
    // prove the RLS policy is what isolates the rows. In production handlers
    // we keep both the app filter and the GUC (defense in depth); these
    // methods exist specifically to exercise the DB backstop in isolation.

    /// List an org's scenarios through the RLS backstop.
    ///
    /// The `scenarios` RLS policy admits both this org's rows and public
    /// (`org_id IS NULL`) rows, so this returns org-owned scenarios plus the
    /// shared public marketplace scenarios — matching the product semantics
    /// of the existing app-layer query, but enforced at the database.
    pub async fn list_scenarios_by_org_rls(&self, org_id: Uuid) -> StoreResult<Vec<Scenario>> {
        crate::store::with_org_context(&self.pool, org_id, |tx| {
            Box::pin(async move {
                let rows = sqlx::query_as::<_, Scenario>(
                    "SELECT * FROM scenarios ORDER BY created_at DESC",
                )
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows)
            })
        })
        .await
    }

    /// List an org's hosted mocks through the RLS backstop.
    ///
    /// `hosted_mocks` is strictly org-scoped (NOT NULL `org_id`); the RLS
    /// policy isolates the result without any `WHERE org_id` clause.
    pub async fn list_hosted_mocks_by_org_rls(&self, org_id: Uuid) -> StoreResult<Vec<HostedMock>> {
        crate::store::with_org_context(&self.pool, org_id, |tx| {
            Box::pin(async move {
                let rows = sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks")
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows)
            })
        })
        .await
    }
}

/// Second half of [`RegistryStore::confirm_email_change`], on the transaction
/// that function opened, with `request` locked.
async fn commit_email_change(
    conn: &mut sqlx::PgConnection,
    request: EmailChangeRequest,
) -> StoreResult<EmailChangeOutcome> {
    let user_id = request.user_id;
    if !request.is_live_at(Utc::now()) {
        retire_email_change(conn, user_id, &request.token_hash).await?;
        return Ok(EmailChangeOutcome::Stale);
    }

    // The writes to `users` can be refused by a constraint: another account
    // took the address after the request was made, or the verified-identity
    // trigger rejects the address for this account. A savepoint keeps the
    // outer transaction usable, so the dead request is still removed in the
    // same unit of work.
    const SAVEPOINT: &str = "email_change_swap";
    sqlx::query(&format!("SAVEPOINT {SAVEPOINT}")).execute(&mut *conn).await?;
    let outcome = match move_user_to_new_email(conn, user_id, &request.new_email).await {
        Ok(()) => {
            sqlx::query(&format!("RELEASE SAVEPOINT {SAVEPOINT}"))
                .execute(&mut *conn)
                .await?;
            None
        }
        Err(error) => match email_change_refusal(&error) {
            Some(refused) => {
                sqlx::query(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"))
                    .execute(&mut *conn)
                    .await?;
                Some(refused)
            }
            None => return Err(error.into()),
        },
    };

    if outcome.is_none() {
        // Links mailed to the previous address must not outlive it.
        let retired = sqlx::query(
            "UPDATE verification_tokens SET used_at = NOW() WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        tracing::info!(
            "Email change confirmed: user_id={}, retired verification tokens={}",
            user_id,
            retired
        );
    }
    retire_email_change(conn, user_id, &request.token_hash).await?;
    Ok(outcome.unwrap_or(EmailChangeOutcome::Confirmed))
}

/// The address swap, inside the savepoint of [`commit_email_change`].
///
/// Two statements on purpose. The canonical-email trigger lower-cases the
/// new address and, because the address changed, clears `is_verified`; the
/// second statement sets it again, which is what makes the new address a
/// verified sign-in.
async fn move_user_to_new_email(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    new_email: &str,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE users SET email = $2, updated_at = NOW() WHERE id = $1")
        .bind(user_id)
        .bind(new_email)
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE users SET is_verified = TRUE, updated_at = NOW() WHERE id = $1")
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Delete the request `token_hash` belongs to, and nothing else: a newer
/// request for the same user has a different token hash and must survive.
async fn retire_email_change(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    token_hash: &str,
) -> StoreResult<()> {
    sqlx::query("DELETE FROM email_change_requests WHERE user_id = $1 AND token_hash = $2")
        .bind(user_id)
        .bind(token_hash)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[async_trait]
impl RegistryStore for PgRegistryStore {
    async fn health_check(&self) -> StoreResult<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn create_api_token(
        &self,
        org_id: Uuid,
        user_id: Option<Uuid>,
        name: &str,
        scopes: &[TokenScope],
        expires_at: Option<DateTime<Utc>>,
    ) -> StoreResult<(String, ApiToken)> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                ApiToken::create(&mut **tx, org_id, user_id, name, scopes, expires_at)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_api_token_by_id(&self, token_id: Uuid) -> StoreResult<Option<ApiToken>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(
                async move { ApiToken::find_by_id(&mut **tx, token_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn list_api_tokens_by_org(&self, org_id: Uuid) -> StoreResult<Vec<ApiToken>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(
                async move { ApiToken::find_by_org(&mut **tx, org_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn find_api_token_by_prefix(
        &self,
        org_id: Uuid,
        prefix: &str,
    ) -> StoreResult<Option<ApiToken>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                ApiToken::find_by_prefix(&mut **tx, org_id, prefix).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn verify_api_token(&self, token: &str) -> StoreResult<Option<ApiToken>> {
        ApiToken::verify_token(&mut *self.owner_pool.acquire().await?, token)
            .await
            .map_err(Into::into)
    }

    async fn delete_api_token(&self, token_id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { ApiToken::delete(&mut **tx, token_id).await.map_err(Into::into) })
        })
        .await
    }

    async fn rotate_api_token(
        &self,
        token_id: Uuid,
        new_name: Option<&str>,
        delete_old: bool,
    ) -> StoreResult<(String, ApiToken, Option<ApiToken>)> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                ApiToken::rotate(tx, token_id, new_name, delete_old).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn find_api_tokens_needing_rotation(
        &self,
        org_id: Option<Uuid>,
        days_old: i64,
    ) -> StoreResult<Vec<ApiToken>> {
        crate::store::with_optional_org(&self.pool, org_id, move |tx| {
            Box::pin(async move {
                ApiToken::find_tokens_needing_rotation(&mut **tx, org_id, days_old)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn get_org_setting(&self, org_id: Uuid, key: &str) -> StoreResult<Option<OrgSetting>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(
                async move { OrgSetting::get(&mut **tx, org_id, key).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn set_org_setting(
        &self,
        org_id: Uuid,
        key: &str,
        value: serde_json::Value,
    ) -> StoreResult<OrgSetting> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgSetting::set(&mut **tx, org_id, key, value).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_org_setting(&self, org_id: Uuid, key: &str) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(
                async move { OrgSetting::delete(&mut **tx, org_id, key).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn create_organization(
        &self,
        name: &str,
        slug: &str,
        owner_id: Uuid,
        plan: Plan,
    ) -> StoreResult<Organization> {
        Organization::create(&mut *self.owner_pool.acquire().await?, name, slug, owner_id, plan)
            .await
            .map_err(Into::into)
    }

    async fn find_organization_by_id(&self, org_id: Uuid) -> StoreResult<Option<Organization>> {
        Organization::find_by_id(&self.pool, org_id).await.map_err(Into::into)
    }

    async fn find_organization_by_slug(&self, slug: &str) -> StoreResult<Option<Organization>> {
        Organization::find_by_slug(&self.pool, slug).await.map_err(Into::into)
    }

    async fn list_organizations_by_user(&self, user_id: Uuid) -> StoreResult<Vec<Organization>> {
        Organization::find_by_user(&self.owner_pool, user_id).await.map_err(Into::into)
    }

    async fn update_organization_name(&self, org_id: Uuid, name: &str) -> StoreResult<()> {
        sqlx::query("UPDATE organizations SET name = $1, updated_at = NOW() WHERE id = $2")
            .bind(name)
            .bind(org_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn update_organization_slug(&self, org_id: Uuid, slug: &str) -> StoreResult<()> {
        sqlx::query("UPDATE organizations SET slug = $1, updated_at = NOW() WHERE id = $2")
            .bind(slug)
            .bind(org_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn update_organization_plan(&self, org_id: Uuid, plan: Plan) -> StoreResult<()> {
        Organization::update_plan(&self.pool, org_id, plan).await.map_err(Into::into)
    }

    async fn organization_has_active_subscription(&self, org_id: Uuid) -> StoreResult<bool> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                    let row: (bool,) = sqlx::query_as(
                        "SELECT EXISTS(SELECT 1 FROM subscriptions WHERE org_id = $1 AND status IN ('active', 'trialing'))",
                    )
                    .bind(org_id)
                    .fetch_one(&mut **tx)
                    .await?;
                    Ok(row.0)
            })
        })
        .await
    }

    async fn delete_organization(&self, org_id: Uuid) -> StoreResult<()> {
        sqlx::query("DELETE FROM organizations WHERE id = $1")
            .bind(org_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn create_org_member(
        &self,
        org_id: Uuid,
        user_id: Uuid,
        role: OrgRole,
    ) -> StoreResult<OrgMember> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgMember::create(&mut **tx, org_id, user_id, role).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn find_org_member(&self, org_id: Uuid, user_id: Uuid) -> StoreResult<Option<OrgMember>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgMember::find(&mut **tx, org_id, user_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn list_org_members(&self, org_id: Uuid) -> StoreResult<Vec<OrgMember>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(
                async move { OrgMember::find_by_org(&mut **tx, org_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn update_org_member_role(
        &self,
        org_id: Uuid,
        user_id: Uuid,
        role: OrgRole,
    ) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgMember::update_role(&mut **tx, org_id, user_id, role)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_org_member(&self, org_id: Uuid, user_id: Uuid) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgMember::delete(&mut **tx, org_id, user_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn record_audit_event(
        &self,
        org_id: Uuid,
        user_id: Option<Uuid>,
        event_type: AuditEventType,
        description: String,
        metadata: Option<serde_json::Value>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
    ) {
        // #832: audit WRITES run on the owner pool, deliberately outside RLS.
        //
        // The row's `org_id` is an explicit argument supplied by a handler that
        // has already authorized the actor — it is not derived from connection
        // state — so the RLS `WITH CHECK` adds no authorization here. What it
        // does add is silent data loss: `record_audit_event` is fire-and-forget
        // (it only WARNs on failure), so any event whose org differs from the
        // request's bound org is dropped without surfacing to the caller. The
        // e2e gate caught exactly that on `POST /api/v1/organizations`, where
        // the GUC is still bound to the actor's existing org while the audit row
        // belongs to the org being created:
        //
        //     Failed to record audit event: new row violates row-level security
        //     policy for table "audit_logs"
        //
        // Losing audit events is a compliance problem, and an append-only audit
        // log is a system-of-record that must not be suppressed by request-scoped
        // tenancy. Writes are already constrained by the #872 append-only
        // trigger. Audit READS (`list_audit_logs`, `count_audit_logs`) stay on
        // the RLS-enforced pool — that is where cross-tenant exposure matters.
        record_audit_event(
            &self.owner_pool,
            org_id,
            user_id,
            event_type,
            description,
            metadata,
            ip_address,
            user_agent,
        )
        .await;
    }

    async fn list_audit_logs(
        &self,
        org_id: Uuid,
        limit: Option<i64>,
        offset: Option<i64>,
        event_types: &[AuditEventType],
    ) -> StoreResult<Vec<AuditLog>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), |tx| {
            Box::pin(async move {
                AuditLog::get_by_org(&mut **tx, org_id, limit, offset, event_types)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn count_audit_logs(
        &self,
        org_id: Uuid,
        event_types: &[AuditEventType],
    ) -> StoreResult<i64> {
        // #832: run under the org GUC so the audit_logs RLS policy enforces
        // isolation. The `WHERE org_id` stays as defense-in-depth.
        let event_types = event_types.to_vec();
        crate::store::with_org_context(&self.pool, org_id, move |tx| {
            Box::pin(async move {
                let mut query =
                    sqlx::QueryBuilder::new("SELECT COUNT(*) FROM audit_logs WHERE org_id = ");
                query.push_bind(org_id);

                if !event_types.is_empty() {
                    query.push(" AND event_type IN (");
                    let mut sep = query.separated(", ");
                    for et in &event_types {
                        sep.push_bind(*et);
                    }
                    query.push(")");
                }

                let count: (i64,) = query.build_query_as().fetch_one(&mut **tx).await?;
                Ok(count.0)
            })
        })
        .await
    }

    async fn record_feature_usage(
        &self,
        org_id: Uuid,
        user_id: Option<Uuid>,
        feature: FeatureType,
        metadata: Option<serde_json::Value>,
    ) {
        if let Err(e) =
            FeatureUsage::record(&self.owner_pool, org_id, user_id, feature, metadata).await
        {
            tracing::warn!("Failed to record feature usage: {}", e);
        }
    }

    async fn count_feature_usage_by_org(
        &self,
        org_id: Uuid,
        feature: FeatureType,
        days: i64,
    ) -> StoreResult<i64> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                FeatureUsage::count_by_org(&mut **tx, org_id, feature, days)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn record_suspicious_activity(
        &self,
        org_id: Option<Uuid>,
        user_id: Option<Uuid>,
        activity_type: SuspiciousActivityType,
        severity: &str,
        description: String,
        metadata: Option<serde_json::Value>,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
    ) {
        record_suspicious_activity(
            &self.owner_pool,
            org_id,
            user_id,
            activity_type,
            severity,
            description,
            metadata,
            ip_address,
            user_agent,
        )
        .await;
    }

    async fn create_user(
        &self,
        username: &str,
        email: &str,
        password_hash: &str,
    ) -> StoreResult<User> {
        User::create(&self.pool, username, email, password_hash)
            .await
            .map_err(Into::into)
    }

    async fn find_user_by_id(&self, user_id: Uuid) -> StoreResult<Option<User>> {
        User::find_by_id(&self.pool, user_id).await.map_err(Into::into)
    }

    async fn find_user_by_email(&self, email: &str) -> StoreResult<Option<User>> {
        User::find_by_email(&self.pool, email).await.map_err(Into::into)
    }

    async fn find_user_by_username(&self, username: &str) -> StoreResult<Option<User>> {
        User::find_by_username(&self.pool, username).await.map_err(Into::into)
    }

    async fn find_users_by_ids(&self, ids: &[Uuid]) -> StoreResult<Vec<User>> {
        User::find_by_ids(&self.pool, ids).await.map_err(Into::into)
    }

    async fn set_user_api_token(&self, user_id: Uuid, token: &str) -> StoreResult<()> {
        User::set_api_token(&self.pool, user_id, token).await.map_err(Into::into)
    }

    async fn enable_user_2fa(
        &self,
        user_id: Uuid,
        secret: &str,
        backup_codes: &[String],
    ) -> StoreResult<()> {
        User::enable_2fa(&self.pool, user_id, secret, backup_codes)
            .await
            .map_err(Into::into)
    }

    async fn disable_user_2fa(&self, user_id: Uuid) -> StoreResult<()> {
        User::disable_2fa(&self.pool, user_id).await.map_err(Into::into)
    }

    async fn update_user_2fa_verified(&self, user_id: Uuid) -> StoreResult<()> {
        User::update_2fa_verified(&self.pool, user_id).await.map_err(Into::into)
    }

    async fn remove_user_backup_code(&self, user_id: Uuid, code_index: usize) -> StoreResult<()> {
        User::remove_backup_code(&self.pool, user_id, code_index)
            .await
            .map_err(Into::into)
    }

    async fn find_user_by_github_id(&self, github_id: &str) -> StoreResult<Option<User>> {
        sqlx::query_as::<_, User>("SELECT * FROM users WHERE github_id = $1")
            .bind(github_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(Into::into)
    }

    async fn find_user_by_google_id(&self, google_id: &str) -> StoreResult<Option<User>> {
        sqlx::query_as::<_, User>("SELECT * FROM users WHERE google_id = $1")
            .bind(google_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(Into::into)
    }

    async fn link_user_github_account(
        &self,
        user_id: Uuid,
        github_id: &str,
        avatar_url: Option<&str>,
    ) -> StoreResult<()> {
        sqlx::query(
            "UPDATE users SET github_id = $1, auth_provider = 'github', avatar_url = $2 WHERE id = $3 AND is_verified AND (github_id IS NULL OR github_id = $1)",
        )
        .bind(github_id)
        .bind(avatar_url)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .and_then(|result| if result.rows_affected() == 1 { Ok(()) } else { Err(sqlx::Error::RowNotFound) })
        .map_err(Into::into)
    }

    async fn link_user_google_account(
        &self,
        user_id: Uuid,
        google_id: &str,
        avatar_url: Option<&str>,
    ) -> StoreResult<()> {
        sqlx::query(
            "UPDATE users SET google_id = $1, auth_provider = 'google', avatar_url = $2 WHERE id = $3 AND is_verified AND (google_id IS NULL OR google_id = $1)",
        )
        .bind(google_id)
        .bind(avatar_url)
        .bind(user_id)
        .execute(&self.pool)
        .await
        .and_then(|result| if result.rows_affected() == 1 { Ok(()) } else { Err(sqlx::Error::RowNotFound) })
        .map_err(Into::into)
    }

    async fn create_oauth_user(
        &self,
        username: &str,
        email: &str,
        password_hash: &str,
        auth_provider: &str,
        github_id: Option<&str>,
        google_id: Option<&str>,
        avatar_url: Option<&str>,
    ) -> StoreResult<User> {
        sqlx::query_as::<_, User>(
            r#"
            INSERT INTO users (username, email, password_hash, auth_provider, github_id, google_id, avatar_url, is_verified)
            VALUES ($1, $2, $3, $4, $5, $6, $7, TRUE)
            RETURNING *
            "#,
        )
        .bind(username)
        .bind(email)
        .bind(password_hash)
        .bind(auth_provider)
        .bind(github_id)
        .bind(google_id)
        .bind(avatar_url)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    async fn get_or_create_personal_org(
        &self,
        user_id: Uuid,
        username: &str,
    ) -> StoreResult<Organization> {
        Organization::get_or_create_personal_org(
            &mut *self.owner_pool.acquire().await?,
            user_id,
            username,
        )
        .await
        .map_err(Into::into)
    }

    async fn update_user_password_hash(
        &self,
        user_id: Uuid,
        password_hash: &str,
    ) -> StoreResult<()> {
        sqlx::query("UPDATE users SET password_hash = $1, updated_at = NOW() WHERE id = $2")
            .bind(password_hash)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn mark_user_verified(&self, user_id: Uuid) -> StoreResult<()> {
        sqlx::query("UPDATE users SET is_verified = TRUE, updated_at = NOW() WHERE id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn update_user_username(&self, user_id: Uuid, username: &str) -> StoreResult<User> {
        sqlx::query_as::<_, User>(
            r#"
            UPDATE users
            SET
                username = $2,
                updated_at = NOW()
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(user_id)
        .bind(username)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    async fn update_user_notification_prefs(
        &self,
        user_id: Uuid,
        email_notifications: bool,
        security_alerts: bool,
    ) -> StoreResult<()> {
        sqlx::query(
            r#"
            UPDATE users
            SET email_notifications = $2,
                security_alerts     = $3,
                updated_at          = NOW()
            WHERE id = $1
            "#,
        )
        .bind(user_id)
        .bind(email_notifications)
        .bind(security_alerts)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(Into::into)
    }

    async fn update_user_preferences(
        &self,
        user_id: Uuid,
        preferences: &serde_json::Value,
    ) -> StoreResult<()> {
        sqlx::query("UPDATE users SET preferences = $2, updated_at = NOW() WHERE id = $1")
            .bind(user_id)
            .bind(preferences)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn create_verification_token(&self, user_id: Uuid) -> StoreResult<VerificationToken> {
        VerificationToken::create(&self.pool, user_id).await.map_err(Into::into)
    }

    async fn set_verification_token_expiry_hours(
        &self,
        token_id: Uuid,
        hours: i64,
    ) -> StoreResult<()> {
        sqlx::query(
            // RegistryStore uses i64; PostgreSQL make_interval expects an int4 hours argument.
            "UPDATE verification_tokens SET expires_at = NOW() + make_interval(hours => $1::bigint::integer) WHERE id = $2",
        )
        .bind(hours)
        .bind(token_id)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(Into::into)
    }

    async fn find_verification_token_by_token(
        &self,
        token: &str,
    ) -> StoreResult<Option<VerificationToken>> {
        VerificationToken::find_by_token(&self.pool, token).await.map_err(Into::into)
    }

    async fn mark_verification_token_used(&self, token_id: Uuid) -> StoreResult<()> {
        VerificationToken::mark_as_used(&self.pool, token_id).await.map_err(Into::into)
    }

    async fn revoke_user_verification_tokens(&self, user_id: Uuid) -> StoreResult<u64> {
        let result = sqlx::query(
            "UPDATE verification_tokens SET used_at = NOW() WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    async fn find_user_auth_provider(&self, user_id: Uuid) -> StoreResult<Option<String>> {
        // `None` row means no such user; a row with a NULL column means a
        // password or enterprise-SSO account. Callers only act on the value.
        let provider: Option<Option<String>> =
            sqlx::query_scalar("SELECT auth_provider FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(provider.flatten())
    }

    // Pending email change (#1904). `email_change_requests` is policed by
    // `app.current_user_id`, so every statement below is bound to one user.

    async fn set_email_change_request(&self, request: &EmailChangeRequest) -> StoreResult<()> {
        let EmailChangeRequest {
            user_id,
            new_email,
            token_hash,
            expires_at,
            created_at,
        } = request.clone();
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    r#"
                    INSERT INTO email_change_requests (user_id, new_email, token_hash, expires_at, created_at)
                    VALUES ($1, $2, $3, $4, $5)
                    ON CONFLICT (user_id) DO UPDATE SET
                        new_email  = EXCLUDED.new_email,
                        token_hash = EXCLUDED.token_hash,
                        expires_at = EXCLUDED.expires_at,
                        created_at = EXCLUDED.created_at
                    "#,
                )
                .bind(user_id)
                .bind(new_email)
                .bind(token_hash)
                .bind(expires_at)
                .bind(created_at)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await
    }

    async fn find_email_change_request(
        &self,
        user_id: Uuid,
    ) -> StoreResult<Option<EmailChangeRequest>> {
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, EmailChangeRequest>(
                    "
                    SELECT user_id, new_email, token_hash, expires_at, created_at
                    FROM email_change_requests
                    WHERE user_id = $1
                    ",
                )
                .bind(user_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_email_change_request_by_token(
        &self,
        token_hash: &str,
    ) -> StoreResult<Option<EmailChangeRequest>> {
        // Owner pool on purpose: the confirmation link is opened without a
        // session, so there is no signed-in user to bind and the token itself
        // names the user. Every later step of the confirm runs bound to the
        // user this lookup returns.
        sqlx::query_as::<_, EmailChangeRequest>(
            "
            SELECT user_id, new_email, token_hash, expires_at, created_at
            FROM email_change_requests
            WHERE token_hash = $1
            ",
        )
        .bind(token_hash)
        .fetch_optional(&self.owner_pool)
        .await
        .map_err(Into::into)
    }

    async fn confirm_email_change(
        &self,
        user_id: Uuid,
        token_hash: &str,
        new_email: &str,
    ) -> StoreResult<EmailChangeOutcome> {
        let token_hash = token_hash.to_string();
        let new_email = new_email.to_string();
        // The request's own user (read from the row the token named) is what
        // gets bound: the confirm link is opened without a session.
        crate::store::with_user_context(&self.pool, user_id, move |tx| {
            Box::pin(async move {
                let request = sqlx::query_as::<_, EmailChangeRequest>(
                    "
                    SELECT user_id, new_email, token_hash, expires_at, created_at
                    FROM email_change_requests
                    WHERE user_id = $1 AND token_hash = $2
                    FOR UPDATE
                    ",
                )
                .bind(user_id)
                .bind(&token_hash)
                .fetch_optional(&mut **tx)
                .await?;
                match request {
                    // The row is locked for the rest of this transaction, so
                    // the request checked here is the one completed below.
                    Some(request) if request.new_email == new_email => {
                        commit_email_change(tx, request).await
                    }
                    _ => Ok(EmailChangeOutcome::Stale),
                }
            })
        })
        .await
    }

    async fn cancel_email_change(&self, user_id: Uuid) -> StoreResult<bool> {
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                let result = sqlx::query("DELETE FROM email_change_requests WHERE user_id = $1")
                    .bind(user_id)
                    .execute(&mut **tx)
                    .await?;
                Ok(result.rows_affected() > 0)
            })
        })
        .await
    }

    async fn create_federation(
        &self,
        org_id: Uuid,
        created_by: Uuid,
        name: &str,
        description: &str,
        services: &serde_json::Value,
    ) -> StoreResult<Federation> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                Federation::create(&mut **tx, org_id, created_by, name, description, services)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_federation_by_id(&self, id: Uuid) -> StoreResult<Option<Federation>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { Federation::find_by_id(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn list_federations_by_org(&self, org_id: Uuid) -> StoreResult<Vec<Federation>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(
                async move { Federation::find_by_org(&mut **tx, org_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn update_federation(
        &self,
        id: Uuid,
        name: Option<&str>,
        description: Option<&str>,
        services: Option<&serde_json::Value>,
    ) -> StoreResult<Option<Federation>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                Federation::update(&mut **tx, id, name, description, services)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_federation(&self, id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { Federation::delete(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn create_federation_scenario_activation(
        &self,
        federation_id: Uuid,
        scenario_id: Option<Uuid>,
        scenario_name: &str,
        manifest_snapshot: &serde_json::Value,
        service_overrides: &serde_json::Value,
        per_service_state: &serde_json::Value,
        activated_by: Uuid,
    ) -> StoreResult<FederationScenarioActivation> {
        let scenario_name = scenario_name.to_string();
        let manifest_snapshot = manifest_snapshot.clone();
        let service_overrides = service_overrides.clone();
        let per_service_state = per_service_state.clone();
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, FederationScenarioActivation>(
                    r#"
                    INSERT INTO federation_scenario_activations (
                        federation_id, scenario_id, scenario_name,
                        manifest_snapshot, service_overrides, per_service_state,
                        activated_by
                    )
                    VALUES ($1, $2, $3, $4, $5, $6, $7)
                    RETURNING *
                    "#,
                )
                .bind(federation_id)
                .bind(scenario_id)
                .bind(scenario_name)
                .bind(manifest_snapshot)
                .bind(service_overrides)
                .bind(per_service_state)
                .bind(activated_by)
                .fetch_one(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_active_federation_scenario_activation(
        &self,
        federation_id: Uuid,
    ) -> StoreResult<Option<FederationScenarioActivation>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, FederationScenarioActivation>(
                    r#"
                    SELECT * FROM federation_scenario_activations
                    WHERE federation_id = $1 AND status = 'active'
                    "#,
                )
                .bind(federation_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn deactivate_federation_scenario_activation(
        &self,
        id: Uuid,
    ) -> StoreResult<Option<FederationScenarioActivation>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, FederationScenarioActivation>(
                    r#"
                    UPDATE federation_scenario_activations
                    SET status = 'deactivated', deactivated_at = NOW()
                    WHERE id = $1 AND status = 'active'
                    RETURNING *
                    "#,
                )
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn update_federation_scenario_per_service_state(
        &self,
        id: Uuid,
        per_service_state: &serde_json::Value,
    ) -> StoreResult<Option<FederationScenarioActivation>> {
        let per_service_state = per_service_state.clone();
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, FederationScenarioActivation>(
                    r#"
                    UPDATE federation_scenario_activations
                    SET per_service_state = $2
                    WHERE id = $1
                    RETURNING *
                    "#,
                )
                .bind(id)
                .bind(per_service_state)
                .fetch_optional(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_active_federation_scenarios_for_workspace(
        &self,
        workspace_id: Uuid,
    ) -> StoreResult<Vec<FederationScenarioActivation>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                // JSONB `@>` is a containment check — matches when the services array
                // contains an object whose `workspace_id` equals the target. Indexable
                // via a GIN index on `federations.services` (not currently present,
                // can be added if poll latency becomes an issue).
                sqlx::query_as::<_, FederationScenarioActivation>(
                    r#"
                        SELECT a.*
                        FROM federation_scenario_activations a
                        JOIN federations f ON f.id = a.federation_id
                        WHERE a.status = 'active'
                          AND f.services @> jsonb_build_array(
                                  jsonb_build_object('workspace_id', $1::text)
                              )
                        "#,
                )
                .bind(workspace_id.to_string())
                .fetch_all(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn list_unresolved_suspicious_activities(
        &self,
        org_id: Option<Uuid>,
        user_id: Option<Uuid>,
        severity: Option<&str>,
        limit: Option<i64>,
    ) -> StoreResult<Vec<SuspiciousActivity>> {
        crate::store::with_optional_org(&self.pool, org_id, move |tx| {
            Box::pin(async move {
                SuspiciousActivity::get_unresolved(&mut **tx, org_id, user_id, severity, limit)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn count_unresolved_suspicious_activities(&self, org_id: Uuid) -> StoreResult<i64> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                    let row: (i64,) = sqlx::query_as(
                        "SELECT COUNT(*) FROM suspicious_activities WHERE org_id = $1 AND resolved = FALSE",
                    )
                    .bind(org_id)
                    .fetch_one(&mut **tx)
                    .await?;
                    Ok(row.0)
            })
        })
        .await
    }

    async fn resolve_suspicious_activity(
        &self,
        org_id: Uuid,
        activity_id: Uuid,
        resolved_by: Uuid,
    ) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                let affected =
                    SuspiciousActivity::resolve(&mut **tx, org_id, activity_id, resolved_by)
                        .await
                        .map_err(StoreError::from)?;
                if affected == 0 {
                    return Err(StoreError::NotFound);
                }
                Ok(())
            })
        })
        .await
    }

    async fn create_cloud_workspace(
        &self,
        org_id: Uuid,
        created_by: Uuid,
        name: &str,
        description: &str,
    ) -> StoreResult<CloudWorkspace> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudWorkspace::create(&mut **tx, org_id, created_by, name, description)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_cloud_workspace_by_id(&self, id: Uuid) -> StoreResult<Option<CloudWorkspace>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(
                async move { CloudWorkspace::find_by_id(&mut **tx, id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn list_cloud_workspaces_by_org(&self, org_id: Uuid) -> StoreResult<Vec<CloudWorkspace>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudWorkspace::find_by_org(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn update_cloud_workspace(
        &self,
        id: Uuid,
        name: Option<&str>,
        description: Option<&str>,
        is_active: Option<bool>,
        settings: Option<&serde_json::Value>,
    ) -> StoreResult<Option<CloudWorkspace>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                CloudWorkspace::update(&mut **tx, id, name, description, is_active, settings)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_cloud_workspace(&self, id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { CloudWorkspace::delete(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn create_cloud_service(
        &self,
        org_id: Uuid,
        workspace_id: Option<Uuid>,
        created_by: Uuid,
        name: &str,
        description: &str,
        base_url: &str,
    ) -> StoreResult<CloudService> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudService::create(
                    &mut **tx,
                    org_id,
                    workspace_id,
                    created_by,
                    name,
                    description,
                    base_url,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_cloud_service_by_id(&self, id: Uuid) -> StoreResult<Option<CloudService>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(
                async move { CloudService::find_by_id(&mut **tx, id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn list_cloud_services_by_org(&self, org_id: Uuid) -> StoreResult<Vec<CloudService>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudService::find_by_org(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn list_cloud_services_by_workspace(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
    ) -> StoreResult<Vec<CloudService>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudService::find_by_workspace(&mut **tx, org_id, workspace_id)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn update_cloud_service(
        &self,
        id: Uuid,
        name: Option<&str>,
        description: Option<&str>,
        base_url: Option<&str>,
        enabled: Option<bool>,
        tags: Option<&serde_json::Value>,
        routes: Option<&serde_json::Value>,
        workspace_id: Option<Option<Uuid>>,
    ) -> StoreResult<Option<CloudService>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                CloudService::update(
                    &mut **tx,
                    id,
                    name,
                    description,
                    base_url,
                    enabled,
                    tags,
                    routes,
                    workspace_id,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_cloud_service(&self, id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { CloudService::delete(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn create_cloud_fixture(
        &self,
        org_id: Uuid,
        created_by: Uuid,
        name: &str,
        description: &str,
        path: &str,
        method: &str,
        content: Option<&serde_json::Value>,
        protocol: Option<&str>,
        tags: Option<&serde_json::Value>,
        workspace_id: Option<Uuid>,
        route_path: Option<&str>,
    ) -> StoreResult<CloudFixture> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudFixture::create(
                    &mut **tx,
                    org_id,
                    created_by,
                    name,
                    description,
                    path,
                    method,
                    content,
                    protocol,
                    tags,
                    workspace_id,
                    route_path,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_cloud_fixture_by_id(&self, id: Uuid) -> StoreResult<Option<CloudFixture>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(
                async move { CloudFixture::find_by_id(&mut **tx, id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn list_cloud_fixtures_by_org(
        &self,
        org_id: Uuid,
        workspace_id: Option<Uuid>,
    ) -> StoreResult<Vec<CloudFixture>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudFixture::find_by_org(&mut **tx, org_id, workspace_id)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn update_cloud_fixture(
        &self,
        id: Uuid,
        name: Option<&str>,
        description: Option<&str>,
        path: Option<&str>,
        method: Option<&str>,
        content: Option<&serde_json::Value>,
        protocol: Option<&str>,
        tags: Option<&serde_json::Value>,
        route_path: Option<&str>,
        workspace_id: Option<Option<Uuid>>,
    ) -> StoreResult<Option<CloudFixture>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move {
                CloudFixture::update(
                    &mut **tx,
                    id,
                    name,
                    description,
                    path,
                    method,
                    content,
                    protocol,
                    tags,
                    route_path,
                    workspace_id,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_cloud_fixture(&self, id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { CloudFixture::delete(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn delete_cloud_fixtures_bulk(
        &self,
        org_id: Uuid,
        ids: &[Uuid],
    ) -> StoreResult<Vec<Uuid>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                CloudFixture::delete_many(&mut **tx, org_id, ids).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn create_hosted_mock(
        &self,
        org_id: Uuid,
        project_id: Option<Uuid>,
        name: &str,
        slug: &str,
        description: Option<&str>,
        config_json: serde_json::Value,
        openapi_spec_url: Option<&str>,
        region: Option<&str>,
    ) -> StoreResult<HostedMock> {
        crate::store::with_optional_org(&self.pool, Some(org_id), |tx| {
            Box::pin(async move {
                HostedMock::create(
                    &mut **tx,
                    org_id,
                    project_id,
                    name,
                    slug,
                    description,
                    config_json,
                    openapi_spec_url,
                    region,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn create_hosted_mock_scoped(
        &self,
        input: crate::models::hosted_mock::HostedMockCreation<'_>,
    ) -> StoreResult<HostedMock> {
        crate::store::with_optional_org(&self.pool, Some(input.org_id), |tx| {
            Box::pin(async move {
                HostedMock::create_scoped(&mut **tx, input).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn find_hosted_mock_by_id(&self, id: Uuid) -> StoreResult<Option<HostedMock>> {
        crate::store::with_current_org(&self.pool, |tx| {
            Box::pin(async move { HostedMock::find_by_id(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn find_hosted_mock_by_slug(
        &self,
        org_id: Uuid,
        slug: &str,
    ) -> StoreResult<Option<HostedMock>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), |tx| {
            Box::pin(async move {
                HostedMock::find_by_slug(&mut **tx, org_id, slug).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn list_hosted_mocks_by_org(&self, org_id: Uuid) -> StoreResult<Vec<HostedMock>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), |tx| {
            Box::pin(
                async move { HostedMock::find_by_org(&mut **tx, org_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn update_hosted_mock_status(
        &self,
        id: Uuid,
        status: DeploymentStatus,
        error_message: Option<&str>,
    ) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, |tx| {
            Box::pin(async move {
                HostedMock::update_status(&mut **tx, id, status, error_message)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn update_hosted_mock_urls(
        &self,
        id: Uuid,
        deployment_url: Option<&str>,
        internal_url: Option<&str>,
    ) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, |tx| {
            Box::pin(async move {
                HostedMock::update_urls(&mut **tx, id, deployment_url, internal_url)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn update_hosted_mock_health(
        &self,
        id: Uuid,
        health_status: HealthStatus,
        health_check_url: Option<&str>,
    ) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, |tx| {
            Box::pin(async move {
                HostedMock::update_health(&mut **tx, id, health_status, health_check_url)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_hosted_mock(&self, id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, |tx| {
            Box::pin(async move { HostedMock::delete(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn subscribe_waitlist(
        &self,
        email: &str,
        source: &str,
    ) -> StoreResult<WaitlistSubscriber> {
        WaitlistSubscriber::subscribe(&self.pool, email, source)
            .await
            .map_err(Into::into)
    }

    async fn unsubscribe_waitlist_by_token(&self, token: Uuid) -> StoreResult<bool> {
        WaitlistSubscriber::unsubscribe_by_token(&self.pool, token)
            .await
            .map_err(Into::into)
    }

    async fn get_or_create_current_usage_counter(&self, org_id: Uuid) -> StoreResult<UsageCounter> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                UsageCounter::get_or_create_current(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn list_usage_counters_by_org(&self, org_id: Uuid) -> StoreResult<Vec<UsageCounter>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                UsageCounter::get_all_for_org(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn find_sso_config_by_org(&self, org_id: Uuid) -> StoreResult<Option<SSOConfiguration>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SSOConfiguration::find_by_org(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn find_sso_config_by_email_domain(
        &self,
        domain: &str,
    ) -> StoreResult<Option<(SSOConfiguration, String)>> {
        SSOConfiguration::find_by_email_domain(&self.owner_pool, domain)
            .await
            .map_err(Into::into)
    }

    async fn upsert_sso_config(
        &self,
        org_id: Uuid,
        provider: SSOProvider,
        saml_entity_id: Option<&str>,
        saml_sso_url: Option<&str>,
        saml_slo_url: Option<&str>,
        saml_x509_cert: Option<&str>,
        saml_name_id_format: Option<&str>,
        attribute_mapping: Option<serde_json::Value>,
        require_signed_assertions: bool,
        require_signed_responses: bool,
        allow_unsolicited_responses: bool,
        oidc_issuer_url: Option<&str>,
        oidc_client_id: Option<&str>,
        oidc_client_secret: Option<&str>,
        email_domain: Option<&str>,
    ) -> StoreResult<SSOConfiguration> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SSOConfiguration::upsert(
                    &mut **tx,
                    org_id,
                    provider,
                    saml_entity_id,
                    saml_sso_url,
                    saml_slo_url,
                    saml_x509_cert,
                    saml_name_id_format,
                    attribute_mapping,
                    require_signed_assertions,
                    require_signed_responses,
                    allow_unsolicited_responses,
                    oidc_issuer_url,
                    oidc_client_id,
                    oidc_client_secret,
                    email_domain,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn enable_sso_config(&self, org_id: Uuid) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SSOConfiguration::enable(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn disable_sso_config(&self, org_id: Uuid) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SSOConfiguration::disable(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_sso_config(&self, org_id: Uuid) -> StoreResult<()> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SSOConfiguration::delete(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn is_saml_assertion_used(&self, assertion_id: &str, org_id: Uuid) -> StoreResult<bool> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SAMLAssertionId::is_used(&mut **tx, assertion_id, org_id)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn record_saml_assertion_used(
        &self,
        assertion_id: &str,
        org_id: Uuid,
        user_id: Option<Uuid>,
        name_id: Option<&str>,
        issued_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> StoreResult<SAMLAssertionId> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                SAMLAssertionId::record_used(
                    &mut **tx,
                    assertion_id,
                    org_id,
                    user_id,
                    name_id,
                    issued_at,
                    expires_at,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn create_org_template(
        &self,
        org_id: Uuid,
        name: &str,
        description: Option<&str>,
        blueprint_config: Option<serde_json::Value>,
        security_baseline: Option<serde_json::Value>,
        created_by: Uuid,
        is_default: bool,
    ) -> StoreResult<OrgTemplate> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgTemplate::create(
                    tx,
                    org_id,
                    name,
                    description,
                    blueprint_config,
                    security_baseline,
                    created_by,
                    is_default,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_org_template_by_id(&self, id: Uuid) -> StoreResult<Option<OrgTemplate>> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(
                async move { OrgTemplate::find_by_id(&mut **tx, id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn list_org_templates_by_org(&self, org_id: Uuid) -> StoreResult<Vec<OrgTemplate>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                OrgTemplate::list_by_org(&mut **tx, org_id).await.map_err(Into::into)
            })
        })
        .await
    }

    async fn update_org_template(
        &self,
        template: &OrgTemplate,
        name: Option<&str>,
        description: Option<&str>,
        blueprint_config: Option<serde_json::Value>,
        security_baseline: Option<serde_json::Value>,
        is_default: Option<bool>,
    ) -> StoreResult<OrgTemplate> {
        crate::store::with_optional_org(&self.pool, Some(template.org_id), move |tx| {
            Box::pin(async move {
                template
                    .update(tx, name, description, blueprint_config, security_baseline, is_default)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_org_template(&self, id: Uuid) -> StoreResult<()> {
        crate::store::with_current_org(&self.pool, move |tx| {
            Box::pin(async move { OrgTemplate::delete(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn create_template(
        &self,
        org_id: Option<Uuid>,
        name: &str,
        slug: &str,
        description: &str,
        author_id: Uuid,
        version: &str,
        category: TemplateCategory,
        content_json: serde_json::Value,
    ) -> StoreResult<Template> {
        crate::store::with_optional_org(&self.pool, org_id, |tx| {
            Box::pin(async move {
                Template::create(
                    &mut **tx,
                    org_id,
                    name,
                    slug,
                    description,
                    author_id,
                    version,
                    category,
                    content_json,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_template_by_name_version(
        &self,
        name: &str,
        version: &str,
    ) -> StoreResult<Option<Template>> {
        crate::store::with_org_or_elevated(&self.pool, &self.owner_pool, |tx| {
            Box::pin(async move {
                Template::find_by_name_version(&mut **tx, name, version)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_template_by_name_version_any_org(
        &self,
        name: &str,
        version: &str,
    ) -> StoreResult<Option<Template>> {
        Template::find_by_name_version(&self.owner_pool, name, version)
            .await
            .map_err(Into::into)
    }

    async fn list_templates_by_org(&self, org_id: Uuid) -> StoreResult<Vec<Template>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), |tx| {
            Box::pin(
                async move { Template::find_by_org(&mut **tx, org_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn search_templates(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        tags: &[String],
        org_id: Option<Uuid>,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Vec<Template>> {
        crate::store::with_optional_org(&self.pool, org_id, |tx| {
            Box::pin(async move {
                Template::search(&mut **tx, query, category, tags, org_id, limit, offset)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn count_search_templates(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        tags: &[String],
        org_id: Option<Uuid>,
    ) -> StoreResult<i64> {
        crate::store::with_optional_org(&self.pool, org_id, |tx| {
            Box::pin(async move {
                Template::count_search(&mut **tx, query, category, tags, org_id)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn create_scenario(
        &self,
        org_id: Option<Uuid>,
        name: &str,
        slug: &str,
        description: &str,
        author_id: Uuid,
        current_version: &str,
        category: &str,
        license: &str,
        manifest_json: serde_json::Value,
    ) -> StoreResult<Scenario> {
        crate::store::with_optional_org(&self.pool, org_id, |tx| {
            Box::pin(async move {
                Scenario::create(
                    &mut **tx,
                    org_id,
                    name,
                    slug,
                    description,
                    author_id,
                    current_version,
                    category,
                    license,
                    manifest_json,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_scenario_by_name(&self, name: &str) -> StoreResult<Option<Scenario>> {
        crate::store::with_org_or_elevated(&self.pool, &self.owner_pool, |tx| {
            Box::pin(
                async move { Scenario::find_by_name(&mut **tx, name).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn find_scenario_by_name_any_org(&self, name: &str) -> StoreResult<Option<Scenario>> {
        Scenario::find_by_name(&self.owner_pool, name).await.map_err(Into::into)
    }

    async fn find_scenario_by_id(&self, id: Uuid) -> StoreResult<Option<Scenario>> {
        crate::store::with_org_or_elevated(&self.pool, &self.owner_pool, |tx| {
            Box::pin(async move { Scenario::find_by_id(&mut **tx, id).await.map_err(Into::into) })
        })
        .await
    }

    async fn list_scenarios_by_org(&self, org_id: Uuid) -> StoreResult<Vec<Scenario>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), |tx| {
            Box::pin(
                async move { Scenario::find_by_org(&mut **tx, org_id).await.map_err(Into::into) },
            )
        })
        .await
    }

    async fn search_scenarios(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        tags: &[String],
        org_id: Option<Uuid>,
        sort: &str,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Vec<Scenario>> {
        crate::store::with_optional_org(&self.pool, org_id, |tx| {
            Box::pin(async move {
                Scenario::search(&mut **tx, query, category, tags, org_id, sort, limit, offset)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn count_search_scenarios(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        tags: &[String],
        org_id: Option<Uuid>,
    ) -> StoreResult<i64> {
        crate::store::with_optional_org(&self.pool, org_id, |tx| {
            Box::pin(async move {
                Scenario::count_search(&mut **tx, query, category, tags, org_id)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn search_plugins(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        language: Option<&str>,
        tags: &[String],
        sort_by: &str,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Vec<Plugin>> {
        Plugin::search(&self.pool, query, category, language, tags, sort_by, limit, offset)
            .await
            .map_err(Into::into)
    }

    async fn count_search_plugins(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        language: Option<&str>,
        tags: &[String],
    ) -> StoreResult<i64> {
        Plugin::count_search(&self.pool, query, category, language, tags)
            .await
            .map_err(Into::into)
    }

    async fn find_plugin_by_name(&self, name: &str) -> StoreResult<Option<Plugin>> {
        Plugin::find_by_name(&self.pool, name).await.map_err(Into::into)
    }

    async fn get_plugin_tags(&self, plugin_id: Uuid) -> StoreResult<Vec<String>> {
        Plugin::get_tags(&self.pool, plugin_id).await.map_err(Into::into)
    }

    async fn create_plugin(
        &self,
        name: &str,
        description: &str,
        version: &str,
        category: &str,
        license: &str,
        repository: Option<&str>,
        homepage: Option<&str>,
        author_id: Uuid,
        language: &str,
    ) -> StoreResult<Plugin> {
        Plugin::create(
            &self.pool,
            name,
            description,
            version,
            category,
            license,
            repository,
            homepage,
            author_id,
            language,
        )
        .await
        .map_err(Into::into)
    }

    async fn list_plugin_versions(&self, plugin_id: Uuid) -> StoreResult<Vec<PluginVersion>> {
        PluginVersion::get_by_plugin(&self.pool, plugin_id).await.map_err(Into::into)
    }

    async fn find_plugin_version(
        &self,
        plugin_id: Uuid,
        version: &str,
    ) -> StoreResult<Option<PluginVersion>> {
        PluginVersion::find(&self.pool, plugin_id, version).await.map_err(Into::into)
    }

    async fn create_plugin_version(
        &self,
        plugin_id: Uuid,
        version: &str,
        download_url: &str,
        checksum: &str,
        file_size: i64,
        min_mockforge_version: Option<&str>,
        sbom_json: Option<&serde_json::Value>,
    ) -> StoreResult<PluginVersion> {
        PluginVersion::create(
            &self.pool,
            plugin_id,
            version,
            download_url,
            checksum,
            file_size,
            min_mockforge_version,
            sbom_json,
        )
        .await
        .map_err(Into::into)
    }

    async fn get_plugin_version_sbom(
        &self,
        plugin_version_id: Uuid,
    ) -> StoreResult<Option<serde_json::Value>> {
        let row: Option<(Option<serde_json::Value>,)> =
            sqlx::query_as("SELECT sbom_json FROM plugin_versions WHERE id = $1")
                .bind(plugin_version_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(s,)| s))
    }

    async fn yank_plugin_version(&self, version_id: Uuid) -> StoreResult<()> {
        PluginVersion::yank(&self.pool, version_id).await.map_err(Into::into)
    }

    async fn get_plugin_version_dependencies(
        &self,
        version_id: Uuid,
    ) -> StoreResult<std::collections::HashMap<String, String>> {
        PluginVersion::get_dependencies(&self.pool, version_id)
            .await
            .map_err(Into::into)
    }

    async fn add_plugin_version_dependency(
        &self,
        version_id: Uuid,
        plugin_name: &str,
        version_req: &str,
    ) -> StoreResult<()> {
        PluginVersion::add_dependency(&self.pool, version_id, plugin_name, version_req)
            .await
            .map_err(Into::into)
    }

    // --- Plugin security scans ---

    async fn upsert_plugin_security_scan(
        &self,
        plugin_version_id: Uuid,
        status: &str,
        score: i16,
        findings: &serde_json::Value,
        scanner_version: Option<&str>,
    ) -> StoreResult<()> {
        sqlx::query(
            r#"
            INSERT INTO plugin_security_scans
                (plugin_version_id, status, score, findings, scanner_version, scanned_at)
            VALUES ($1, $2, $3, $4, $5, NOW())
            ON CONFLICT (plugin_version_id) DO UPDATE
                SET status = EXCLUDED.status,
                    score = EXCLUDED.score,
                    findings = EXCLUDED.findings,
                    scanner_version = EXCLUDED.scanner_version,
                    scanned_at = NOW()
            "#,
        )
        .bind(plugin_version_id)
        .bind(status)
        .bind(score)
        .bind(findings)
        .bind(scanner_version)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn latest_security_scan_for_plugin(
        &self,
        plugin_id: Uuid,
    ) -> StoreResult<Option<PluginSecurityScan>> {
        sqlx::query_as::<_, PluginSecurityScan>(
            r#"
            SELECT s.*
            FROM plugin_security_scans s
            INNER JOIN plugin_versions v ON v.id = s.plugin_version_id
            INNER JOIN plugins p ON p.id = v.plugin_id AND p.current_version = v.version
            WHERE v.plugin_id = $1
            ORDER BY s.scanned_at DESC
            LIMIT 1
            "#,
        )
        .bind(plugin_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(Into::into)
    }

    async fn list_pending_security_scans(&self, limit: i64) -> StoreResult<Vec<PendingScanJob>> {
        // Oldest-first so a burst of publishes drains in order; joining up to
        // `plugins` lets the worker rebuild the storage key without a second
        // query per row.
        sqlx::query_as::<_, PendingScanJob>(
            r#"
            SELECT
                v.id AS plugin_version_id,
                p.name AS plugin_name,
                v.version AS version,
                v.file_size AS file_size,
                v.checksum AS checksum
            FROM plugin_security_scans s
            INNER JOIN plugin_versions v ON v.id = s.plugin_version_id
            INNER JOIN plugins p ON p.id = v.plugin_id
            WHERE s.status = 'pending'
            ORDER BY s.scanned_at ASC
            LIMIT $1
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    async fn find_osv_matches(
        &self,
        ecosystem: &str,
        package_name: &str,
        version: &str,
    ) -> StoreResult<Vec<OsvMatch>> {
        // Lookup keyed on lowercase ecosystem since we canonicalize on import.
        // The version match here is intentionally coarse: we pull every row for
        // the `(ecosystem, package_name)` pair and filter in Rust against the
        // stored `affected_versions` ranges. That keeps the SQL simple and
        // lets us evolve the matcher (semver-aware, introduced/fixed bounds)
        // without another migration.
        let eco = ecosystem.to_ascii_lowercase();
        let name = package_name.to_ascii_lowercase();
        let rows: Vec<(String, String, String, serde_json::Value)> = sqlx::query_as(
            r#"
            SELECT advisory_id, severity, summary, affected_versions
            FROM osv_vulnerabilities
            WHERE ecosystem = $1 AND LOWER(package_name) = $2
            "#,
        )
        .bind(&eco)
        .bind(&name)
        .fetch_all(&self.pool)
        .await?;

        let mut hits = Vec::new();
        for (advisory_id, severity, summary, affected) in rows {
            if crate::store::version_affected_in_ecosystem(&affected, version, ecosystem) {
                hits.push(OsvMatch {
                    advisory_id,
                    severity,
                    summary,
                });
            }
        }
        Ok(hits)
    }

    async fn upsert_osv_advisory(&self, record: &OsvImportRecord) -> StoreResult<usize> {
        let severity = record.severity_bucket().to_string();
        let summary = record.human_summary();
        let modified = parse_modified_str(record.modified.as_deref());
        let extra = serde_json::to_value(record).ok();

        let mut imported = 0usize;
        // OSV advisories often cover multiple packages; expand to one row
        // per `(ecosystem, package_name)` so the lookup query hits by
        // index instead of a JSON scan.
        for affected in &record.affected {
            let ecosystem = affected.package.ecosystem.to_ascii_lowercase();
            let package_name = affected.package.name.clone();
            let affected_json = serde_json::json!({
                "ranges": affected.ranges,
                "versions": affected.versions,
            });

            sqlx::query(
                r#"
                INSERT INTO osv_vulnerabilities
                    (advisory_id, ecosystem, package_name, severity,
                     summary, affected_versions, extra_json, modified_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                ON CONFLICT (advisory_id, ecosystem, package_name)
                DO UPDATE SET
                    severity = EXCLUDED.severity,
                    summary = EXCLUDED.summary,
                    affected_versions = EXCLUDED.affected_versions,
                    extra_json = EXCLUDED.extra_json,
                    modified_at = EXCLUDED.modified_at,
                    imported_at = NOW()
                "#,
            )
            .bind(&record.id)
            .bind(&ecosystem)
            .bind(&package_name)
            .bind(&severity)
            .bind(&summary)
            .bind(&affected_json)
            .bind(&extra)
            .bind(modified)
            .execute(&self.pool)
            .await?;
            imported += 1;
        }
        Ok(imported)
    }

    async fn count_osv_advisories(&self) -> StoreResult<i64> {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM osv_vulnerabilities")
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    async fn list_user_public_keys(&self, user_id: Uuid) -> StoreResult<Vec<UserPublicKey>> {
        // `user_public_keys` is policed by `app.current_user_id` (#1087).
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, UserPublicKey>(
                    r#"
                    SELECT id, user_id, algorithm, public_key_b64, label,
                           created_at, revoked_at, org_id
                    FROM user_public_keys
                    WHERE user_id = $1 AND revoked_at IS NULL
                    ORDER BY created_at ASC
                    "#,
                )
                .bind(user_id)
                .fetch_all(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn list_user_public_keys_with_usage(
        &self,
        user_id: Uuid,
        include_revoked: bool,
    ) -> StoreResult<Vec<UserPublicKeyWithUsage>> {
        // The same query for both modes; the WHERE clause toggles on the
        // boolean so we don't keep two near-identical SQL strings in sync.
        // The LEFT JOIN means revoked keys still get usage_count=N if
        // they signed something before revocation.
        type Row = (
            Uuid,
            Uuid,
            String,
            String,
            String,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<Uuid>,
            i64,
        );
        let rows: Vec<Row> = crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as(
                    r#"
                    SELECT k.id, k.user_id, k.algorithm, k.public_key_b64, k.label,
                           k.created_at, k.revoked_at, k.org_id,
                           COUNT(pv.id) AS usage_count
                    FROM user_public_keys k
                    LEFT JOIN plugin_versions pv ON pv.sbom_signed_key_id = k.id
                    WHERE k.user_id = $1 AND ($2 OR k.revoked_at IS NULL)
                    GROUP BY k.id, k.user_id, k.algorithm, k.public_key_b64,
                             k.label, k.created_at, k.revoked_at, k.org_id
                    ORDER BY k.created_at ASC
                    "#,
                )
                .bind(user_id)
                .bind(include_revoked)
                .fetch_all(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    uid,
                    algorithm,
                    public_key_b64,
                    label,
                    created_at,
                    revoked_at,
                    org_id,
                    usage_count,
                )| {
                    UserPublicKeyWithUsage {
                        key: UserPublicKey {
                            id,
                            user_id: uid,
                            algorithm,
                            public_key_b64,
                            label,
                            created_at,
                            revoked_at,
                            org_id,
                        },
                        usage_count,
                    }
                },
            )
            .collect())
    }

    async fn create_user_public_key(
        &self,
        user_id: Uuid,
        algorithm: &str,
        public_key_b64: &str,
        label: &str,
        org_id: Option<Uuid>,
    ) -> StoreResult<UserPublicKey> {
        let algorithm = algorithm.to_string();
        let public_key_b64 = public_key_b64.to_string();
        let label = label.to_string();
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, UserPublicKey>(
                    r#"
                    INSERT INTO user_public_keys (user_id, algorithm, public_key_b64, label, org_id)
                    VALUES ($1, $2, $3, $4, $5)
                    RETURNING id, user_id, algorithm, public_key_b64, label,
                              created_at, revoked_at, org_id
                    "#,
                )
                .bind(user_id)
                .bind(algorithm)
                .bind(public_key_b64)
                .bind(label)
                .bind(org_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await
    }

    async fn find_user_public_key_by_id(&self, key_id: Uuid) -> StoreResult<Option<UserPublicKey>> {
        // Owner pool on purpose: the only caller (`revoke_my_public_key`)
        // uses this to learn the key's org tag, then checks the caller is an
        // admin of THAT org before revoking. The org to bind is derived from
        // this answer, so the lookup itself cannot be bound.
        sqlx::query_as::<_, UserPublicKey>(
            r#"
            SELECT id, user_id, algorithm, public_key_b64, label,
                   created_at, revoked_at, org_id
            FROM user_public_keys
            WHERE id = $1
            "#,
        )
        .bind(key_id)
        .fetch_optional(&self.owner_pool)
        .await
        .map_err(Into::into)
    }

    async fn revoke_org_public_key(&self, org_id: Uuid, key_id: Uuid) -> StoreResult<bool> {
        // Org-shared key: the `org_shared_keys` policy admits it under the
        // key's org (the handler already checked the caller is its admin).
        crate::store::with_org_context(&self.pool, org_id, move |tx| {
            Box::pin(async move {
                let res = sqlx::query(
                    r#"
                    UPDATE user_public_keys
                    SET revoked_at = NOW()
                    WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL
                    "#,
                )
                .bind(key_id)
                .bind(org_id)
                .execute(&mut **tx)
                .await?;
                Ok(res.rows_affected() > 0)
            })
        })
        .await
    }

    async fn list_org_public_keys_with_usage(
        &self,
        org_id: Uuid,
        include_revoked: bool,
    ) -> StoreResult<Vec<UserPublicKeyWithUsage>> {
        type Row = (
            Uuid,
            Uuid,
            String,
            String,
            String,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<Uuid>,
            i64,
        );
        let rows: Vec<Row> = crate::store::with_org_context(&self.pool, org_id, move |tx| {
            Box::pin(async move {
                sqlx::query_as(
                    r#"
                    SELECT k.id, k.user_id, k.algorithm, k.public_key_b64, k.label,
                           k.created_at, k.revoked_at, k.org_id,
                           COUNT(pv.id) AS usage_count
                    FROM user_public_keys k
                    LEFT JOIN plugin_versions pv ON pv.sbom_signed_key_id = k.id
                    WHERE k.org_id = $1 AND ($2 OR k.revoked_at IS NULL)
                    GROUP BY k.id, k.user_id, k.algorithm, k.public_key_b64,
                             k.label, k.created_at, k.revoked_at, k.org_id
                    ORDER BY k.created_at ASC
                    "#,
                )
                .bind(org_id)
                .bind(include_revoked)
                .fetch_all(&mut **tx)
                .await
                .map_err(Into::into)
            })
        })
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    uid,
                    algorithm,
                    public_key_b64,
                    label,
                    created_at,
                    revoked_at,
                    org_id,
                    usage_count,
                )| {
                    UserPublicKeyWithUsage {
                        key: UserPublicKey {
                            id,
                            user_id: uid,
                            algorithm,
                            public_key_b64,
                            label,
                            created_at,
                            revoked_at,
                            org_id,
                        },
                        usage_count,
                    }
                },
            )
            .collect())
    }

    async fn list_keys_for_publisher(&self, author_id: Uuid) -> StoreResult<Vec<UserPublicKey>> {
        // UNION (not UNION ALL) so a key tagged to an org the author
        // also owns isn't returned twice.
        sqlx::query_as::<_, UserPublicKey>(
            r#"
            SELECT id, user_id, algorithm, public_key_b64, label,
                   created_at, revoked_at, org_id
            FROM user_public_keys
            WHERE revoked_at IS NULL AND (
                user_id = $1
                OR org_id IN (
                    SELECT id FROM organizations WHERE owner_id = $1
                    UNION
                    SELECT org_id FROM org_members WHERE user_id = $1
                )
            )
            ORDER BY created_at ASC
            "#,
        )
        .bind(author_id)
        .fetch_all(&self.owner_pool)
        .await
        .map_err(Into::into)
    }

    async fn rotate_user_public_key(
        &self,
        user_id: Uuid,
        old_key_id: Uuid,
        algorithm: &str,
        new_public_key_b64: &str,
        new_label: &str,
    ) -> StoreResult<UserPublicKey> {
        let algorithm = algorithm.to_string();
        let new_public_key_b64 = new_public_key_b64.to_string();
        let new_label = new_label.to_string();
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                // Read inside the txn so the new key inherits the same org tag
                // and we can reject revoked/foreign keys atomically.
                let row: Option<(Option<Uuid>, Option<DateTime<Utc>>)> = sqlx::query_as(
                    r#"
            SELECT org_id, revoked_at
            FROM user_public_keys
            WHERE id = $1 AND user_id = $2
            "#,
                )
                .bind(old_key_id)
                .bind(user_id)
                .fetch_optional(&mut **tx)
                .await?;
                let (inherited_org_id, revoked_at) = match row {
                    Some(r) => r,
                    None => return Err(StoreError::NotFound),
                };
                if revoked_at.is_some() {
                    return Err(StoreError::NotFound);
                }

                let new_key: UserPublicKey = sqlx::query_as::<_, UserPublicKey>(
                    r#"
            INSERT INTO user_public_keys
                (user_id, algorithm, public_key_b64, label, org_id)
            VALUES ($1, $2, $3, $4, $5)
            RETURNING id, user_id, algorithm, public_key_b64, label,
                      created_at, revoked_at, org_id
            "#,
                )
                .bind(user_id)
                .bind(algorithm)
                .bind(new_public_key_b64)
                .bind(new_label)
                .bind(inherited_org_id)
                .fetch_one(&mut **tx)
                .await?;

                sqlx::query(
                    r#"
            UPDATE user_public_keys
            SET revoked_at = NOW()
            WHERE id = $1 AND user_id = $2
            "#,
                )
                .bind(old_key_id)
                .bind(user_id)
                .execute(&mut **tx)
                .await?;

                Ok(new_key)
            })
        })
        .await
    }

    async fn revoke_user_public_key(&self, user_id: Uuid, key_id: Uuid) -> StoreResult<bool> {
        // Scoped to the requesting user so one account can't revoke
        // another's key via id guessing. `revoked_at IS NULL` guards
        // against idempotent re-revocation.
        crate::store::with_current_user(&self.pool, move |tx| {
            Box::pin(async move {
                let res = sqlx::query(
                    r#"
            UPDATE user_public_keys
            SET revoked_at = NOW()
            WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL
            "#,
                )
                .bind(key_id)
                .bind(user_id)
                .execute(&mut **tx)
                .await?;
                Ok(res.rows_affected() > 0)
            })
        })
        .await
    }

    async fn record_plugin_version_attestation(
        &self,
        plugin_version_id: Uuid,
        key_id: Option<Uuid>,
    ) -> StoreResult<()> {
        sqlx::query(
            r#"
            UPDATE plugin_versions
            SET sbom_signed_key_id = $1,
                sbom_signed_at = CASE WHEN $1 IS NULL THEN NULL ELSE NOW() END
            WHERE id = $2
            "#,
        )
        .bind(key_id)
        .bind(plugin_version_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_plugin_version_attestation(
        &self,
        plugin_version_id: Uuid,
    ) -> StoreResult<Option<(Uuid, DateTime<Utc>)>> {
        let row: Option<(Option<Uuid>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT sbom_signed_key_id, sbom_signed_at FROM plugin_versions WHERE id = $1",
        )
        .bind(plugin_version_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(k, t)| match (k, t) {
            (Some(key), Some(ts)) => Some((key, ts)),
            _ => None,
        }))
    }

    // --- Plugin reviews ---

    async fn get_plugin_reviews(
        &self,
        plugin_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Vec<Review>> {
        Review::get_by_plugin(&self.pool, plugin_id, limit, offset)
            .await
            .map_err(Into::into)
    }

    async fn count_plugin_reviews(&self, plugin_id: Uuid) -> StoreResult<i64> {
        Review::count_by_plugin(&self.pool, plugin_id).await.map_err(Into::into)
    }

    async fn create_plugin_review(
        &self,
        plugin_id: Uuid,
        user_id: Uuid,
        version: &str,
        rating: i16,
        title: Option<&str>,
        comment: &str,
    ) -> StoreResult<Review> {
        Review::create(&self.pool, plugin_id, user_id, version, rating, title, comment)
            .await
            .map_err(Into::into)
    }

    async fn get_plugin_review_stats(&self, plugin_id: Uuid) -> StoreResult<(f64, i64)> {
        let row = sqlx::query_as::<_, (f64, i64)>(
            "SELECT COALESCE(AVG(rating), 0.0)::float8, COUNT(*) FROM reviews WHERE plugin_id = $1",
        )
        .bind(plugin_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row)
    }

    async fn get_plugin_review_distribution(
        &self,
        plugin_id: Uuid,
    ) -> StoreResult<std::collections::HashMap<i16, i64>> {
        let rows = sqlx::query_as::<_, (i16, i64)>(
            "SELECT rating, COUNT(*) FROM reviews WHERE plugin_id = $1 GROUP BY rating",
        )
        .bind(plugin_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    async fn find_existing_plugin_review(
        &self,
        plugin_id: Uuid,
        user_id: Uuid,
    ) -> StoreResult<Option<Uuid>> {
        let row = sqlx::query_as::<_, (Uuid,)>(
            "SELECT id FROM reviews WHERE plugin_id = $1 AND user_id = $2",
        )
        .bind(plugin_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id,)| id))
    }

    async fn update_plugin_rating_stats(
        &self,
        plugin_id: Uuid,
        avg: f64,
        count: i32,
    ) -> StoreResult<()> {
        sqlx::query("UPDATE plugins SET rating_avg = $1, rating_count = $2 WHERE id = $3")
            .bind(avg)
            .bind(count)
            .bind(plugin_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn increment_plugin_review_vote(
        &self,
        plugin_id: Uuid,
        review_id: Uuid,
        helpful: bool,
    ) -> StoreResult<()> {
        let field = if helpful {
            "helpful_count"
        } else {
            "unhelpful_count"
        };
        let q = format!(
            "UPDATE reviews SET {} = {} + 1 WHERE id = $1 AND plugin_id = $2",
            field, field
        );
        sqlx::query(&q).bind(review_id).bind(plugin_id).execute(&self.pool).await?;
        Ok(())
    }

    async fn increment_plugin_download(
        &self,
        plugin_id: Uuid,
        plugin_version_id: Uuid,
    ) -> StoreResult<()> {
        // Single round-trip update for both counters via a CTE so the
        // tracker endpoint stays fast — the CLI is waiting on the redirect.
        sqlx::query(
            r#"
            WITH bumped_version AS (
                UPDATE plugin_versions SET downloads = downloads + 1 WHERE id = $2
            )
            UPDATE plugins SET downloads_total = downloads_total + 1 WHERE id = $1
            "#,
        )
        .bind(plugin_id)
        .bind(plugin_version_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn take_down_plugin(&self, plugin_id: Uuid, reason: Option<&str>) -> StoreResult<()> {
        Plugin::take_down(&self.pool, plugin_id, reason).await.map_err(Into::into)
    }

    async fn restore_plugin(&self, plugin_id: Uuid) -> StoreResult<()> {
        Plugin::restore(&self.pool, plugin_id).await.map_err(Into::into)
    }

    async fn list_taken_down_plugins(&self) -> StoreResult<Vec<Plugin>> {
        Plugin::list_taken_down(&self.pool).await.map_err(Into::into)
    }

    async fn find_review_in_plugin(
        &self,
        plugin_id: Uuid,
        review_id: Uuid,
    ) -> StoreResult<Option<Review>> {
        Review::find_in_plugin(&self.pool, plugin_id, review_id)
            .await
            .map_err(Into::into)
    }

    async fn set_review_author_response(
        &self,
        review_id: Uuid,
        text: Option<&str>,
    ) -> StoreResult<()> {
        Review::set_author_response(&self.pool, review_id, text)
            .await
            .map_err(Into::into)
    }

    async fn get_user_public_info(&self, user_id: Uuid) -> StoreResult<Option<(String, String)>> {
        let row = sqlx::query_as::<_, (String, String)>(
            "SELECT id::text, username FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    // --- Template reviews ---

    async fn get_template_reviews(
        &self,
        template_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Vec<TemplateReview>> {
        TemplateReview::get_by_template(&self.pool, template_id, limit, offset)
            .await
            .map_err(Into::into)
    }

    async fn count_template_reviews(&self, template_id: Uuid) -> StoreResult<i64> {
        TemplateReview::count_by_template(&self.pool, template_id)
            .await
            .map_err(Into::into)
    }

    async fn create_template_review(
        &self,
        template_id: Uuid,
        reviewer_id: Uuid,
        rating: i32,
        title: Option<&str>,
        comment: &str,
    ) -> StoreResult<TemplateReview> {
        TemplateReview::create(&self.pool, template_id, reviewer_id, rating, title, comment)
            .await
            .map_err(Into::into)
    }

    async fn update_template_review_stats(&self, template_id: Uuid) -> StoreResult<()> {
        TemplateReview::update_template_stats(&mut *self.owner_pool.acquire().await?, template_id)
            .await
            .map_err(Into::into)
    }

    async fn find_existing_template_review(
        &self,
        template_id: Uuid,
        reviewer_id: Uuid,
    ) -> StoreResult<Option<Uuid>> {
        let row = sqlx::query_as::<_, (Uuid,)>(
            "SELECT id FROM template_reviews WHERE template_id = $1 AND reviewer_id = $2",
        )
        .bind(template_id)
        .bind(reviewer_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id,)| id))
    }

    // --- Template stars ---

    async fn toggle_template_star(
        &self,
        template_id: Uuid,
        user_id: Uuid,
    ) -> StoreResult<(bool, i64)> {
        TemplateStar::toggle(&self.pool, template_id, user_id).await.map_err(Into::into)
    }

    async fn is_template_starred_by(&self, template_id: Uuid, user_id: Uuid) -> StoreResult<bool> {
        TemplateStar::is_starred_by(&self.pool, template_id, user_id)
            .await
            .map_err(Into::into)
    }

    async fn count_template_stars(&self, template_id: Uuid) -> StoreResult<i64> {
        TemplateStar::count_for_template(&self.pool, template_id)
            .await
            .map_err(Into::into)
    }

    async fn count_template_stars_batch(
        &self,
        template_ids: &[Uuid],
    ) -> StoreResult<std::collections::HashMap<Uuid, i64>> {
        TemplateStar::counts_for_templates(&self.pool, template_ids)
            .await
            .map_err(Into::into)
    }

    // --- Scenario reviews ---

    async fn get_scenario_reviews(
        &self,
        scenario_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> StoreResult<Vec<ScenarioReview>> {
        ScenarioReview::get_by_scenario(&self.pool, scenario_id, limit, offset)
            .await
            .map_err(Into::into)
    }

    async fn count_scenario_reviews(&self, scenario_id: Uuid) -> StoreResult<i64> {
        ScenarioReview::count_by_scenario(&self.pool, scenario_id)
            .await
            .map_err(Into::into)
    }

    async fn create_scenario_review(
        &self,
        scenario_id: Uuid,
        reviewer_id: Uuid,
        rating: i32,
        title: Option<&str>,
        comment: &str,
    ) -> StoreResult<ScenarioReview> {
        ScenarioReview::create(&self.pool, scenario_id, reviewer_id, rating, title, comment)
            .await
            .map_err(Into::into)
    }

    async fn update_scenario_review_stats(&self, scenario_id: Uuid) -> StoreResult<()> {
        ScenarioReview::update_scenario_stats(&mut *self.owner_pool.acquire().await?, scenario_id)
            .await
            .map_err(Into::into)
    }

    async fn find_existing_scenario_review(
        &self,
        scenario_id: Uuid,
        reviewer_id: Uuid,
    ) -> StoreResult<Option<Uuid>> {
        let row = sqlx::query_as::<_, (Uuid,)>(
            "SELECT id FROM scenario_reviews WHERE scenario_id = $1 AND reviewer_id = $2",
        )
        .bind(scenario_id)
        .bind(reviewer_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id,)| id))
    }

    async fn increment_scenario_review_helpful_count(
        &self,
        scenario_id: Uuid,
        review_id: Uuid,
    ) -> StoreResult<()> {
        sqlx::query(
            "UPDATE scenario_reviews
             SET helpful_count = helpful_count + 1, updated_at = NOW()
             WHERE id = $1 AND scenario_id = $2",
        )
        .bind(review_id)
        .bind(scenario_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // --- Scenario stars ---

    async fn toggle_scenario_star(
        &self,
        scenario_id: Uuid,
        user_id: Uuid,
    ) -> StoreResult<(bool, i64)> {
        ScenarioStar::toggle(&self.pool, scenario_id, user_id).await.map_err(Into::into)
    }

    async fn is_scenario_starred_by(&self, scenario_id: Uuid, user_id: Uuid) -> StoreResult<bool> {
        ScenarioStar::is_starred_by(&self.pool, scenario_id, user_id)
            .await
            .map_err(Into::into)
    }

    async fn count_scenario_stars(&self, scenario_id: Uuid) -> StoreResult<i64> {
        ScenarioStar::count_for_scenario(&self.pool, scenario_id)
            .await
            .map_err(Into::into)
    }

    async fn count_scenario_stars_batch(
        &self,
        scenario_ids: &[Uuid],
    ) -> StoreResult<std::collections::HashMap<Uuid, i64>> {
        ScenarioStar::counts_for_scenarios(&self.pool, scenario_ids)
            .await
            .map_err(Into::into)
    }

    // --- Scenario version yank ---

    async fn yank_scenario_version(&self, version_id: Uuid) -> StoreResult<()> {
        sqlx::query("UPDATE scenario_versions SET yanked = TRUE WHERE id = $1")
            .bind(version_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // --- Admin analytics snapshots ---

    async fn get_admin_analytics_snapshot(&self) -> StoreResult<AdminAnalyticsSnapshot> {
        // #832: platform-admin analytics count every tenant, so they run on the
        // elevated owner pool (which bypasses RLS) rather than the RLS-enforced
        // request pool — otherwise the covered-table counts fail-closed to 0.
        let pool = &self.owner_pool;

        let (total_users,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM users").fetch_one(pool).await?;
        let (verified_users,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM users WHERE is_verified = TRUE")
                .fetch_one(pool)
                .await?;
        let auth_providers = sqlx::query_as::<_, (Option<String>, i64)>(
            "SELECT auth_provider, COUNT(*) FROM users GROUP BY auth_provider",
        )
        .fetch_all(pool)
        .await?;
        let (new_users_7d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM users WHERE created_at > NOW() - INTERVAL '7 days'",
        )
        .fetch_one(pool)
        .await?;
        let (new_users_30d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM users WHERE created_at > NOW() - INTERVAL '30 days'",
        )
        .fetch_one(pool)
        .await?;

        let (total_orgs,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM organizations").fetch_one(pool).await?;
        let plan_distribution = sqlx::query_as::<_, (String, i64)>(
            "SELECT plan, COUNT(*) FROM organizations GROUP BY plan",
        )
        .fetch_all(pool)
        .await?;
        let (active_subs,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM subscriptions WHERE status IN ('active', 'trialing')",
        )
        .fetch_one(pool)
        .await?;
        let (trial_orgs,): (i64,) = sqlx::query_as(
            "SELECT COUNT(DISTINCT org_id) FROM subscriptions WHERE status = 'trialing'",
        )
        .fetch_one(pool)
        .await?;

        let (total_requests,): (Option<i64>,) = sqlx::query_as(
            "SELECT SUM(requests) FROM usage_counters WHERE period_start >= DATE_TRUNC('month', NOW())",
        )
        .fetch_one(pool)
        .await?;
        let (total_storage,): (Option<i64>,) = sqlx::query_as(
            "SELECT SUM(storage_bytes) FROM usage_counters WHERE period_start >= DATE_TRUNC('month', NOW())",
        )
        .fetch_one(pool)
        .await?;
        let (total_ai_tokens,): (Option<i64>,) = sqlx::query_as(
            "SELECT SUM(ai_tokens_used) FROM usage_counters WHERE period_start >= DATE_TRUNC('month', NOW())",
        )
        .fetch_one(pool)
        .await?;

        let top_orgs = sqlx::query_as::<_, (Uuid, String, String, i64, i64)>(
            r#"
            SELECT o.id, o.name, o.plan,
                   COALESCE(SUM(uc.requests), 0) as requests,
                   COALESCE(SUM(uc.storage_bytes), 0) as storage_bytes
            FROM organizations o
            LEFT JOIN usage_counters uc ON o.id = uc.org_id
            WHERE uc.period_start >= DATE_TRUNC('month', NOW())
            GROUP BY o.id, o.name, o.plan
            ORDER BY requests DESC
            LIMIT 10
            "#,
        )
        .fetch_all(pool)
        .await?;

        let (hosted_mocks_count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM hosted_mocks WHERE deleted_at IS NULL")
                .fetch_one(pool)
                .await?;
        let (hosted_mocks_orgs,): (i64,) = sqlx::query_as(
            "SELECT COUNT(DISTINCT org_id) FROM hosted_mocks WHERE deleted_at IS NULL",
        )
        .fetch_one(pool)
        .await?;
        let (hosted_mocks_30d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM hosted_mocks WHERE created_at > NOW() - INTERVAL '30 days' AND deleted_at IS NULL",
        )
        .fetch_one(pool)
        .await?;

        let (plugins_count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM plugins").fetch_one(pool).await?;
        let (plugins_orgs,): (i64,) =
            sqlx::query_as("SELECT COUNT(DISTINCT org_id) FROM plugins WHERE org_id IS NOT NULL")
                .fetch_one(pool)
                .await?;
        let (plugins_30d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM plugins WHERE created_at > NOW() - INTERVAL '30 days'",
        )
        .fetch_one(pool)
        .await?;

        let (templates_count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM templates").fetch_one(pool).await?;
        let (templates_orgs,): (i64,) =
            sqlx::query_as("SELECT COUNT(DISTINCT org_id) FROM templates WHERE org_id IS NOT NULL")
                .fetch_one(pool)
                .await?;
        let (templates_30d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM templates WHERE created_at > NOW() - INTERVAL '30 days'",
        )
        .fetch_one(pool)
        .await?;

        let (scenarios_count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM scenarios").fetch_one(pool).await?;
        let (scenarios_orgs,): (i64,) =
            sqlx::query_as("SELECT COUNT(DISTINCT org_id) FROM scenarios WHERE org_id IS NOT NULL")
                .fetch_one(pool)
                .await?;
        let (scenarios_30d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM scenarios WHERE created_at > NOW() - INTERVAL '30 days'",
        )
        .fetch_one(pool)
        .await?;

        let (api_tokens_count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM api_tokens").fetch_one(pool).await?;
        let (api_tokens_orgs,): (i64,) =
            sqlx::query_as("SELECT COUNT(DISTINCT org_id) FROM api_tokens")
                .fetch_one(pool)
                .await?;
        let (api_tokens_30d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM api_tokens WHERE created_at > NOW() - INTERVAL '30 days'",
        )
        .fetch_one(pool)
        .await?;

        let user_growth_30d = sqlx::query_as::<_, (chrono::NaiveDate, i64)>(
            r#"
            SELECT DATE(created_at) as date, COUNT(*) as count
            FROM users
            WHERE created_at > NOW() - INTERVAL '30 days'
            GROUP BY DATE(created_at)
            ORDER BY date ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        let org_growth_30d = sqlx::query_as::<_, (chrono::NaiveDate, i64)>(
            r#"
            SELECT DATE(created_at) as date, COUNT(*) as count
            FROM organizations
            WHERE created_at > NOW() - INTERVAL '30 days'
            GROUP BY DATE(created_at)
            ORDER BY date ASC
            "#,
        )
        .fetch_all(pool)
        .await?;

        let (logins_24h,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM login_attempts WHERE success = TRUE AND created_at > NOW() - INTERVAL '24 hours'",
        )
        .fetch_one(pool)
        .await?;
        let (logins_7d,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM login_attempts WHERE success = TRUE AND created_at > NOW() - INTERVAL '7 days'",
        )
        .fetch_one(pool)
        .await?;

        let (api_requests_24h,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(SUM(requests), 0) FROM usage_counters WHERE updated_at > NOW() - INTERVAL '24 hours'",
        )
        .fetch_one(pool)
        .await?;
        let (api_requests_7d,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(SUM(requests), 0) FROM usage_counters WHERE updated_at > NOW() - INTERVAL '7 days'",
        )
        .fetch_one(pool)
        .await?;

        Ok(AdminAnalyticsSnapshot {
            total_users,
            verified_users,
            auth_providers,
            new_users_7d,
            new_users_30d,
            total_orgs,
            plan_distribution,
            active_subs,
            trial_orgs,
            total_requests,
            total_storage,
            total_ai_tokens,
            top_orgs,
            hosted_mocks_count,
            hosted_mocks_orgs,
            hosted_mocks_30d,
            plugins_count,
            plugins_orgs,
            plugins_30d,
            templates_count,
            templates_orgs,
            templates_30d,
            scenarios_count,
            scenarios_orgs,
            scenarios_30d,
            api_tokens_count,
            api_tokens_orgs,
            api_tokens_30d,
            user_growth_30d,
            org_growth_30d,
            logins_24h,
            logins_7d,
            api_requests_24h,
            api_requests_7d,
        })
    }

    async fn get_conversion_funnel_snapshot(
        &self,
        interval: &str,
    ) -> StoreResult<ConversionFunnelSnapshot> {
        let pool = &self.owner_pool;

        let (signups,): (i64,) = sqlx::query_as(&format!(
            "SELECT COUNT(*) FROM users WHERE created_at > NOW() - INTERVAL '{}'",
            interval
        ))
        .fetch_one(pool)
        .await?;

        let (verified,): (i64,) = sqlx::query_as(&format!(
            "SELECT COUNT(*) FROM users WHERE is_verified = TRUE AND created_at > NOW() - INTERVAL '{}'",
            interval
        ))
        .fetch_one(pool)
        .await?;

        let (logged_in,): (i64,) = sqlx::query_as(&format!(
            r#"
            SELECT COUNT(DISTINCT u.id)
            FROM users u
            INNER JOIN login_attempts la ON u.email = la.email
            WHERE la.success = TRUE
            AND u.created_at > NOW() - INTERVAL '{}'
            "#,
            interval
        ))
        .fetch_one(pool)
        .await?;

        let (org_created,): (i64,) = sqlx::query_as(&format!(
            r#"
            SELECT COUNT(DISTINCT u.id)
            FROM users u
            INNER JOIN organization_members om ON u.id = om.user_id
            INNER JOIN organizations o ON om.org_id = o.id
            WHERE om.role = 'admin'
            AND u.created_at > NOW() - INTERVAL '{}'
            "#,
            interval
        ))
        .fetch_one(pool)
        .await?;

        let (feature_users,): (i64,) = sqlx::query_as(&format!(
            r#"
            SELECT COUNT(DISTINCT u.id)
            FROM users u
            INNER JOIN feature_usage fu ON u.id = fu.user_id
            WHERE u.created_at > NOW() - INTERVAL '{}'
            "#,
            interval
        ))
        .fetch_one(pool)
        .await?;

        let (checkout_initiated,): (i64,) = sqlx::query_as(&format!(
            r#"
            SELECT COUNT(DISTINCT u.id)
            FROM users u
            INNER JOIN feature_usage fu ON u.id = fu.user_id
            WHERE fu.feature = 'billing_checkout'
            AND u.created_at > NOW() - INTERVAL '{}'
            "#,
            interval
        ))
        .fetch_one(pool)
        .await?;

        let (paid_subscribers,): (i64,) = sqlx::query_as(&format!(
            r#"
            SELECT COUNT(DISTINCT u.id)
            FROM users u
            INNER JOIN organization_members om ON u.id = om.user_id
            INNER JOIN organizations o ON om.org_id = o.id
            INNER JOIN subscriptions s ON o.id = s.org_id
            WHERE s.status IN ('active', 'trialing')
            AND s.plan IN ('pro', 'team')
            AND u.created_at > NOW() - INTERVAL '{}'
            "#,
            interval
        ))
        .fetch_one(pool)
        .await?;

        let time_to_convert_days: Option<f64> = sqlx::query_scalar::<_, Option<f64>>(&format!(
            r#"
            SELECT AVG(EXTRACT(EPOCH FROM (s.created_at - u.created_at)) / 86400.0) as avg_days
            FROM users u
            INNER JOIN organization_members om ON u.id = om.user_id
            INNER JOIN organizations o ON om.org_id = o.id
            INNER JOIN subscriptions s ON o.id = s.org_id
            WHERE s.status IN ('active', 'trialing')
            AND s.plan IN ('pro', 'team')
            AND u.created_at > NOW() - INTERVAL '{}'
            "#,
            interval
        ))
        .fetch_one(pool)
        .await?;

        Ok(ConversionFunnelSnapshot {
            signups,
            verified,
            logged_in,
            org_created,
            feature_users,
            checkout_initiated,
            paid_subscribers,
            time_to_convert_days,
        })
    }

    // --- GDPR ---

    async fn list_user_settings_raw(&self, user_id: Uuid) -> StoreResult<Vec<UserSettingRow>> {
        let rows = sqlx::query_as::<_, (String, serde_json::Value, DateTime<Utc>, DateTime<Utc>)>(
            "SELECT setting_key, setting_value, created_at, updated_at FROM user_settings WHERE user_id = $1",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(key, value, created_at, updated_at)| UserSettingRow {
                key,
                value,
                created_at,
                updated_at,
            })
            .collect())
    }

    async fn list_user_api_tokens(&self, user_id: Uuid) -> StoreResult<Vec<ApiToken>> {
        sqlx::query_as::<_, ApiToken>("SELECT * FROM api_tokens WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(&self.owner_pool)
            .await
            .map_err(Into::into)
    }

    async fn get_org_membership_role(
        &self,
        org_id: Uuid,
        user_id: Uuid,
    ) -> StoreResult<Option<String>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                let row = sqlx::query_as::<_, (String,)>(
                    "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2",
                )
                .bind(org_id)
                .bind(user_id)
                .fetch_optional(&mut **tx)
                .await?;
                Ok(row.map(|(r,)| r))
            })
        })
        .await
    }

    async fn list_org_settings_raw(&self, org_id: Uuid) -> StoreResult<Vec<OrgSettingRow>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                    let rows = sqlx::query_as::<_, (String, serde_json::Value, DateTime<Utc>, DateTime<Utc>)>(
                        "SELECT setting_key, setting_value, created_at, updated_at FROM org_settings WHERE org_id = $1",
                    )
                    .bind(org_id)
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok(rows
                        .into_iter()
                        .map(|(key, value, created_at, updated_at)| OrgSettingRow {
                            key,
                            value,
                            created_at,
                            updated_at,
                        })
                        .collect())
            })
        })
        .await
    }

    async fn list_org_projects_raw(&self, org_id: Uuid) -> StoreResult<Vec<ProjectRow>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                    let rows = sqlx::query_as::<_, (Uuid, String, String, DateTime<Utc>, DateTime<Utc>)>(
                        "SELECT id, name, visibility, created_at, updated_at FROM projects WHERE org_id = $1",
                    )
                    .bind(org_id)
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok(rows
                        .into_iter()
                        .map(|(id, name, visibility, created_at, updated_at)| ProjectRow {
                            id,
                            name,
                            visibility,
                            created_at,
                            updated_at,
                        })
                        .collect())
            })
        })
        .await
    }

    /// RLS-backed variant of [`Self::list_org_projects_raw`] (#832).
    ///
    /// Runs the SELECT inside a transaction bound to `app.current_org_id` via
    /// [`with_org_context`]. The query carries no `WHERE org_id` clause on
    /// purpose: the Row-Level-Security policy on `projects` (migration
    /// 20250101000082) is what isolates the result to this org. This is the
    /// real handler-reachable demonstration that the DB backstop enforces
    /// tenancy even when the app filter is absent.
    async fn list_org_projects_isolated(&self, org_id: Uuid) -> StoreResult<Vec<ProjectRow>> {
        crate::store::with_org_context(&self.pool, org_id, |tx| {
            Box::pin(async move {
                let rows =
                    sqlx::query_as::<_, (Uuid, String, String, DateTime<Utc>, DateTime<Utc>)>(
                        "SELECT id, name, visibility, created_at, updated_at FROM projects",
                    )
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|(id, name, visibility, created_at, updated_at)| ProjectRow {
                        id,
                        name,
                        visibility,
                        created_at,
                        updated_at,
                    })
                    .collect())
            })
        })
        .await
    }

    async fn list_org_subscriptions_raw(&self, org_id: Uuid) -> StoreResult<Vec<SubscriptionRow>> {
        crate::store::with_optional_org(&self.pool, Some(org_id), move |tx| {
            Box::pin(async move {
                    let rows = sqlx::query_as::<
                        _,
                        (Uuid, String, String, DateTime<Utc>, DateTime<Utc>),
                    >(
                        "SELECT id, plan, status, current_period_end, created_at FROM subscriptions WHERE org_id = $1",
                    )
                    .bind(org_id)
                    .fetch_all(&mut **tx)
                    .await?;
                    Ok(rows
                        .into_iter()
                        .map(|(id, plan, status, current_period_end, created_at)| SubscriptionRow {
                            id,
                            plan,
                            status,
                            current_period_end,
                            created_at,
                        })
                        .collect())
            })
        })
        .await
    }

    async fn list_org_hosted_mocks_raw(&self, org_id: Uuid) -> StoreResult<Vec<HostedMock>> {
        // #832: run under the org GUC so the hosted_mocks RLS policy enforces
        // isolation. The `WHERE org_id` stays as defense-in-depth.
        crate::store::with_org_context(&self.pool, org_id, move |tx| {
            Box::pin(async move {
                sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks WHERE org_id = $1")
                    .bind(org_id)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(Into::into)
            })
        })
        .await
    }

    async fn delete_user_data_cascade(&self, user_id: Uuid) -> StoreResult<usize> {
        let mut tx = self.owner_pool.begin().await?;

        let owned_orgs =
            sqlx::query_as::<_, (Uuid,)>("SELECT id FROM organizations WHERE owner_id = $1")
                .bind(user_id)
                .fetch_all(&mut *tx)
                .await?;
        let owned_count = owned_orgs.len();

        for (org_id,) in &owned_orgs {
            let (member_count,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM org_members WHERE org_id = $1 AND user_id != $2",
            )
            .bind(org_id)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;

            if member_count > 0 {
                let new_owner = sqlx::query_as::<_, (Uuid, Uuid)>(
                    "SELECT id, user_id FROM org_members WHERE org_id = $1 AND user_id != $2 ORDER BY CASE role WHEN 'admin' THEN 1 WHEN 'member' THEN 2 END LIMIT 1",
                )
                .bind(org_id)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;

                if let Some((member_id, new_owner_user_id)) = new_owner {
                    sqlx::query("UPDATE organizations SET owner_id = $1 WHERE id = $2")
                        .bind(new_owner_user_id)
                        .bind(org_id)
                        .execute(&mut *tx)
                        .await?;

                    sqlx::query("UPDATE org_members SET role = 'owner' WHERE id = $1")
                        .bind(member_id)
                        .execute(&mut *tx)
                        .await?;
                }
            } else {
                sqlx::query("DELETE FROM organizations WHERE id = $1")
                    .bind(org_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }

        sqlx::query("DELETE FROM org_members WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM user_settings WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM api_tokens WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(owned_count)
    }
}
