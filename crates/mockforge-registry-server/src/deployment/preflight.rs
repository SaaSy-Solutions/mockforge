//! CORS preflights at a hosted mock, held to the mock's own limit (#1972).
//!
//! The registry's CORS layer answers every `OPTIONS` request itself, without
//! calling the route it was sent to. So no handler sees a preflight, and
//! neither does any layer inside the CORS one, including the per-mock
//! requests-per-second limit that `router::serve_admitted` applies. An
//! unauthenticated flood of preflights at any hosted mock was answered at any
//! rate.
//!
//! This middleware sits outside the CORS layer, which then answers as
//! before. A preflight that names a hosted mock is first counted against
//! that mock's own requests-per-second limit, which its requests share. It
//! is never counted against the registry's API limiter: that limiter's
//! global budget is shared by every caller of the API, and a mock route
//! never spent it, so one tenant's browser app could otherwise use it up
//! and refuse every other tenant's login. A preflight to anything but a
//! hosted mock is answered as it always was, unlimited. A preflight is
//! never admitted against the owner's quota, as it asks the mock for
//! nothing.
//!
//! Nothing global bounds preflights now, so the lookup of the mock a
//! preflight names is cached, the mocks that do not exist included, and
//! only a few lookups run at once: a flood of preflights at a slug does not
//! become a flood of queries.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::router::{custom_domain_slug, enforce_rps, resolve_proxy_limits, Refused};
use crate::models::HostedMock;
use crate::AppState;

/// How long a mock found for an address is remembered, limit included
const FOUND_TTL: Duration = Duration::from_secs(60);
/// How long an address that names no mock is remembered
const MISSING_TTL: Duration = Duration::from_secs(30);
/// The most addresses remembered at once
const MAX_REMEMBERED: usize = 10_000;
/// The most lookups preflights run at once. A preflight that finds them all
/// taken is answered unlimited, as every preflight once was.
const MAX_LOOKUPS: usize = 8;

/// Hold an `OPTIONS` that names a hosted mock, which the CORS layer answers
/// as a preflight, to the mock's own requests-per-second limit, and pass on
/// everything else untouched.
pub async fn limit_preflights(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if !answered_by_cors(request.method()) {
        return next.run(request).await;
    }
    let Some(address) = address_of(request.headers(), request.uri().path()) else {
        return next.run(request).await;
    };
    let pool = state.db.pool();
    let target = TARGETS
        .resolve(address, |address| async move {
            let deployment = match &address {
                MockAddress::Path(org_id, slug) => {
                    HostedMock::find_by_slug(pool, *org_id, slug).await
                }
                MockAddress::Domain(slug) => HostedMock::find_active_by_slug(pool, slug).await,
            }
            .ok()
            .flatten()?;
            let rps = resolve_proxy_limits(pool, deployment.org_id).await.rps;
            Some(Target {
                deployment_id: deployment.id,
                rps,
            })
        })
        .await;

    if let Some(target) = target {
        if enforce_rps(state.redis.as_ref(), target.deployment_id, target.rps)
            .await
            .is_err()
        {
            tracing::debug!(
                deployment_id = %target.deployment_id,
                "Preflight rate limit exceeded for the mock"
            );
            return Refused::RATE_LIMITED.into_response();
        }
    }

    next.run(request).await
}

/// Whether the CORS layer answers a request itself. It answers every
/// `OPTIONS`, with or without `Access-Control-Request-Method` (tower-http
/// 0.6), so an `OPTIONS` that is not a preflight never reaches its route
/// either: this limit is the only one it meets, and it meets it once.
fn answered_by_cors(method: &Method) -> bool {
    method == Method::OPTIONS
}

/// The address of a hosted mock, as a request names it
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MockAddress {
    /// `/mocks/{org_id}/{slug}`
    Path(Uuid, String),
    /// `{slug}.<MOCKFORGE_MOCKS_DOMAIN>`, whose slug is matched in any case
    Domain(String),
}

/// What limits a preflight at a mock
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    deployment_id: Uuid,
    rps: i64,
}

/// The hosted mock address a request was sent to, by its path or by the
/// domain of its own. `None` when it was sent anywhere else.
fn address_of(headers: &HeaderMap, path: &str) -> Option<MockAddress> {
    if let Some((org_id, slug)) = path_route(path) {
        return Some(MockAddress::Path(org_id, slug.to_string()));
    }
    let domain = std::env::var("MOCKFORGE_MOCKS_DOMAIN").ok()?;
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let slug = custom_domain_slug(host, &domain)?;
    Some(MockAddress::Domain(slug.to_ascii_lowercase()))
}

/// The organization and slug a hosted mock's path names:
/// `/mocks/{org_id}/{slug}`, with or without a path after the slug
fn path_route(path: &str) -> Option<(Uuid, &str)> {
    let (org_id, after_slug) = path.strip_prefix("/mocks/")?.split_once('/')?;
    Some((Uuid::parse_str(org_id).ok()?, after_slug.split('/').next()?))
}

static TARGETS: LazyLock<Targets> = LazyLock::new(Targets::new);

/// The mocks preflights were sent to, as last looked up, and the lookups
/// running now.
struct Targets {
    remembered: Mutex<HashMap<MockAddress, (Instant, Option<Target>)>>,
    lookups: Semaphore,
}

impl Targets {
    fn new() -> Self {
        Self {
            remembered: Mutex::new(HashMap::new()),
            lookups: Semaphore::new(MAX_LOOKUPS),
        }
    }

    /// What limits a preflight at `address`: remembered, or looked up with
    /// `lookup` and remembered. A lookup that fails is remembered as no mock,
    /// as a limit that cannot tell whose it is does not refuse.
    async fn resolve<F, Fut>(&self, address: MockAddress, lookup: F) -> Option<Target>
    where
        F: FnOnce(MockAddress) -> Fut,
        Fut: Future<Output = Option<Target>>,
    {
        if let Some(remembered) = self.remembered(&address, Instant::now()) {
            return remembered;
        }
        let Ok(_lookup) = self.lookups.try_acquire() else {
            tracing::debug!(?address, "Preflight lookups all taken; answering unlimited");
            return None;
        };
        let found = lookup(address.clone()).await;
        self.remember(address, found, Instant::now());
        found
    }

    fn remembered(&self, address: &MockAddress, now: Instant) -> Option<Option<Target>> {
        let remembered = self.remembered.lock().unwrap_or_else(|e| e.into_inner());
        let (at, target) = remembered.get(address)?;
        let ttl = if target.is_some() {
            FOUND_TTL
        } else {
            MISSING_TTL
        };
        (now.duration_since(*at) < ttl).then_some(*target)
    }

    fn remember(&self, address: MockAddress, target: Option<Target>, now: Instant) {
        let mut remembered = self.remembered.lock().unwrap_or_else(|e| e.into_inner());
        if remembered.len() >= MAX_REMEMBERED {
            remembered.retain(|_, (at, target)| {
                let ttl = if target.is_some() {
                    FOUND_TTL
                } else {
                    MISSING_TTL
                };
                now.duration_since(*at) < ttl
            });
            // Every entry is fresh: forget the addresses that name no mock
            // first, then everything.
            if remembered.len() >= MAX_REMEMBERED {
                remembered.retain(|_, (_, target)| target.is_some());
            }
            if remembered.len() >= MAX_REMEMBERED {
                remembered.clear();
            }
        }
        remembered.insert(address, (now, target));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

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

    /// Every `OPTIONS` is answered by the CORS layer without reaching the
    /// route, the ones that name no method included. So every one must be
    /// limited here: limiting only those with `Access-Control-Request-Method`
    /// would let a flood that leaves it off go unlimited, and none of them is
    /// counted twice, as no route sees it (#1972).
    #[tokio::test]
    async fn the_cors_layer_answers_every_options_without_its_route() {
        use tower::ServiceExt;
        use tower_http::cors::{Any, CorsLayer};

        let reached = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&reached);
        let app = axum::Router::new()
            .route(
                "/mocks/{org}/{slug}",
                axum::routing::any(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { "route" }
                }),
            )
            .layer(CorsLayer::new().allow_methods(Any).allow_headers(Any));
        let uri = format!("/mocks/{ORG}/meridian");
        for asks in [true, false] {
            let mut request = Request::builder()
                .method(Method::OPTIONS)
                .uri(&uri)
                .header("Origin", "https://a.example");
            if asks {
                request = request.header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET");
            }
            let request = request.body(axum::body::Body::empty()).unwrap();
            assert!(answered_by_cors(request.method()));
            app.clone().oneshot(request).await.unwrap();
        }
        assert_eq!(reached.load(Ordering::SeqCst), 0, "no OPTIONS reached the route");
        assert!(!answered_by_cors(&Method::GET));
    }

    fn address(slug: &str) -> MockAddress {
        MockAddress::Path(Uuid::parse_str(ORG).unwrap(), slug.to_string())
    }

    /// A lookup that counts its calls and finds what it is given
    fn counted(
        calls: &Arc<AtomicUsize>,
        found: Option<Target>,
    ) -> impl FnOnce(MockAddress) -> std::future::Ready<Option<Target>> {
        let calls = Arc::clone(calls);
        move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(found)
        }
    }

    #[tokio::test]
    async fn a_slug_that_names_no_mock_is_looked_up_once() {
        let targets = Targets::new();
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..100 {
            assert_eq!(targets.resolve(address("no-such-mock"), counted(&calls, None)).await, None);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "unknown slugs are served from the cache");
    }

    #[tokio::test]
    async fn a_mock_is_looked_up_once_and_keeps_its_limit() {
        let targets = Targets::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = Target {
            deployment_id: Uuid::new_v4(),
            rps: 2,
        };
        for _ in 0..100 {
            assert_eq!(
                targets.resolve(address("meridian"), counted(&calls, Some(mock))).await,
                Some(mock)
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn what_is_remembered_is_looked_up_again_when_it_expires() {
        let targets = Targets::new();
        let long_ago = Instant::now() - MISSING_TTL - Duration::from_secs(1);
        targets.remember(address("stale"), None, long_ago);
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = Target {
            deployment_id: Uuid::new_v4(),
            rps: 5,
        };
        assert_eq!(
            targets.resolve(address("stale"), counted(&calls, Some(mock))).await,
            Some(mock)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_remembered_addresses_are_bounded_and_mocks_are_kept_longest() {
        let targets = Targets::new();
        let now = Instant::now();
        let mock = Target {
            deployment_id: Uuid::new_v4(),
            rps: 1,
        };
        targets.remember(address("real"), Some(mock), now);
        for n in 0..MAX_REMEMBERED + 10 {
            targets.remember(address(&format!("bogus-{n}")), None, now);
        }
        assert!(targets.remembered.lock().unwrap().len() <= MAX_REMEMBERED);
        assert_eq!(targets.remembered(&address("real"), now), Some(Some(mock)));
    }

    #[tokio::test]
    async fn with_every_lookup_taken_a_preflight_is_answered_unlimited() {
        let targets = Targets::new();
        let _taken = targets.lookups.acquire_many(MAX_LOOKUPS as u32).await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = Target {
            deployment_id: Uuid::new_v4(),
            rps: 1,
        };
        assert_eq!(targets.resolve(address("busy"), counted(&calls, Some(mock))).await, None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
