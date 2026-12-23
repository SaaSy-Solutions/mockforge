//! Organization model for multi-tenancy

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

/// Organization plan type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Plan {
    #[default]
    Free,
    Pro,
    Team,
}

/// Organization model
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct Organization {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub owner_id: Uuid,
    pub plan: String, // Stored as VARCHAR, converted via methods
    pub limits_json: serde_json::Value,
    pub stripe_customer_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Internal organization exempt from billing: no Stripe subscription is
    /// needed and no plan limit, overage cutoff, or metered AI-credit
    /// drawdown applies. Only a site admin (`users.is_admin`) can change it.
    /// Defaults to false for rows and stores that predate the column.
    #[sqlx(default)]
    #[serde(default)]
    pub billing_exempt: bool,
}

/// Organization member role
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum OrgRole {
    Owner,
    Admin,
    #[default]
    Member,
}

/// Organization member
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct OrgMember {
    pub id: Uuid,
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub role: String, // Stored as VARCHAR, converted via methods
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[cfg(feature = "postgres")]
impl Organization {
    /// Get plan as enum
    pub fn plan(&self) -> Plan {
        match self.plan.as_str() {
            "free" => Plan::Free,
            "pro" => Plan::Pro,
            "team" => Plan::Team,
            _ => Plan::Free,
        }
    }

    /// The limits to enforce for this organization: the exempt profile for a
    /// billing-exempt org, otherwise the stored `limits_json`. Enforcement
    /// paths read this rather than `limits_json` directly.
    pub fn limits(&self) -> serde_json::Value {
        if self.billing_exempt {
            billing_exempt_limits()
        } else {
            self.limits_json.clone()
        }
    }

    /// Set or clear the billing exemption. Callers must have verified that
    /// the actor is a site admin.
    pub async fn set_billing_exempt(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
        billing_exempt: bool,
    ) -> sqlx::Result<Option<Self>> {
        sqlx::query_as::<_, Self>(
            "UPDATE organizations SET billing_exempt = $1, updated_at = NOW() WHERE id = $2 RETURNING *",
        )
        .bind(billing_exempt)
        .bind(org_id)
        .fetch_optional(executor)
        .await
    }

    /// Create a new organization
    /// Also creates the owner membership automatically
    pub async fn create(
        conn: &mut sqlx::PgConnection,
        name: &str,
        slug: &str,
        owner_id: Uuid,
        plan: Plan,
    ) -> sqlx::Result<Self> {
        let limits = get_default_limits(plan);

        // Use a transaction to create org and owner membership atomically
        let mut tx = sqlx::Connection::begin(&mut *conn).await?;

        let org = sqlx::query_as::<_, Self>(
            r#"
            INSERT INTO organizations (name, slug, owner_id, plan, limits_json)
            VALUES ($1, $2, $3, $4, $5)
            RETURNING *
            "#,
        )
        .bind(name)
        .bind(slug)
        .bind(owner_id)
        .bind(plan.to_string())
        .bind(serde_json::to_value(&limits).map_err(|e| sqlx::Error::Protocol(e.to_string()))?)
        .fetch_one(&mut *tx)
        .await?;

        // Create owner membership
        sqlx::query(
            r#"
            INSERT INTO org_members (org_id, user_id, role)
            VALUES ($1, $2, 'owner')
            ON CONFLICT (org_id, user_id) DO NOTHING
            "#,
        )
        .bind(org.id)
        .bind(owner_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(org)
    }

    /// Find organization by ID
    pub async fn find_by_id(
        executor: impl sqlx::PgExecutor<'_>,
        id: Uuid,
    ) -> sqlx::Result<Option<Self>> {
        sqlx::query_as::<_, Self>("SELECT * FROM organizations WHERE id = $1")
            .bind(id)
            .fetch_optional(executor)
            .await
    }

    /// Find organization by slug
    pub async fn find_by_slug(
        executor: impl sqlx::PgExecutor<'_>,
        slug: &str,
    ) -> sqlx::Result<Option<Self>> {
        sqlx::query_as::<_, Self>("SELECT * FROM organizations WHERE slug = $1")
            .bind(slug)
            .fetch_optional(executor)
            .await
    }

    /// Get organizations for a user (as owner or member)
    pub async fn find_by_user(
        executor: impl sqlx::PgExecutor<'_>,
        user_id: Uuid,
    ) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as::<_, Self>(
            r#"
            SELECT DISTINCT o.*
            FROM organizations o
            LEFT JOIN org_members om ON o.id = om.org_id
            WHERE o.owner_id = $1 OR om.user_id = $1
            ORDER BY o.created_at DESC
            "#,
        )
        .bind(user_id)
        .fetch_all(executor)
        .await
    }

    /// The org a request with no `X-Organization-*` header runs against.
    ///
    /// An org the user owns wins; among several owned orgs the newest is
    /// picked, which is what header-less resolution has always returned. A
    /// user who owns nothing (invited into someone else's org, never created
    /// their own) falls back to the org they joined first. Every tie is broken
    /// by id so the answer never flips between requests.
    ///
    /// `resolve_org_context` and `GET /api/v1/users/me` (`default_org_id`)
    /// both call this, so the UI's default org and the server's always agree.
    pub async fn find_default_for_user(
        executor: impl sqlx::PgExecutor<'_>,
        user_id: Uuid,
    ) -> sqlx::Result<Option<Self>> {
        sqlx::query_as::<_, Self>(
            r#"
            SELECT o.*
            FROM organizations o
            LEFT JOIN org_members om ON om.org_id = o.id AND om.user_id = $1
            WHERE o.owner_id = $1 OR om.user_id IS NOT NULL
            ORDER BY (o.owner_id = $1) DESC,
                     CASE WHEN o.owner_id = $1 THEN o.created_at END DESC,
                     om.created_at ASC,
                     o.id ASC
            LIMIT 1
            "#,
        )
        .bind(user_id)
        .fetch_optional(executor)
        .await
    }

    /// Get or create user's personal organization
    /// This ensures every user has at least one org (backward compatibility)
    pub async fn get_or_create_personal_org(
        conn: &mut sqlx::PgConnection,
        user_id: Uuid,
        username: &str,
    ) -> sqlx::Result<Self> {
        // Try to find existing personal org
        if let Some(org) = sqlx::query_as::<_, Self>(
            "SELECT * FROM organizations WHERE owner_id = $1 ORDER BY created_at ASC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?
        {
            return Ok(org);
        }

        // Create new personal org
        let slug = format!(
            "org-{}",
            username
                .to_lowercase()
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .replace("--", "-")
        );

        // Ensure slug is unique
        let mut final_slug = slug.clone();
        let mut counter = 1;
        while Organization::find_by_slug(&mut *conn, &final_slug).await?.is_some() {
            final_slug = format!("{}-{}", slug, counter);
            counter += 1;
        }

        Self::create(
            &mut *conn,
            &format!("{}'s Organization", username),
            &final_slug,
            user_id,
            Plan::Free,
        )
        .await
    }

    /// Update organization plan
    pub async fn update_plan(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
        plan: Plan,
    ) -> sqlx::Result<()> {
        let limits = get_default_limits(plan);

        sqlx::query(
            r#"
            UPDATE organizations
            SET plan = $1, limits_json = $2, updated_at = NOW()
            WHERE id = $3
            "#,
        )
        .bind(plan.to_string())
        .bind(serde_json::to_value(&limits).map_err(|e| sqlx::Error::Protocol(e.to_string()))?)
        .bind(org_id)
        .execute(executor)
        .await?;

        Ok(())
    }

    /// Update Stripe customer ID
    pub async fn update_stripe_customer_id(
        pool: &sqlx::PgPool,
        org_id: Uuid,
        stripe_customer_id: Option<&str>,
    ) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE organizations SET stripe_customer_id = $1, updated_at = NOW() WHERE id = $2",
        )
        .bind(stripe_customer_id)
        .bind(org_id)
        .execute(pool)
        .await?;

        Ok(())
    }
}

impl std::fmt::Display for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Plan::Free => write!(f, "free"),
            Plan::Pro => write!(f, "pro"),
            Plan::Team => write!(f, "team"),
        }
    }
}

#[cfg(feature = "postgres")]
impl OrgMember {
    /// Get role as enum
    pub fn role(&self) -> OrgRole {
        match self.role.as_str() {
            "owner" => OrgRole::Owner,
            "admin" => OrgRole::Admin,
            "member" => OrgRole::Member,
            _ => OrgRole::Member,
        }
    }

    /// Add a member to an organization
    pub async fn create(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
        user_id: Uuid,
        role: OrgRole,
    ) -> sqlx::Result<Self> {
        sqlx::query_as::<_, Self>(
            r#"
            INSERT INTO org_members (org_id, user_id, role)
            VALUES ($1, $2, $3)
            RETURNING *
            "#,
        )
        .bind(org_id)
        .bind(user_id)
        .bind(role.to_string())
        .fetch_one(executor)
        .await
    }

    /// Find member by org and user
    pub async fn find(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
        user_id: Uuid,
    ) -> sqlx::Result<Option<Self>> {
        sqlx::query_as::<_, Self>("SELECT * FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org_id)
            .bind(user_id)
            .fetch_optional(executor)
            .await
    }

    /// Get all members of an organization
    pub async fn find_by_org(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
    ) -> sqlx::Result<Vec<Self>> {
        sqlx::query_as::<_, Self>(
            "SELECT * FROM org_members WHERE org_id = $1 ORDER BY created_at ASC",
        )
        .bind(org_id)
        .fetch_all(executor)
        .await
    }

    /// Update member role
    pub async fn update_role(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
        user_id: Uuid,
        role: OrgRole,
    ) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE org_members SET role = $1, updated_at = NOW() WHERE org_id = $2 AND user_id = $3",
        )
        .bind(role.to_string())
        .bind(org_id)
        .bind(user_id)
        .execute(executor)
        .await?;

        Ok(())
    }

    /// Remove member from organization
    pub async fn delete(
        executor: impl sqlx::PgExecutor<'_>,
        org_id: Uuid,
        user_id: Uuid,
    ) -> sqlx::Result<()> {
        sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = $2")
            .bind(org_id)
            .bind(user_id)
            .execute(executor)
            .await?;

        Ok(())
    }
}

impl std::fmt::Display for OrgRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OrgRole::Owner => write!(f, "owner"),
            OrgRole::Admin => write!(f, "admin"),
            OrgRole::Member => write!(f, "member"),
        }
    }
}

impl OrgRole {
    pub fn can_manage_members(&self) -> bool {
        matches!(self, OrgRole::Owner | OrgRole::Admin)
    }

    pub fn can_manage_billing(&self) -> bool {
        matches!(self, OrgRole::Owner)
    }
}

impl Plan {
    /// Default entitlements for a newly created or downgraded organization.
    #[cfg(feature = "postgres")]
    pub fn default_limits(self) -> serde_json::Value {
        get_default_limits(self)
    }
}

/// Limits that never stay finite for a billing-exempt organization, even on
/// Team, which bounds them. Every reader treats `-1` as unlimited.
#[cfg(feature = "postgres")]
const EXEMPT_UNLIMITED_KEYS: [&str; 20] = [
    "max_collaborators",
    "max_environments",
    "requests_per_30d",
    "storage_gb",
    "ai_tokens_per_month",
    "runner_seconds_per_month",
    "max_concurrent_runs",
    "max_tunnel_reservations",
    "max_custom_domains",
    "tunnel_bytes_per_month",
    "max_snapshots",
    "snapshot_bytes_quota",
    "log_bytes_per_month",
    "max_clone_models",
    "capture_bytes_quota",
    "max_plugins_per_mock",
    "max_plugin_invoke_ms_per_month",
    "max_plugin_memory_mb",
    "max_projects",
    "max_hosted_mocks",
];

/// Limits for a billing-exempt organization: Team with every quota and count
/// lifted to `-1` (unlimited). The per-mock body and RPS caps keep their Team
/// values, because the proxy treats those as infrastructure floors and never
/// unlocks them with `-1`; retention windows keep Team's durations.
#[cfg(feature = "postgres")]
pub fn billing_exempt_limits() -> serde_json::Value {
    let mut limits = get_default_limits(Plan::Team);
    if let Some(map) = limits.as_object_mut() {
        for key in EXEMPT_UNLIMITED_KEYS {
            map.insert(key.to_string(), serde_json::json!(-1));
        }
    }
    limits
}

/// Get default limits for a plan
#[cfg(feature = "postgres")]
fn get_default_limits(plan: Plan) -> serde_json::Value {
    match plan {
        Plan::Free => serde_json::json!({
            "max_projects": 1,
            "max_collaborators": 1,
            "max_environments": 1,
            "requests_per_30d": 10000,
            "storage_gb": 1,
            "max_plugins_published": 1,
            "max_templates_published": 3,
            "max_scenarios_published": 1,
            "max_publisher_keys": 3, // ed25519 keys per user (active count)
            "ai_tokens_per_month": 5000, // capped platform AI evaluation allowance
            "hosted_mocks": true,
            "max_hosted_mocks": 1,
            "mock_request_body_mb": 1, // one-megabyte cap for the free hosted mock
            "mock_rps_limit": 10, // 10 RPS per free hosted mock
            "runner_seconds_per_month": 0, // no test execution on Free
            "max_concurrent_runs": 0,
            "max_tunnel_reservations": 1, // 1 ephemeral subdomain
            "max_custom_domains": 0,
            "tunnel_bytes_per_month": 1_000_000_000, // 1 GB
            "max_snapshots": 3,
            "snapshot_retention_days": 7,
            "snapshot_bytes_quota": 100_000_000, // 100 MB
            "log_retention_days": 1, // tease only
            "log_bytes_per_month": 100_000_000, // 100 MB
            "max_clone_models": 0,
            "capture_bytes_quota": 100_000_000 // 100 MB
        }),
        Plan::Pro => serde_json::json!({
            "max_projects": 10,
            "max_collaborators": 5,
            "max_environments": 3,
            "requests_per_30d": 250000,
            "storage_gb": 20,
            "max_plugins_published": 10,
            "max_templates_published": 50,
            "max_scenarios_published": 20,
            "max_publisher_keys": 25,
            "ai_tokens_per_month": 100000,
            "hosted_mocks": true,
            "max_hosted_mocks": 3,
            "mock_request_body_mb": 10, // 10 MB request body cap per hosted mock
            "mock_rps_limit": 100, // 100 RPS per hosted mock
            "runner_seconds_per_month": 30000, // 500 runner-minutes/month
            "max_concurrent_runs": 1,
            "max_tunnel_reservations": 3,
            "max_custom_domains": 1,
            "tunnel_bytes_per_month": 50_000_000_000_i64, // 50 GB
            "max_snapshots": 50,
            "snapshot_retention_days": 30,
            "snapshot_bytes_quota": 5_000_000_000_i64, // 5 GB
            "log_retention_days": 7,
            "log_bytes_per_month": 50_000_000_000_i64, // 50 GB
            "max_clone_models": 2,
            "capture_bytes_quota": 5_000_000_000_i64 // 5 GB
        }),
        Plan::Team => serde_json::json!({
            "max_projects": -1, // unlimited
            "max_collaborators": 20,
            "max_environments": 10,
            "requests_per_30d": 1000000,
            "storage_gb": 100,
            "max_plugins_published": -1, // unlimited
            "max_templates_published": -1, // unlimited
            "max_scenarios_published": -1, // unlimited
            "max_publisher_keys": -1, // unlimited
            "ai_tokens_per_month": 1000000,
            "hosted_mocks": true,
            // Bounded since #1985: each paid hosted mock can be a Fly machine.
            // Raise one org's cap with an admin quota override.
            "max_hosted_mocks": 10,
            "mock_request_body_mb": 50, // 50 MB request body cap per hosted mock
            "mock_rps_limit": 1000, // 1000 RPS per hosted mock
            "runner_seconds_per_month": 300000, // 5000 runner-minutes/month
            "max_concurrent_runs": 3,
            "max_tunnel_reservations": 10,
            "max_custom_domains": 5,
            "tunnel_bytes_per_month": 500_000_000_000_i64, // 500 GB
            "max_snapshots": 500,
            "snapshot_retention_days": 90,
            "snapshot_bytes_quota": 50_000_000_000_i64, // 50 GB
            "log_retention_days": 30,
            "log_bytes_per_month": 500_000_000_000_i64, // 500 GB
            "max_clone_models": 10,
            "capture_bytes_quota": 50_000_000_000_i64 // 50 GB
        }),
    }
}

/// Get permissions for a role
/// Returns Vec<Permission> with all granted permissions based on role inheritance
/// Owner: All permissions
/// Admin: OrgRead, OrgManageMembers + marketplace publish/update permissions + hosted mocks
/// Member: Read-only permissions for all resources
impl OrgRole {
    pub fn get_permissions(&self) -> Vec<crate::permissions::Permission> {
        use crate::permissions::Permission;

        match self {
            OrgRole::Owner => vec![
                // Organization permissions
                Permission::OrgRead,
                Permission::OrgUpdate,
                Permission::OrgDelete,
                Permission::OrgManageMembers,
                Permission::OrgManageBilling,
                // Plugin permissions
                Permission::PluginRead,
                Permission::PluginPublish,
                Permission::PluginYank,
                Permission::PluginVerify,
                // Template permissions
                Permission::TemplateRead,
                Permission::TemplatePublish,
                Permission::TemplateUpdate,
                Permission::TemplateDelete,
                // Scenario permissions
                Permission::ScenarioRead,
                Permission::ScenarioPublish,
                Permission::ScenarioUpdate,
                Permission::ScenarioDelete,
                // Review permissions
                Permission::ReviewCreate,
                Permission::ReviewUpdate,
                Permission::ReviewDelete,
                Permission::ReviewModerate,
                // Hosted Mock permissions
                Permission::HostedMockRead,
                Permission::HostedMockCreate,
                Permission::HostedMockUpdate,
                Permission::HostedMockDelete,
                Permission::HostedMockMetrics,
                // Usage permissions
                Permission::UsageRead,
                // Admin permissions
                Permission::AdminAll,
            ],

            OrgRole::Admin => vec![
                // Organization permissions
                Permission::OrgRead,
                Permission::OrgManageMembers,
                // Plugin permissions
                Permission::PluginRead,
                Permission::PluginPublish,
                // Template permissions
                Permission::TemplateRead,
                Permission::TemplatePublish,
                Permission::TemplateUpdate,
                // Scenario permissions
                Permission::ScenarioRead,
                Permission::ScenarioPublish,
                Permission::ScenarioUpdate,
                // Review permissions
                Permission::ReviewCreate,
                Permission::ReviewUpdate,
                Permission::ReviewModerate,
                // Hosted Mock permissions
                Permission::HostedMockRead,
                Permission::HostedMockCreate,
                Permission::HostedMockUpdate,
                Permission::HostedMockMetrics,
                // Usage permissions
                Permission::UsageRead,
            ],

            OrgRole::Member => vec![
                // Organization permissions
                Permission::OrgRead,
                // Plugin permissions
                Permission::PluginRead,
                // Template permissions
                Permission::TemplateRead,
                // Scenario permissions
                Permission::ScenarioRead,
                // Review permissions
                Permission::ReviewCreate,
                // Hosted Mock permissions
                Permission::HostedMockRead,
                // Usage permissions
                Permission::UsageRead,
            ],
        }
    }
}

#[cfg(all(test, feature = "postgres"))]
mod tests {
    use super::*;

    #[test]
    fn test_plan_default() {
        assert_eq!(Plan::default(), Plan::Free);
    }

    #[test]
    fn test_plan_to_string() {
        assert_eq!(Plan::Free.to_string(), "free");
        assert_eq!(Plan::Pro.to_string(), "pro");
        assert_eq!(Plan::Team.to_string(), "team");
    }

    #[test]
    fn test_plan_serialization() {
        let plan = Plan::Free;
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(json, "\"free\"");

        let plan = Plan::Pro;
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(json, "\"pro\"");

        let plan = Plan::Team;
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(json, "\"team\"");
    }

    #[test]
    fn test_plan_deserialization() {
        let plan: Plan = serde_json::from_str("\"free\"").unwrap();
        assert_eq!(plan, Plan::Free);

        let plan: Plan = serde_json::from_str("\"pro\"").unwrap();
        assert_eq!(plan, Plan::Pro);

        let plan: Plan = serde_json::from_str("\"team\"").unwrap();
        assert_eq!(plan, Plan::Team);
    }

    #[test]
    fn test_plan_equality() {
        assert_eq!(Plan::Free, Plan::Free);
        assert_ne!(Plan::Free, Plan::Pro);
        assert_ne!(Plan::Pro, Plan::Team);
    }

    #[test]
    fn test_org_role_default() {
        assert_eq!(OrgRole::default(), OrgRole::Member);
    }

    #[test]
    fn test_org_role_to_string() {
        assert_eq!(OrgRole::Owner.to_string(), "owner");
        assert_eq!(OrgRole::Admin.to_string(), "admin");
        assert_eq!(OrgRole::Member.to_string(), "member");
    }

    #[test]
    fn test_org_role_serialization() {
        let role = OrgRole::Owner;
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(json, "\"owner\"");

        let role = OrgRole::Admin;
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(json, "\"admin\"");

        let role = OrgRole::Member;
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(json, "\"member\"");
    }

    #[test]
    fn test_org_role_deserialization() {
        let role: OrgRole = serde_json::from_str("\"owner\"").unwrap();
        assert_eq!(role, OrgRole::Owner);

        let role: OrgRole = serde_json::from_str("\"admin\"").unwrap();
        assert_eq!(role, OrgRole::Admin);

        let role: OrgRole = serde_json::from_str("\"member\"").unwrap();
        assert_eq!(role, OrgRole::Member);
    }

    #[test]
    fn test_org_role_can_manage_members() {
        assert!(OrgRole::Owner.can_manage_members());
        assert!(OrgRole::Admin.can_manage_members());
        assert!(!OrgRole::Member.can_manage_members());
    }

    #[test]
    fn test_org_role_can_manage_billing() {
        assert!(OrgRole::Owner.can_manage_billing());
        assert!(!OrgRole::Admin.can_manage_billing());
        assert!(!OrgRole::Member.can_manage_billing());
    }

    #[test]
    fn test_organization_plan_method() {
        let org = Organization {
            id: Uuid::new_v4(),
            name: "Test Org".to_string(),
            slug: "test-org".to_string(),
            owner_id: Uuid::new_v4(),
            plan: "free".to_string(),
            limits_json: serde_json::json!({}),
            stripe_customer_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            billing_exempt: false,
        };

        assert_eq!(org.plan(), Plan::Free);

        let org = Organization {
            plan: "pro".to_string(),
            ..org
        };
        assert_eq!(org.plan(), Plan::Pro);

        let org = Organization {
            plan: "team".to_string(),
            ..org
        };
        assert_eq!(org.plan(), Plan::Team);

        // Invalid plan should default to Free
        let org = Organization {
            plan: "invalid".to_string(),
            ..org
        };
        assert_eq!(org.plan(), Plan::Free);
    }

    #[test]
    fn test_org_member_role_method() {
        let member = OrgMember {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            role: "owner".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        assert_eq!(member.role(), OrgRole::Owner);

        let member = OrgMember {
            role: "admin".to_string(),
            ..member
        };
        assert_eq!(member.role(), OrgRole::Admin);

        let member = OrgMember {
            role: "member".to_string(),
            ..member
        };
        assert_eq!(member.role(), OrgRole::Member);

        // Invalid role should default to Member
        let member = OrgMember {
            role: "invalid".to_string(),
            ..member
        };
        assert_eq!(member.role(), OrgRole::Member);
    }

    #[test]
    fn test_get_default_limits_free() {
        let limits = get_default_limits(Plan::Free);

        assert_eq!(limits["max_projects"], 1);
        assert_eq!(limits["max_collaborators"], 1);
        assert_eq!(limits["max_environments"], 1);
        assert_eq!(limits["requests_per_30d"], 10000);
        assert_eq!(limits["storage_gb"], 1);
        assert_eq!(limits["max_plugins_published"], 1);
        assert_eq!(limits["max_templates_published"], 3);
        assert_eq!(limits["max_scenarios_published"], 1);
        assert_eq!(limits["ai_tokens_per_month"], 5000);
        assert_eq!(limits["hosted_mocks"], true);
        assert_eq!(limits["max_hosted_mocks"], 1);
        assert_eq!(limits["mock_request_body_mb"], 1);
        assert_eq!(limits["mock_rps_limit"], 10);
    }

    #[test]
    fn test_get_default_limits_pro() {
        let limits = get_default_limits(Plan::Pro);

        assert_eq!(limits["max_projects"], 10);
        assert_eq!(limits["max_collaborators"], 5);
        assert_eq!(limits["max_environments"], 3);
        assert_eq!(limits["requests_per_30d"], 250000);
        assert_eq!(limits["storage_gb"], 20);
        assert_eq!(limits["max_plugins_published"], 10);
        assert_eq!(limits["max_templates_published"], 50);
        assert_eq!(limits["max_scenarios_published"], 20);
        assert_eq!(limits["ai_tokens_per_month"], 100000);
        assert_eq!(limits["hosted_mocks"], true);
        assert_eq!(limits["max_hosted_mocks"], 3);
        assert_eq!(limits["mock_request_body_mb"], 10);
        assert_eq!(limits["mock_rps_limit"], 100);
    }

    #[test]
    fn test_get_default_limits_team() {
        let limits = get_default_limits(Plan::Team);

        assert_eq!(limits["max_projects"], -1); // unlimited
        assert_eq!(limits["max_collaborators"], 20);
        assert_eq!(limits["max_environments"], 10);
        assert_eq!(limits["requests_per_30d"], 1000000);
        assert_eq!(limits["storage_gb"], 100);
        assert_eq!(limits["max_plugins_published"], -1); // unlimited
        assert_eq!(limits["max_templates_published"], -1); // unlimited
        assert_eq!(limits["max_scenarios_published"], -1); // unlimited
        assert_eq!(limits["ai_tokens_per_month"], 1000000);
        assert_eq!(limits["hosted_mocks"], true);
        assert_eq!(limits["max_hosted_mocks"], 10);
        assert_eq!(limits["mock_request_body_mb"], 50);
        assert_eq!(limits["mock_rps_limit"], 1000);
    }

    #[test]
    fn test_organization_serialization() {
        let org = Organization {
            id: Uuid::new_v4(),
            name: "Test Org".to_string(),
            slug: "test-org".to_string(),
            owner_id: Uuid::new_v4(),
            plan: "free".to_string(),
            limits_json: serde_json::json!({"max_projects": 1}),
            stripe_customer_id: Some("cus_123".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            billing_exempt: false,
        };

        let json = serde_json::to_string(&org).unwrap();
        assert!(json.contains("Test Org"));
        assert!(json.contains("test-org"));
        assert!(json.contains("free"));
        assert!(json.contains("cus_123"));
    }

    #[test]
    fn test_org_member_serialization() {
        let member = OrgMember {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            role: "admin".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let json = serde_json::to_string(&member).unwrap();
        assert!(json.contains("admin"));
    }

    #[test]
    fn test_plan_copy_and_clone() {
        let plan1 = Plan::Pro;
        let plan2 = plan1;
        let plan3 = plan1;

        assert_eq!(plan1, plan2);
        assert_eq!(plan1, plan3);
    }

    #[test]
    fn test_org_role_copy_and_clone() {
        let role1 = OrgRole::Admin;
        let role2 = role1;
        let role3 = role1;

        assert_eq!(role1, role2);
        assert_eq!(role1, role3);
    }

    #[test]
    fn test_organization_clone() {
        let org = Organization {
            id: Uuid::new_v4(),
            name: "Test Org".to_string(),
            slug: "test-org".to_string(),
            owner_id: Uuid::new_v4(),
            plan: "free".to_string(),
            limits_json: serde_json::json!({}),
            stripe_customer_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            billing_exempt: false,
        };

        let cloned = org.clone();
        assert_eq!(org.id, cloned.id);
        assert_eq!(org.name, cloned.name);
        assert_eq!(org.slug, cloned.slug);
    }

    #[test]
    fn test_billing_exempt_org_limits_are_unlimited() {
        let org = Organization {
            id: Uuid::new_v4(),
            name: "Internal".to_string(),
            slug: "internal".to_string(),
            owner_id: Uuid::new_v4(),
            plan: "free".to_string(),
            limits_json: get_default_limits(Plan::Free),
            stripe_customer_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            billing_exempt: true,
        };
        let limits = org.limits();
        for key in EXEMPT_UNLIMITED_KEYS {
            assert_eq!(limits[key], -1, "{key} must be unlimited");
        }
        assert_eq!(limits["max_hosted_mocks"], -1);
        assert_eq!(limits["max_templates_published"], -1);
        assert_eq!(limits["max_scenarios_published"], -1);
        assert_eq!(limits["max_publisher_keys"], -1);
        // Infrastructure floors keep Team values; the proxy ignores -1 there.
        assert_eq!(limits["mock_request_body_mb"], 50);
        assert_eq!(limits["mock_rps_limit"], 1000);

        // The same org without the flag keeps its stored Free limits.
        let free = Organization {
            billing_exempt: false,
            ..org
        };
        assert_eq!(free.limits()["requests_per_30d"], 10000);
        assert_eq!(free.limits()["ai_tokens_per_month"], 5000);
    }

    #[test]
    fn test_billing_exempt_defaults_false_when_absent() {
        let org: Organization = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(),
            "name": "Legacy",
            "slug": "legacy",
            "owner_id": Uuid::new_v4(),
            "plan": "free",
            "limits_json": {},
            "stripe_customer_id": null,
            "created_at": Utc::now(),
            "updated_at": Utc::now(),
        }))
        .unwrap();
        assert!(!org.billing_exempt);
    }

    #[test]
    fn test_owner_has_all_permissions() {
        use crate::permissions::Permission;

        let perms = OrgRole::Owner.get_permissions();
        // Owner should have AdminAll
        assert!(perms.contains(&Permission::AdminAll));
        // Owner should have all 28 permission variants
        assert_eq!(perms.len(), 28);
    }

    #[test]
    fn test_admin_permissions_subset_of_owner() {
        let owner_perms = OrgRole::Owner.get_permissions();
        let admin_perms = OrgRole::Admin.get_permissions();

        // Every admin permission should also be in owner's set
        for perm in &admin_perms {
            assert!(owner_perms.contains(perm), "Admin has {:?} but Owner does not", perm);
        }
        // Admin should have fewer permissions than Owner
        assert!(admin_perms.len() < owner_perms.len());
    }

    #[test]
    fn test_member_permissions_subset_of_admin() {
        let admin_perms = OrgRole::Admin.get_permissions();
        let member_perms = OrgRole::Member.get_permissions();

        // Every member permission should also be in admin's set
        for perm in &member_perms {
            assert!(admin_perms.contains(perm), "Member has {:?} but Admin does not", perm);
        }
        // Member should have fewer permissions than Admin
        assert!(member_perms.len() < admin_perms.len());
    }

    #[test]
    fn test_admin_cannot_delete() {
        use crate::permissions::Permission;

        let admin_perms = OrgRole::Admin.get_permissions();
        assert!(!admin_perms.contains(&Permission::OrgDelete));
        assert!(!admin_perms.contains(&Permission::TemplateDelete));
        assert!(!admin_perms.contains(&Permission::ScenarioDelete));
        assert!(!admin_perms.contains(&Permission::ReviewDelete));
        assert!(!admin_perms.contains(&Permission::HostedMockDelete));
        assert!(!admin_perms.contains(&Permission::AdminAll));
    }

    #[test]
    fn test_member_is_read_only_plus_review_create() {
        use crate::permissions::Permission;

        let member_perms = OrgRole::Member.get_permissions();
        let expected = vec![
            Permission::OrgRead,
            Permission::PluginRead,
            Permission::TemplateRead,
            Permission::ScenarioRead,
            Permission::ReviewCreate,
            Permission::HostedMockRead,
            Permission::UsageRead,
        ];
        assert_eq!(member_perms.len(), expected.len());
        for perm in &expected {
            assert!(member_perms.contains(perm), "Member missing {:?}", perm);
        }
    }
}
