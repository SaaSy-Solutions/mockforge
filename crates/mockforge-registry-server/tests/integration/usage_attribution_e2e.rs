//! RLS-backed HTTP coverage for owner-wide usage attribution and dashboard rows.
use chrono::{Datelike, Utc};
use reqwest::Client;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

async fn fixture() -> (Client, String, PgPool) {
    let base = std::env::var("REGISTRY_URL").expect("REGISTRY_URL must be set");
    let db = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = PgPoolOptions::new().max_connections(2).connect(&db).await.unwrap();
    (Client::new(), base, pool)
}

async fn register(
    client: &Client,
    base: &str,
    pool: &PgPool,
    prefix: &str,
) -> (String, Uuid, Uuid) {
    let suffix = Utc::now().timestamp_micros();
    let username = format!("{prefix}_{suffix}");
    let response = client.post(format!("{base}/api/v1/auth/register"))
        .json(&json!({"username": username, "email": format!("{username}@test.local"), "password": "SecureP@ssw0rd!2024"}))
        .send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let token = body["access_token"]
        .as_str()
        .or_else(|| body["token"].as_str())
        .unwrap()
        .to_string();
    let owner: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE username=$1")
        .bind(&username)
        .fetch_one(pool)
        .await
        .unwrap();
    let org_response = client.post(format!("{base}/api/v1/organizations"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({"name": format!("{prefix} A {suffix}"), "slug": format!("{prefix}-a-{suffix}")}))
        .send().await.unwrap();
    let org: Value = org_response.json().await.unwrap();
    (token, owner, Uuid::parse_str(org["id"].as_str().unwrap()).unwrap())
}

async fn add_org(pool: &PgPool, owner: Uuid, name: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO organizations(name,slug,owner_id) VALUES($1,$2,$3) RETURNING id",
    )
    .bind(name)
    .bind(format!("{}-{}", name.to_lowercase().replace(' ', "-"), Uuid::new_v4()))
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn seed_usage(pool: &PgPool, org: Uuid, requests: i64, name: &str, status: &str) -> Uuid {
    let period = Utc::now().date_naive().with_day(1).unwrap();
    sqlx::query("INSERT INTO usage_counters(org_id,period_start,requests) VALUES($1,$2,$3) ON CONFLICT(org_id,period_start) DO UPDATE SET requests=EXCLUDED.requests")
        .bind(org).bind(period).bind(requests).execute(pool).await.unwrap();
    let id: Uuid = sqlx::query_scalar("INSERT INTO hosted_mocks(org_id,name,slug,config_json,status,health_status) VALUES($1,$2,$3,'{}',$4,$5) RETURNING id")
        .bind(org).bind(name).bind(format!("mock-{}", Uuid::new_v4())).bind(status).bind(if status == "failed" { "unhealthy" } else { "healthy" })
        .fetch_one(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO deployment_metrics(hosted_mock_id,period_start,requests) VALUES($1,$2,$3)",
    )
    .bind(id)
    .bind(period)
    .bind(requests * 10)
    .execute(pool)
    .await
    .unwrap();
    id
}

#[tokio::test]
#[ignore = "requires Postgres + running RLS-enabled registry"]
async fn owner_and_member_usage_attribution_obeys_org_rls() {
    let (client, base, pool) = fixture().await;
    let (token, owner, org_a) = register(&client, &base, &pool, "usage_owner").await;
    let org_b = add_org(&pool, owner, "Usage Secret Org B").await;
    let mock_a = seed_usage(&pool, org_a, 11, "Usage Mock A", "active").await;
    let mock_b = seed_usage(&pool, org_b, 17, "Usage Secret Mock B", "active").await;
    let period = Utc::now().date_naive().with_day(1).unwrap();
    sqlx::query("INSERT INTO free_hosted_request_periods(owner_user_id,period_start,requests,granted_requests) VALUES($1,$2,28,100) ON CONFLICT(owner_user_id,period_start) DO UPDATE SET requests=28,granted_requests=100")
        .bind(owner).bind(period).execute(&pool).await.unwrap();

    let response = client
        .get(format!("{base}/api/v1/usage"))
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Organization-Id", org_a.to_string())
        .send()
        .await
        .unwrap();
    let body: Value = response.json().await.unwrap();
    // Registration also creates the owner's personal org, so the owner owns three.
    assert_eq!(body["organizations"].as_array().unwrap().len(), 3, "{body}");
    assert_eq!(body["hosted_mocks"].as_array().unwrap().len(), 2, "{body}");
    assert_eq!(body["other_organizations_requests"], 0);
    assert!(body["organizations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == org_b.to_string() && item["requests"] == 17));
    assert!(body["hosted_mocks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == mock_b.to_string() && item["requests"] == 170));

    let mint = client
        .post(format!("{base}/api/v1/tokens"))
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Organization-Id", org_a.to_string())
        .json(&json!({"name":"usage scope test","scopes":["read:usage"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(mint.status(), reqwest::StatusCode::OK);
    let mint_body: Value = mint.json().await.unwrap();
    let api_token = mint_body["token"].as_str().unwrap();
    let scoped = client
        .get(format!("{base}/api/v1/usage"))
        .header("Authorization", format!("Bearer {api_token}"))
        .header("X-Organization-Id", org_a.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(scoped.status(), reqwest::StatusCode::OK);
    let scoped_body: Value = scoped.json().await.unwrap();
    assert_eq!(scoped_body["organizations"].as_array().unwrap().len(), 1, "{scoped_body}");
    assert!(!scoped_body.to_string().contains("Usage Secret Org B"));

    let (member, member_id, _) = register(&client, &base, &pool, "usage_member").await;
    sqlx::query("INSERT INTO org_members(org_id,user_id,role) VALUES($1,$2,'member')")
        .bind(org_a)
        .bind(member_id)
        .execute(&pool)
        .await
        .unwrap();
    let response = client
        .get(format!("{base}/api/v1/usage"))
        .header("Authorization", format!("Bearer {member}"))
        .header("X-Organization-Id", org_a.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let text = body.to_string();
    assert_eq!(body["organizations"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["hosted_mocks"].as_array().unwrap().len(), 1, "{body}");
    assert!(!text.contains("Usage Secret Org B") && !text.contains("Usage Secret Mock B"));
    assert_eq!(body["other_organizations_requests"], 17);

    sqlx::query("UPDATE organizations SET plan='pro' WHERE id=$1")
        .bind(org_a)
        .execute(&pool)
        .await
        .unwrap();
    let paid = client
        .get(format!("{base}/api/v1/usage"))
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Organization-Id", org_a.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(paid.status(), reqwest::StatusCode::OK);
    let paid_body: Value = paid.json().await.unwrap();
    assert!(paid_body["shared_requests"].is_null());
    assert!(paid_body["shared_limit"].is_null());
    assert!(paid_body["other_organizations_requests"].is_null());
    assert!(body["hosted_mocks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == mock_a.to_string()));
}

#[tokio::test]
#[ignore = "requires Postgres + running RLS-enabled registry"]
async fn dashboard_lists_failed_current_org_mock_only() {
    let (client, base, pool) = fixture().await;
    let (token, owner, org_a) = register(&client, &base, &pool, "dashboard_owner").await;
    let org_b = add_org(&pool, owner, "Dashboard Secret Org B").await;
    let failed_id = seed_usage(&pool, org_a, 2, "Dashboard Failed Mock", "failed").await;
    seed_usage(&pool, org_b, 3, "Dashboard Other Org Mock", "active").await;
    let response = client
        .get(format!("{base}/api/v1/dashboard"))
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Organization-Id", org_a.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let servers = body["servers"].as_array().unwrap();
    let failed = servers
        .iter()
        .find(|row| row["deployment_id"] == failed_id.to_string())
        .expect("failed mock missing");
    assert_eq!(failed["running"], false);
    assert_eq!(failed["health_status"], "unhealthy");
    assert_eq!(failed["deployment_status"], "failed");
    assert!(!body.to_string().contains("Dashboard Other Org Mock"));

    let pending_id = seed_usage(&pool, org_a, 4, "Dashboard Pending Mock", "pending").await;
    let response = client
        .get(format!("{base}/api/v1/dashboard"))
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Organization-Id", org_a.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    let pending = body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["deployment_id"] == pending_id.to_string())
        .expect("pending mock missing");
    assert_eq!(pending["deployment_status"], "pending");
    assert_eq!(pending["running"], false);
    assert!(pending["uptime_seconds"].is_null());
}
