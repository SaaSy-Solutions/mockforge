//! The registry's HTTP application: its routes, and the layers every request
//! passes on the way to them.
//!
//! Assembled in the library, so that a test can serve the registry exactly
//! as the binary does, the layers and their order included (#1972).

use axum::{extract::DefaultBodyLimit, response::IntoResponse, Router};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::middleware::csrf::csrf_middleware;
use crate::middleware::rate_limit::RateLimiterState;
use crate::middleware::request_id::{redacted_trace_span, request_id_middleware};
use crate::{deployment, routes, AppState};

pub fn create_app(state: AppState, rate_limiter: RateLimiterState) -> Router {
    // Configure CORS from environment variable
    // CORS_ALLOWED_ORIGINS: comma-separated list of allowed origins
    // Default: strict same-origin (no external origins allowed in production)
    let cors = match std::env::var("CORS_ALLOWED_ORIGINS") {
        Ok(origins) if !origins.is_empty() => {
            let allowed_origins: Vec<_> =
                origins.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            tracing::info!("CORS configured with {} allowed origins", allowed_origins.len());
            // allow_credentials is required for cookie-based auth from these
            // origins (browser session cookie). Paired with the CSRF
            // middleware's Origin/Referer checks on state-changing requests.
            // NOTE: allow_credentials(true) forbids `*` for methods/headers
            // (tower-http panics; the spec forbids it) — explicit lists only.
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(allowed_origins))
                .allow_methods([
                    axum::http::Method::GET,
                    axum::http::Method::POST,
                    axum::http::Method::PUT,
                    axum::http::Method::PATCH,
                    axum::http::Method::DELETE,
                    axum::http::Method::OPTIONS,
                ])
                .allow_headers([
                    axum::http::header::AUTHORIZATION,
                    axum::http::header::CONTENT_TYPE,
                    axum::http::header::ACCEPT,
                    axum::http::header::ORIGIN,
                    axum::http::HeaderName::from_static("x-request-id"),
                ])
                .allow_credentials(true)
        }
        _ => {
            // In production, default to strict same-origin: no CORS origins
            // allowed at all. Same-origin requests never consult CORS, and
            // allowing the literal `Origin: null` (sandboxed iframes,
            // cross-origin redirects) was an unnecessary grant.
            tracing::info!(
                "CORS configured with strict same-origin policy (no CORS_ALLOWED_ORIGINS set)"
            );
            CorsLayer::new().allow_methods(Any).allow_headers(Any)
        }
    };

    // Configure request body size limit from environment variable
    // MAX_REQUEST_BODY_SIZE: maximum request body size in bytes
    // Default: 10MB (10 * 1024 * 1024 = 10485760 bytes)
    let max_body_size: usize = std::env::var("MAX_REQUEST_BODY_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10 * 1024 * 1024); // 10MB default
    tracing::info!("Request body size limit: {} bytes", max_body_size);

    // Add metrics endpoint (separate router without state). Auth on this
    // endpoint is opt-in via PROMETHEUS_SCRAPE_TOKEN — warn loudly at boot
    // if it's unset on what looks like a public deployment, so the metric
    // labels (workspace IDs, error rates, traffic patterns) don't leak.
    if std::env::var("PROMETHEUS_SCRAPE_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .is_none()
    {
        tracing::warn!(
            "PROMETHEUS_SCRAPE_TOKEN is unset — /metrics is publicly readable. Set this env var \
             to require `Authorization: Bearer <token>` on scrape requests (issue #647)."
        );
    }
    let metrics_router = Router::new()
        .route("/metrics", axum::routing::get(metrics_handler))
        .route("/metrics/health", axum::routing::get(|| async { "OK" }));

    Router::new()
        .merge(routes::create_router(state.clone()))
        .merge(deployment::router::MultitenantRouter::create_router())
        .merge(metrics_router)
        .fallback(deployment::router::custom_domain_fallback)
        .layer(DefaultBodyLimit::max(max_body_size))
        .layer(cors)
        // The CORS layer answers every OPTIONS request itself, so a preflight
        // never reaches a layer inside it: its rate limits sit outside it
        // (#1972). The layer above is outside the one below, which hides the
        // limiter from it, so the limiter is handed in again here.
        .layer(axum::Extension(rate_limiter.clone()))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            deployment::preflight::limit_preflights,
        ))
        // The default span records the full URI; redact `?token=` (#1018).
        .layer(TraceLayer::new_for_http().make_span_with(redacted_trace_span::<axum::body::Body>))
        .layer(axum::middleware::from_fn(request_id_middleware))
        .layer(axum::middleware::from_fn(csrf_middleware))
        .layer(axum::Extension(rate_limiter))
        .with_state(state)
}

async fn metrics_handler(headers: axum::http::HeaderMap) -> impl IntoResponse {
    use mockforge_observability::get_global_registry;
    use prometheus::{Encoder, TextEncoder};

    // Optional bearer-token gate (#647). When PROMETHEUS_SCRAPE_TOKEN is set,
    // /metrics requires `Authorization: Bearer <token>` matching it. When the
    // env var is unset or empty, the endpoint stays open — keeps local dev
    // and OSS deployments working unchanged. Production should always set
    // the token because the metric labels leak workspace IDs, per-endpoint
    // request rates, and error patterns.
    if let Ok(required) = std::env::var("PROMETHEUS_SCRAPE_TOKEN") {
        if !required.is_empty() {
            let supplied = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "));
            if supplied != Some(required.as_str()) {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    "metrics endpoint requires Authorization: Bearer <PROMETHEUS_SCRAPE_TOKEN>",
                )
                    .into_response();
            }
        }
    }

    let encoder = TextEncoder::new();
    let metric_families = get_global_registry().registry().gather();

    let mut buffer = Vec::new();
    if let Err(e) = encoder.encode(&metric_families, &mut buffer) {
        tracing::error!("Failed to encode metrics: {}", e);
        return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Failed to encode metrics")
            .into_response();
    }

    let body = match String::from_utf8(buffer) {
        Ok(body) => body,
        Err(e) => {
            tracing::error!("Failed to convert metrics to UTF-8: {}", e);
            return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "Failed to convert metrics")
                .into_response();
        }
    };

    (
        axum::http::StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}
