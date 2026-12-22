//! CORS preflights, rate limited before anything answers them (#1972).
//!
//! The registry's CORS layer answers every `OPTIONS` request itself, without
//! calling the route it was sent to. So no handler sees a preflight, and
//! neither does any layer inside the CORS one: not the per-caller limit the
//! API's routes carry, and not the per-mock requests-per-second limit that
//! `router::serve_admitted` applies. An unauthenticated flood of preflights
//! at any hosted mock was answered at any rate.
//!
//! This middleware sits outside the CORS layer, which then answers as
//! before. Before that it counts the request the way its route would have
//! been counted had it reached it: against the caller's limit, and, at a
//! hosted mock, against the mock's own requests-per-second limit. A preflight
//! is still never admitted against the owner's quota, as it asks the mock for
//! nothing.

use axum::{
    extract::{Request, State},
    http::{HeaderMap, Method},
    middleware::Next,
    response::{IntoResponse, Response},
    Extension,
};
use uuid::Uuid;

use super::router::{custom_domain_slug, enforce_rps, resolve_proxy_limits, Refused};
use crate::middleware::rate_limit::{rate_limited_response, RateLimiterState};
use crate::models::HostedMock;
use crate::AppState;

/// Rate-limit an `OPTIONS` request, which the CORS layer inside answers as a
/// preflight, and pass on everything else untouched.
pub async fn limit_preflights(
    State(state): State<AppState>,
    Extension(limiter): Extension<RateLimiterState>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::OPTIONS {
        return next.run(request).await;
    }

    // The caller's limit, as every route of the API carries one.
    let caller = limiter.get_rate_limit_key(request.headers());
    if !limiter.check_user(&caller).await {
        tracing::debug!(
            caller,
            path = %request.uri().path(),
            "Preflight rate limit exceeded for the caller"
        );
        return rate_limited_response();
    }

    // The mock's own requests-per-second limit, which its requests share.
    if let Some(deployment) = addressed_mock(&state, request.headers(), request.uri().path()).await
    {
        let rps = resolve_proxy_limits(state.db.pool(), deployment.org_id).await.rps;
        if enforce_rps(state.redis.as_ref(), deployment.id, rps).await.is_err() {
            tracing::debug!(
                deployment_id = %deployment.id,
                "Preflight rate limit exceeded for the mock"
            );
            return Refused::RATE_LIMITED.into_response();
        }
    }

    next.run(request).await
}

/// The hosted mock a request was sent to: by its path, `/mocks/{org}/{slug}`,
/// or by the domain of its own. `None` when it was sent anywhere else, and
/// when the lookup fails, as a limit that cannot tell whose it is does not
/// refuse.
async fn addressed_mock(state: &AppState, headers: &HeaderMap, path: &str) -> Option<HostedMock> {
    if let Some((org_id, slug)) = path_route(path) {
        return HostedMock::find_by_slug(state.db.pool(), org_id, slug).await.ok().flatten();
    }
    let domain = std::env::var("MOCKFORGE_MOCKS_DOMAIN").ok()?;
    let host = headers.get(axum::http::header::HOST)?.to_str().ok()?;
    let slug = custom_domain_slug(host, &domain)?;
    HostedMock::find_active_by_slug(state.db.pool(), slug).await.ok().flatten()
}

/// The organization and slug a hosted mock's path names:
/// `/mocks/{org_id}/{slug}`, with or without a path after the slug
fn path_route(path: &str) -> Option<(Uuid, &str)> {
    let (org_id, after_slug) = path.strip_prefix("/mocks/")?.split_once('/')?;
    Some((Uuid::parse_str(org_id).ok()?, after_slug.split('/').next()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: &str = "5b0e7d64-9cb2-4cf5-a2c2-6a5f4b2ff7f1";

    #[test]
    fn a_mocks_path_names_its_organization_and_slug() {
        for path in [
            "/mocks/ORG/meridian-claims-api",
            "/mocks/ORG/meridian-claims-api/",
            "/mocks/ORG/meridian-claims-api/users/42",
        ] {
            let addressed = path.replace("ORG", ORG);
            let (org, slug) = path_route(&addressed).expect(path);
            assert_eq!(org.to_string(), ORG);
            assert_eq!(slug, "meridian-claims-api", "{path}");
        }
    }

    #[test]
    fn nothing_else_is_a_mocks_path() {
        for path in [
            "/api/v1/hosted-mocks/5b0e7d64/overrides",
            "/mocks",
            "/mocks/",
            "/mocks/meridian-claims-api",
            "/mocks/not-a-uuid/meridian-claims-api",
            "/mocks//meridian-claims-api",
            "/admin/mocks/ORG/meridian-claims-api",
        ] {
            assert!(path_route(&path.replace("ORG", ORG)).is_none(), "{path}");
        }
    }
}
