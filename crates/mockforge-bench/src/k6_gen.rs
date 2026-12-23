//! k6 script generation for load testing real endpoints

use crate::dynamic_params::{DynamicParamProcessor, DynamicPlaceholder};
use crate::error::{BenchError, Result};
use crate::request_gen::RequestTemplate;
use crate::scenarios::LoadScenario;
use handlebars::Handlebars;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Typed template data for `k6_script.hbs`.
///
/// Every field referenced by `{{variable}}` or `{{#if flag}}` in the template
/// is a required field here, so the compiler prevents the Issue-#79 class of
/// bugs (template rendered with missing data).
#[derive(Debug, Clone, Serialize)]
pub struct K6ScriptTemplateData {
    pub base_url: String,
    pub stages: Vec<K6StageData>,
    pub operations: Vec<K6OperationData>,
    pub threshold_percentile: String,
    pub threshold_ms: u64,
    pub max_error_rate: f64,
    /// Round 62 (#79) — when true, emit the `abortOnFail` memory safety valve
    /// on `http_req_failed`. `--no-abort-on-error` sets this false so a stress
    /// run against a high-rejection WAF/proxy executes its full duration.
    pub abort_on_error: bool,
    /// Round 62 (#79) — failure-rate threshold (0.0-1.0) for the abort valve
    /// above. Default 0.95 (preserves round 60). Only rendered when
    /// `abort_on_error` is true.
    pub abort_on_error_rate: f64,
    pub scenario_name: String,
    pub skip_tls_verify: bool,
    pub has_dynamic_values: bool,
    pub dynamic_imports: Vec<String>,
    pub dynamic_globals: Vec<String>,
    pub security_testing_enabled: bool,
    pub has_custom_headers: bool,
    /// When true, emit `Transfer-Encoding: chunked` on every request that has a
    /// body. NOTE: k6 runs on Go's `net/http`, which decides chunking based on
    /// the body type — a string body has a known length and Go will normally
    /// send `Content-Length`. Setting this header explicitly is the closest
    /// k6-script-level approximation; for true raw chunked traffic, prefer
    /// `curl --data-binary @file -H "Transfer-Encoding: chunked"` or a custom
    /// hyper/reqwest harness.
    pub chunked_request_bodies: bool,
    /// k6 `rate` for `constant-arrival-rate`. `Some` when `--rps` or
    /// `--iterations-per-sec` was passed; `None` keeps `ramping-vus`.
    /// Issue #79, #1948, #1986.
    pub arrival_rate: Option<u32>,
    /// k6 `timeUnit` in seconds for `arrival_rate`. With `--rps R` it is the
    /// number of requests one iteration sends, so `rate: R` per that many
    /// seconds is exactly R requests per second (#1948). With
    /// `--iterations-per-sec N` it is 1: N iterations per second (#1986).
    pub arrival_time_unit_secs: u64,
    /// Comment line explaining the rate, rendered above `rate:`.
    pub arrival_rate_note: String,
    /// When true, the generated script sets `noConnectionReuse: true` on every
    /// request so each one opens a fresh TCP/TLS connection. Used to drive
    /// connections-per-second load. Issue #79.
    pub no_keep_alive: bool,
    /// Total test duration in seconds. Used by the `constant-arrival-rate`
    /// executor (when `arrival_rate` is set) which needs a single duration
    /// rather than a list of stages. Issue #79 — Srikanth's round-5 reply:
    /// `--rps` was previously deriving duration from the last stage of the
    /// chosen scenario; under `ramp-up` (the default) the last stage has
    /// `target: 0`, which gave `preAllocatedVUs: 0` and 0 requests.
    pub duration_secs: u64,
    /// Max VUs to pre-allocate for the `constant-arrival-rate` executor.
    /// Issue #79 (round 5).
    pub max_vus: u32,
    /// Starting VU count for the `ramping-vus` executor. For
    /// `--scenario constant` this is set to `max_vus` so the test runs at
    /// full concurrency immediately. For ramping scenarios it's 0 so the
    /// stages drive the ramp.
    ///
    /// Issue #79 round 6 follow-up: Srikanth reported that `--vus 5 -d 600s`
    /// took until the ~6-minute mark to reach 5 VUs because `startVUs: 0` +
    /// a single `{duration: '600s', target: 5}` stage made `ramping-vus`
    /// linearly ramp from 0 → 5 across the whole window. Setting startVUs
    /// to the target for `Constant` collapses that ramp.
    pub start_vus: u32,
    /// Issue #79 round 22.3 — fake source IPs to rotate across the
    /// forwarded-IP headers. Pre-round-22.3, `--geo-source-ip` only
    /// applied to the self-test driver; the k6 bench path silently
    /// ignored it. When non-empty, the rendered script picks a
    /// rotating IP per iteration and adds it to every header in
    /// `geo_source_headers` on every request. Empty = no header
    /// injection (preserves prior behaviour).
    pub geo_source_ips: Vec<String>,
    /// Headers to populate with the rotating geo source IP. Default
    /// (when CLI doesn't override) is `X-Forwarded-For`,
    /// `True-Client-IP`, `CF-Connecting-IP`. Empty means no headers
    /// even if `geo_source_ips` is non-empty.
    pub geo_source_headers: Vec<String>,
    /// True iff both `geo_source_ips` and `geo_source_headers` are
    /// non-empty. Pre-computed so the template can use a single
    /// `{{#if has_geo_source}}` guard instead of duplicating the
    /// emptiness check on both lists.
    pub has_geo_source: bool,
    /// JSON-array string of `geo_source_ips` ready for embedding in
    /// the rendered k6 script via `{{{geo_source_ips_json}}}`.
    /// Pre-serialised so Handlebars doesn't have to walk the Vec at
    /// render time.
    pub geo_source_ips_json: String,
    /// JSON-array string of `geo_source_headers` ready for embedding.
    pub geo_source_headers_json: String,
    /// Round 63 (#79): when true, the rendered script documents
    /// `GODEBUG=http2client=0`. HTTP/2 forbids `Connection`; WAF hop-by-hop
    /// cases need HTTP/1.1. mockforge bench also sets the env when it
    /// invokes k6. Must be present on every render path (#79).
    pub force_http1: bool,
    /// Round 65 (#79): when true, emit a Trend+Rate pair per operation.
    /// Huge OAS / long longevity runs leave this false so k6 RSS stays
    /// bounded (Srikanth's 1750-op / 24h SIGKILL). Must be present on every
    /// render path (#79).
    pub per_op_metrics: bool,
}

/// Typed template data for `k6_crud_flow.hbs`.
#[derive(Debug, Clone, Serialize)]
pub struct K6CrudFlowTemplateData {
    pub base_url: String,
    pub flows: Vec<Value>,
    pub extract_fields: Vec<String>,
    pub duration_secs: u64,
    pub max_vus: u32,
    /// k6 `rate` when `--rps` / `--iterations-per-sec` is set (#1986).
    pub arrival_rate: Option<u32>,
    /// k6 `timeUnit` in seconds for `arrival_rate`.
    pub arrival_time_unit_secs: u64,
    /// Comment explaining the rate.
    pub arrival_rate_note: String,
    pub auth_header: Option<String>,
    pub custom_headers: HashMap<String, String>,
    pub skip_tls_verify: bool,
    pub stages: Vec<K6StageData>,
    pub threshold_percentile: String,
    pub threshold_ms: u64,
    pub max_error_rate: f64,
    /// Raw JSON string for embedding in k6 script (rendered unescaped via `{{{headers}}}`)
    pub headers: String,
    pub dynamic_imports: Vec<String>,
    pub dynamic_globals: Vec<String>,
    pub extracted_values_output_path: String,
    pub error_injection_enabled: bool,
    pub error_rate: f64,
    pub error_types: Vec<String>,
    pub security_testing_enabled: bool,
    pub has_custom_headers: bool,
}

/// A k6 load stage for template rendering.
#[derive(Debug, Clone, Serialize)]
pub struct K6StageData {
    pub duration: String,
    pub target: u32,
}

/// Per-operation data for the `k6_script.hbs` template.
#[derive(Debug, Clone, Serialize)]
pub struct K6OperationData {
    pub index: usize,
    pub name: String,
    pub metric_name: String,
    pub display_name: String,
    pub method: String,
    pub path: Value,
    pub path_is_dynamic: bool,
    pub headers: Value,
    pub body: Option<Value>,
    pub body_is_dynamic: bool,
    pub has_body: bool,
    pub is_get_or_head: bool,
    /// Upper-case method for `http.request(method, ...)`.
    pub method_upper: String,
    /// Body goes through `http.request(...)` because k6's `http.get` and
    /// `http.head` take `(url, params)` and have no body slot (#1766).
    pub body_via_request: bool,
    /// The body is a raw (non-JSON) string to send as written, not a JSON
    /// value to `JSON.stringify` (verbatim mode, #1766).
    pub body_is_string: bool,
}

/// Configuration for k6 script generation
pub struct K6Config {
    pub target_url: String,
    /// API base path prefix (e.g., "/api" or "/v2")
    /// Prepended to all API endpoint paths
    pub base_path: Option<String>,
    pub scenario: LoadScenario,
    pub duration_secs: u64,
    pub max_vus: u32,
    pub threshold_percentile: String,
    pub threshold_ms: u64,
    pub max_error_rate: f64,
    pub auth_header: Option<String>,
    pub custom_headers: HashMap<String, String>,
    pub skip_tls_verify: bool,
    pub security_testing_enabled: bool,
    /// Emit `Transfer-Encoding: chunked` on every request body. See
    /// `K6ScriptTemplateData::chunked_request_bodies` for caveats.
    pub chunked_request_bodies: bool,
    /// Rate for the `constant-arrival-rate` executor (`--rps` or
    /// `--iterations-per-sec`). `None` falls back to the legacy ramping-vus
    /// executor.
    pub arrival_rate: Option<ArrivalRate>,
    /// When true, set `noConnectionReuse: true` on every request so each one
    /// opens a fresh TCP/TLS connection (drives high CPS).
    pub no_keep_alive: bool,
    /// Round 22.3 — fake source IPs to advertise via forwarded-IP
    /// headers in the rendered k6 script. Empty = no header
    /// injection (preserves pre-22.3 behaviour).
    pub geo_source_ips: Vec<String>,
    /// Which forwarded-IP header(s) to populate when
    /// `geo_source_ips` is non-empty. Empty = no headers even if
    /// `geo_source_ips` is non-empty.
    pub geo_source_headers: Vec<String>,
}

/// Op-count at/above which per-op Trend/Rate metrics auto-disable unless
/// `--per-op-metrics` forces them on. Srikanth #79 longevity: 1750 ops × 2
/// metrics × 10 parallel k6 OOMed an 8–14GB client after ~5h.
pub const PER_OP_METRICS_AUTO_OPS_THRESHOLD: usize = 500;

/// Duration (seconds) at/above which per-op metrics auto-disable. Longevity
/// runs grow k6 RSS from metric samples even with modest op counts.
pub const PER_OP_METRICS_AUTO_DURATION_SECS: u64 = 3600;

/// Default `--max-concurrency` when unset and the spec is not huge.
pub const MAX_CONCURRENCY_DEFAULT: usize = 10;

/// Default `--max-concurrency` when unset and `op_count` is huge. Caps how
/// many heavyweight k6 processes share one box.
pub const MAX_CONCURRENCY_HUGE_SPEC: usize = 3;

/// Op-count at/above which the huge-spec concurrency default applies.
pub const HUGE_SPEC_OPS_THRESHOLD: usize = 500;

/// k6 iterations per second for a requested request rate (#1948). Rounded up
/// for VU sizing; the script itself holds the exact rate via `timeUnit`.
pub fn iterations_per_second(requests_per_second: u32, operations_per_iteration: usize) -> u32 {
    let operations = operations_per_iteration.max(1) as u64;
    (u64::from(requests_per_second).div_ceil(operations).max(1)).min(u64::from(u32::MAX)) as u32
}

/// Open-model rate for k6's `constant-arrival-rate` executor: `--rps` /
/// `--requests-per-sec` (HTTP requests per second, #1948) or
/// `--iterations-per-sec` / `--ips` (iterations per second, #1986). One
/// iteration sends every request of the script once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrivalRate {
    /// HTTP requests per second across the run.
    RequestsPerSecond(u32),
    /// k6 iterations per second.
    IterationsPerSecond(u32),
}

impl ArrivalRate {
    /// Resolve the two CLI flags. Clap already refuses both together; a
    /// library caller that sets both gets an error rather than a silent pick.
    /// `0` means "not set", as `--rps 0` always has (the script keeps the
    /// `ramping-vus` executor).
    pub fn from_flags(
        requests_per_second: Option<u32>,
        iterations_per_second: Option<u32>,
    ) -> std::result::Result<Option<Self>, String> {
        match (requests_per_second, iterations_per_second) {
            (Some(_), Some(_)) => Err(
                "--rps/--requests-per-sec and --iterations-per-sec/--ips are mutually exclusive"
                    .to_string(),
            ),
            (Some(r), None) if r > 0 => Ok(Some(Self::RequestsPerSecond(r))),
            (None, Some(i)) if i > 0 => Ok(Some(Self::IterationsPerSecond(i))),
            _ => Ok(None),
        }
    }

    /// The flag the user passed, for messages.
    pub fn flag(self) -> &'static str {
        match self {
            Self::RequestsPerSecond(_) => "--rps",
            Self::IterationsPerSecond(_) => "--iterations-per-sec",
        }
    }

    /// The number the user passed.
    pub fn value(self) -> u32 {
        match self {
            Self::RequestsPerSecond(n) | Self::IterationsPerSecond(n) => n,
        }
    }

    /// k6 `rate` and `timeUnit` (in seconds) for an iteration that sends
    /// `requests_per_iteration` requests. A request rate keeps `rate: R` and
    /// stretches `timeUnit` to the request count, which holds R requests/s
    /// exactly (#1948); an iteration rate is `rate: N` per `1s` (#1986).
    pub fn k6_rate(self, requests_per_iteration: u64) -> (u32, u64) {
        match self {
            Self::RequestsPerSecond(r) => (r, requests_per_iteration.max(1)),
            Self::IterationsPerSecond(i) => (i, 1),
        }
    }

    /// Iterations per second, rounded up with a minimum of 1 (VU sizing).
    pub fn iterations_per_second(self, requests_per_iteration: u64) -> u32 {
        match self {
            Self::RequestsPerSecond(r) => iterations_per_second(
                r,
                usize::try_from(requests_per_iteration).unwrap_or(usize::MAX),
            ),
            Self::IterationsPerSecond(i) => i.max(1),
        }
    }

    /// Exact iterations per second, for the pre-flight summary.
    pub fn exact_iterations_per_second(self, requests_per_iteration: u64) -> f64 {
        match self {
            Self::RequestsPerSecond(r) => f64::from(r) / requests_per_iteration.max(1) as f64,
            Self::IterationsPerSecond(i) => f64::from(i),
        }
    }

    /// HTTP requests per second the rate drives (saturating).
    pub fn requests_per_second(self, requests_per_iteration: u64) -> u64 {
        match self {
            Self::RequestsPerSecond(r) => u64::from(r),
            Self::IterationsPerSecond(i) => {
                u64::from(i).saturating_mul(requests_per_iteration.max(1))
            }
        }
    }

    /// Pre-flight line with both rates, whichever flag was given (#1986).
    pub fn summary(self, requests_per_iteration: u64) -> String {
        let ops = requests_per_iteration.max(1);
        match self {
            Self::RequestsPerSecond(r) => format!(
                "Requested rate: --rps {r} requests/s over {ops} ops/iteration = {:.2} iterations/s",
                self.exact_iterations_per_second(ops)
            ),
            Self::IterationsPerSecond(i) => format!(
                "Requested rate: --iterations-per-sec {i} iterations/s × {ops} ops/iteration = {} requests/s",
                self.requests_per_second(ops)
            ),
        }
    }
}

/// One-line JavaScript comment body explaining a rendered arrival rate.
pub fn arrival_rate_note(rate: ArrivalRate, requests_per_iteration: u64) -> String {
    let ops = requests_per_iteration.max(1);
    match rate {
        ArrivalRate::RequestsPerSecond(r) => format!(
            "--rps {r}: one iteration sends {ops} requests, so {r} iterations per {ops}s is exactly {r} requests/sec (#1948)."
        ),
        ArrivalRate::IterationsPerSecond(i) => format!(
            "--iterations-per-sec {i}: {i} iterations/sec, {ops} requests each, = {} requests/sec (#1986).",
            rate.requests_per_second(ops)
        ),
    }
}

/// Resolve whether the rendered script should emit per-operation metrics.
///
/// `explicit`: `Some(true)` / `Some(false)` from `--per-op-metrics` /
/// `--no-per-op-metrics`. `None` uses the auto rule. Returns `(emit, warn)`
/// where `warn` explains an auto-off decision.
pub fn resolve_per_op_metrics(
    explicit: Option<bool>,
    op_count: usize,
    duration_secs: u64,
) -> (bool, Option<String>) {
    if let Some(force) = explicit {
        return (force, None);
    }
    if op_count >= PER_OP_METRICS_AUTO_OPS_THRESHOLD {
        return (
            false,
            Some(format!(
                "Auto-disabled per-operation k6 metrics ({op_count} ops >= \
                 {PER_OP_METRICS_AUTO_OPS_THRESHOLD}). Huge metric sets grow RSS \
                 on long runs and can OOM (SIGKILL). Force on with --per-op-metrics; \
                 keep off with --no-per-op-metrics."
            )),
        );
    }
    if duration_secs >= PER_OP_METRICS_AUTO_DURATION_SECS {
        return (
            false,
            Some(format!(
                "Auto-disabled per-operation k6 metrics (duration {duration_secs}s >= \
                 {PER_OP_METRICS_AUTO_DURATION_SECS}s). Longevity runs accumulate metric \
                 samples until the OOM killer fires. Force on with --per-op-metrics."
            )),
        );
    }
    (true, None)
}

/// Resolve multi-target concurrency. `explicit` is `Some(n)` when the user
/// passed `--max-concurrency`; `None` picks 10 normally or 3 for huge specs.
pub fn resolve_max_concurrency(
    explicit: Option<usize>,
    op_count: usize,
    n_targets: usize,
) -> (usize, Option<String>) {
    let n_targets = n_targets.max(1);
    if let Some(n) = explicit {
        return (n.max(1).min(n_targets), None);
    }
    if op_count >= HUGE_SPEC_OPS_THRESHOLD {
        let conc = MAX_CONCURRENCY_HUGE_SPEC.min(n_targets);
        return (
            conc,
            Some(format!(
                "Auto-capped --max-concurrency to {conc} ({op_count} ops >= \
                 {HUGE_SPEC_OPS_THRESHOLD}). Parallel heavyweight k6 scripts share \
                 RAM; override with --max-concurrency N."
            )),
        );
    }
    (MAX_CONCURRENCY_DEFAULT.min(n_targets), None)
}

/// Generate k6 load test script
pub struct K6ScriptGenerator {
    config: K6Config,
    templates: Vec<RequestTemplate>,
    /// Round 62 (#79) — emit the `abortOnFail` valve on `http_req_failed`.
    /// Defaults to true (round-60 behaviour); `--no-abort-on-error` clears it.
    abort_on_error: bool,
    /// Round 62 (#79) — failure-rate threshold for the abort valve. Default
    /// 0.95. Tunable via `--abort-on-error-rate`.
    abort_on_error_rate: f64,
    /// Round 63 (#79) — force HTTP/1.1 even when this run's templates do
    /// not currently set `Connection` (`--wafbench-verbatim` files routinely
    /// do). Combined with auto-detect on template / custom headers.
    force_http1: bool,
    /// Round 65 (#79) — emit per-op Trend/Rate metrics. Defaults to true;
    /// callers apply [`resolve_per_op_metrics`] before setting this.
    per_op_metrics: bool,
    /// #1766 - send a string body as written instead of as a JSON string
    /// literal. Set for `--wafbench-verbatim`, where a non-JSON body is kept
    /// as a `Value::String` and must reach the wire unquoted.
    raw_string_bodies: bool,
}

impl K6ScriptGenerator {
    /// Create a new k6 script generator.
    ///
    /// The abort-on-error safety valve defaults to on at a 0.95 failure rate
    /// (round 60). Use [`with_abort_valve`](Self::with_abort_valve) to opt out
    /// or retune it.
    pub fn new(config: K6Config, templates: Vec<RequestTemplate>) -> Self {
        Self {
            config,
            templates,
            abort_on_error: true,
            abort_on_error_rate: 0.95,
            force_http1: false,
            // Default on; callers that know op count / duration should set
            // via with_per_op_metrics(resolve_per_op_metrics(...).0).
            per_op_metrics: true,
            raw_string_bodies: false,
        }
    }

    /// #1766 - send string bodies as written (verbatim mode).
    #[must_use]
    pub fn with_raw_string_bodies(mut self, raw_string_bodies: bool) -> Self {
        self.raw_string_bodies = raw_string_bodies;
        self
    }

    /// Round 63 (#79) — opt the generated script into the HTTP/1.1 comment
    /// (`GODEBUG=http2client=0`). Also auto-detected when any template or
    /// custom header is named `Connection`.
    #[must_use]
    pub fn with_force_http1(mut self, force_http1: bool) -> Self {
        self.force_http1 = force_http1;
        self
    }

    /// Round 65 (#79) — enable or disable per-operation Trend/Rate metrics
    /// in the rendered script.
    #[must_use]
    pub fn with_per_op_metrics(mut self, per_op_metrics: bool) -> Self {
        self.per_op_metrics = per_op_metrics;
        self
    }

    /// Configure the k6 abort-on-error memory safety valve (round 62 / #79).
    ///
    /// `abort_on_error = false` drops the `abortOnFail` threshold entirely so
    /// the run executes its full duration regardless of error rate — required
    /// for stress tests against a WAF/proxy that legitimately rejects most
    /// requests. `abort_on_error_rate` tunes the failure rate (0.0-1.0) above
    /// which a target aborts after the 60s grace period.
    #[must_use]
    pub fn with_abort_valve(mut self, abort_on_error: bool, abort_on_error_rate: f64) -> Self {
        self.abort_on_error = abort_on_error;
        self.abort_on_error_rate = abort_on_error_rate;
        self
    }

    /// HTTP/2 forbids `Connection`. Keep the header (it IS the WAF case)
    /// and force HTTP/1.1 instead.
    pub fn should_force_http1(&self) -> bool {
        crate::request_gen::should_force_k6_http1(
            self.force_http1,
            &self.templates,
            &self.config.custom_headers,
        )
    }

    /// Generate the k6 script
    pub fn generate(&self) -> Result<String> {
        let handlebars = Handlebars::new();

        let template = include_str!("templates/k6_script.hbs");

        let data = self.build_template_data()?;

        let value = serde_json::to_value(&data)
            .map_err(|e| BenchError::ScriptGenerationFailed(e.to_string()))?;

        handlebars
            .render_template(template, &value)
            .map_err(|e| BenchError::ScriptGenerationFailed(e.to_string()))
    }

    /// Maximum length for a k6 metric name *base* (the part before any
    /// `_latency` / `_errors` / `_step{N}_*` suffix). k6 enforces a
    /// 128-char limit on the full metric name; the longest suffix used by
    /// our templates is `_step99_errors` (15 chars), so we cap the base at
    /// 128 - 16 = 112 to be safe.
    const K6_METRIC_NAME_BASE_MAX_LEN: usize = 112;

    /// Sanitize a name into a valid k6 metric-name base, capped at
    /// `K6_METRIC_NAME_BASE_MAX_LEN` characters.
    ///
    /// k6 rejects metric names longer than 128 chars, and our templates
    /// append suffixes like `_latency`, `_errors`, `_stepN_latency` —
    /// reserve room for the longest suffix and truncate the base name
    /// when needed. Truncation appends an 8-hex-char hash of the original
    /// name so distinct long names produce distinct metric names.
    ///
    /// Examples:
    /// - "short_name" -> "short_name"
    /// - 200-char OperationId -> "<first-103-chars>_<8-hex-hash>"
    pub fn sanitize_k6_metric_name(name: &str) -> String {
        let sanitized = Self::sanitize_js_identifier(name);
        if sanitized.len() <= Self::K6_METRIC_NAME_BASE_MAX_LEN {
            return sanitized;
        }

        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        // Hash the original name (not the sanitized one) so two distinct
        // sources that sanitize to the same string still get different
        // hashes when they exceed the limit.
        name.hash(&mut hasher);
        let hash_suffix = format!("{:08x}", hasher.finish() as u32);

        // Reserve `_<8-hex>` = 9 chars at the end.
        let prefix_len = Self::K6_METRIC_NAME_BASE_MAX_LEN - 9;
        let prefix = &sanitized[..prefix_len];
        // Strip a trailing underscore on the prefix so we don't end up with `__hash`.
        let prefix = prefix.trim_end_matches('_');
        format!("{}_{}", prefix, hash_suffix)
    }

    /// Deduplicate a sanitized identifier among `used`.
    ///
    /// Two WAFBench YAML files often share titles like "normal request
    /// allowed". Those collapse to the same JS identifier, and k6 exits
    /// 107 (ScriptException: Identifier has already been declared) before
    /// sending a single request. Srikanth's 32-target verbatim run (#79
    /// (g)) hit this: 10 colliding `const` names in one script.
    fn uniquify_name(base: String, used: &mut HashSet<String>) -> String {
        if used.insert(base.clone()) {
            return base;
        }
        let mut n = 2u32;
        loop {
            let candidate = format!("{base}_{n}");
            if used.insert(candidate.clone()) {
                return candidate;
            }
            n = n.saturating_add(1);
            if n == u32::MAX {
                use std::collections::hash_map::DefaultHasher;
                use std::hash::{Hash, Hasher};
                let mut hasher = DefaultHasher::new();
                base.hash(&mut hasher);
                used.len().hash(&mut hasher);
                let fallback = format!("{base}_{:08x}", hasher.finish() as u32);
                used.insert(fallback.clone());
                return fallback;
            }
        }
    }

    /// Sanitize a name to be a valid JavaScript identifier
    ///
    /// Replaces invalid characters (dots, spaces, special chars) with underscores.
    /// Ensures the identifier starts with a letter or underscore (not a number).
    ///
    /// Examples:
    /// - "billing.subscriptions.v1" -> "billing_subscriptions_v1"
    /// - "get user" -> "get_user"
    /// - "123invalid" -> "_123invalid"
    pub fn sanitize_js_identifier(name: &str) -> String {
        let mut result = String::new();
        let mut chars = name.chars().peekable();

        // Ensure it starts with a letter or underscore (not a number)
        if let Some(&first) = chars.peek() {
            if first.is_ascii_digit() {
                result.push('_');
            }
        }

        for ch in chars {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                result.push(ch);
            } else {
                // Replace invalid characters with underscore
                // Avoid consecutive underscores
                if !result.ends_with('_') {
                    result.push('_');
                }
            }
        }

        // Remove trailing underscores
        result = result.trim_end_matches('_').to_string();

        // If empty after sanitization, use a default name
        if result.is_empty() {
            result = "operation".to_string();
        }

        result
    }

    /// Build the typed template data for rendering.
    fn build_template_data(&self) -> Result<K6ScriptTemplateData> {
        let stages = self
            .config
            .scenario
            .generate_stages(self.config.duration_secs, self.config.max_vus);

        // Get the base path (defaults to empty string if not set)
        let base_path = self.config.base_path.as_deref().unwrap_or("");

        // Track all placeholders used across all operations
        let mut all_placeholders: HashSet<DynamicPlaceholder> = HashSet::new();
        // Issue #79 (g) — colliding titles across many YAML files must not
        // emit two `const foo_latency = new Trend(...)` lines.
        let mut used_js_names: HashSet<String> = HashSet::new();
        let mut used_metric_names: HashSet<String> = HashSet::new();

        let mut operations = Vec::with_capacity(self.templates.len());
        for (idx, template) in self.templates.iter().enumerate() {
            let display_name = template.operation.display_name();
            let sanitized_name = Self::uniquify_name(
                Self::sanitize_js_identifier(&display_name),
                &mut used_js_names,
            );
            // metric_name must satisfy k6's 128-char limit AND leave room
            // for suffixes like `_latency` / `_errors` / `_stepN_*`.
            // Long deeply-nested operationIds (e.g. Microsoft Graph) exceed
            // this; sanitize_k6_metric_name truncates with a hash suffix
            // for uniqueness. (See issue #79 — Srikanth's microsoft-graph.yaml run.)
            // uniquify_name then splits short-name collisions that the hash
            // path does not see (two "normal request allowed" cases).
            let metric_name = Self::uniquify_name(
                Self::sanitize_k6_metric_name(&display_name),
                &mut used_metric_names,
            );
            // k6 uses 'del' instead of 'delete' for HTTP DELETE method
            let k6_method = match template.operation.method.to_lowercase().as_str() {
                "delete" => "del".to_string(),
                m => m.to_string(),
            };
            // GET and HEAD methods only take 2 arguments in k6: http.get(url, params)
            // Other methods take 3 arguments: http.post(url, body, params)
            let is_get_or_head = matches!(k6_method.as_str(), "get" | "head");

            // Process path for dynamic placeholders
            // Prepend base_path if configured
            let raw_path = template.generate_path();
            let full_path = join_base_path(base_path, &raw_path);
            let processed_path = DynamicParamProcessor::process_path(&full_path);
            all_placeholders.extend(processed_path.placeholders.clone());

            // Process body for dynamic placeholders
            let (body_value, body_is_dynamic) = if let Some(body) = &template.body {
                let processed_body = DynamicParamProcessor::process_json_body(body);
                all_placeholders.extend(processed_body.placeholders.clone());
                (Some(processed_body.value), processed_body.is_dynamic)
            } else {
                (None, false)
            };

            // Issue #79 (g) round 2: Werkzeug UNC uri
            // `/static/\\attacker.com\share\x` was interpolated into a JS
            // template literal. `\x` is a hex escape that needs two digits;
            // k6/goja then exits on `invalid escape: \x: len("") != 2` and
            // sends 0 requests (Srikanth's 31-YAML verbatim run on 0.3.217).
            // JSON-encode static paths *including the surrounding quotes*
            // so the template can do `BASE_URL + {{{this.path}}}` and the
            // runtime URI stays byte-identical. Dynamic paths are already
            // JS expressions (backtick template literals) — leave them.
            let path_value = if processed_path.is_dynamic {
                processed_path.value
            } else {
                serde_json::to_string(&full_path).unwrap_or_else(|_| "\"/\"".to_string())
            };

            let k6_method_name = k6_method.clone();
            let k6_method_upper = template.operation.method.to_uppercase();
            operations.push(K6OperationData {
                index: idx,
                name: sanitized_name,
                metric_name,
                display_name,
                method: k6_method,
                path: Value::String(path_value),
                path_is_dynamic: processed_path.is_dynamic,
                headers: Value::String(self.build_headers_json(template)),
                body: body_value.map(Value::String),
                body_is_dynamic,
                has_body: template.body.is_some(),
                is_get_or_head,
                method_upper: k6_method_upper,
                body_via_request: template.body.is_some()
                    && matches!(k6_method_name.as_str(), "get" | "head"),
                body_is_string: self.raw_string_bodies
                    && matches!(template.body, Some(Value::String(_))),
            });
        }

        // Get required imports and global initializations based on placeholders used
        let required_imports: Vec<String> =
            DynamicParamProcessor::get_required_imports(&all_placeholders)
                .into_iter()
                .map(String::from)
                .collect();
        let required_globals: Vec<String> =
            DynamicParamProcessor::get_required_globals(&all_placeholders)
                .into_iter()
                .map(String::from)
                .collect();
        let has_dynamic_values = !all_placeholders.is_empty();

        let requests_per_iteration = operations.len().max(1) as u64;
        let (arrival_rate, arrival_time_unit_secs, arrival_rate_note) =
            match self.config.arrival_rate {
                Some(rate) => {
                    let (k6_rate, time_unit) = rate.k6_rate(requests_per_iteration);
                    (Some(k6_rate), time_unit, arrival_rate_note(rate, requests_per_iteration))
                }
                None => (None, 1, String::new()),
            };

        Ok(K6ScriptTemplateData {
            base_url: self.config.target_url.clone(),
            stages: stages
                .iter()
                .map(|s| K6StageData {
                    duration: s.duration.clone(),
                    target: s.target,
                })
                .collect(),
            operations,
            threshold_percentile: self.config.threshold_percentile.clone(),
            threshold_ms: self.config.threshold_ms,
            max_error_rate: self.config.max_error_rate,
            abort_on_error: self.abort_on_error,
            abort_on_error_rate: self.abort_on_error_rate,
            scenario_name: format!("{:?}", self.config.scenario).to_lowercase(),
            skip_tls_verify: self.config.skip_tls_verify,
            has_dynamic_values,
            dynamic_imports: required_imports,
            dynamic_globals: required_globals,
            security_testing_enabled: self.config.security_testing_enabled,
            has_custom_headers: !self.config.custom_headers.is_empty(),
            chunked_request_bodies: self.config.chunked_request_bodies,
            arrival_rate,
            arrival_time_unit_secs,
            arrival_rate_note,
            no_keep_alive: self.config.no_keep_alive,
            duration_secs: self.config.duration_secs,
            max_vus: self.config.max_vus,
            // For Constant we want the test at full VU count from t=0; for the
            // ramping scenarios (RampUp / Spike / Stress / Soak) k6 needs to
            // start from 0 and let the stages drive the curve.
            start_vus: match self.config.scenario {
                LoadScenario::Constant => self.config.max_vus,
                _ => 0,
            },
            // Round 22.3 — forward the rotating-geo-IP config from
            // K6Config into template data. `has_geo_source` is the
            // and-gate the template uses to skip the header
            // assignment entirely when either list is empty. The
            // `_json` siblings pre-serialise for `{{{ }}}` triple-
            // brace embedding (raw, no escape) so the script can
            // declare `const GEO_SOURCE_IPS = [...]` directly.
            geo_source_ips: self.config.geo_source_ips.clone(),
            geo_source_headers: self.config.geo_source_headers.clone(),
            has_geo_source: !self.config.geo_source_ips.is_empty()
                && !self.config.geo_source_headers.is_empty(),
            geo_source_ips_json: serde_json::to_string(&self.config.geo_source_ips)
                .unwrap_or_else(|_| "[]".to_string()),
            geo_source_headers_json: serde_json::to_string(&self.config.geo_source_headers)
                .unwrap_or_else(|_| "[]".to_string()),
            force_http1: self.should_force_http1(),
            per_op_metrics: self.per_op_metrics,
        })
    }

    /// Build headers for a request template as a JSON string for k6 script
    fn build_headers_json(&self, template: &RequestTemplate) -> String {
        let mut headers = template.get_headers();

        // Add auth header if provided
        if let Some(auth) = &self.config.auth_header {
            headers.insert("Authorization".to_string(), auth.clone());
        }

        // Add custom headers
        for (key, value) in &self.config.custom_headers {
            headers.insert(key.clone(), value.clone());
        }

        // Force chunked transfer encoding when requested. Only meaningful for
        // requests with bodies (POST/PUT/PATCH); k6/Go may still send
        // Content-Length in some cases — see the doc on
        // `K6ScriptTemplateData::chunked_request_bodies`.
        if self.config.chunked_request_bodies && template.body.is_some() {
            headers.insert("Transfer-Encoding".to_string(), "chunked".to_string());
        }

        // Convert to JSON string for embedding in k6 script
        serde_json::to_string(&headers).unwrap_or_else(|_| "{}".to_string())
    }

    /// Validate the generated k6 script for common issues
    ///
    /// Checks for:
    /// - Invalid metric names (contains dots or special characters)
    /// - Invalid JavaScript variable names
    /// - Missing required k6 imports
    ///
    /// Returns a list of validation errors, empty if all checks pass.
    pub fn validate_script(script: &str) -> Vec<String> {
        let mut errors = Vec::new();

        // Check for required k6 imports
        if !script.contains("import http from 'k6/http'") {
            errors.push("Missing required import: 'k6/http'".to_string());
        }
        if !script.contains("import { check") && !script.contains("import {check") {
            errors.push("Missing required import: 'check' from 'k6'".to_string());
        }
        if !script.contains("import { Rate, Trend") && !script.contains("import {Rate, Trend") {
            errors.push("Missing required import: 'Rate, Trend' from 'k6/metrics'".to_string());
        }

        // Check for invalid metric names in Trend/Rate constructors
        // k6 metric names must only contain ASCII letters, numbers, or underscores
        // and start with a letter or underscore
        let lines: Vec<&str> = script.lines().collect();
        let mut seen_metric_consts: HashSet<String> = HashSet::new();
        for (line_num, line) in lines.iter().enumerate() {
            let trimmed = line.trim();

            // Check for Trend/Rate constructors with invalid metric names
            if trimmed.contains("new Trend(") || trimmed.contains("new Rate(") {
                // Duplicate `const foo_latency = new Trend(...)` is a parse
                // error in k6 (exit 107). Catch it here so generate() fails
                // in-process instead of after a 32-target spawn.
                if let Some(name) = trimmed
                    .strip_prefix("const ")
                    .and_then(|rest| rest.split('=').next())
                    .map(str::trim)
                    .filter(|n| {
                        !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    })
                {
                    if !seen_metric_consts.insert(name.to_string()) {
                        errors.push(format!(
                            "Line {}: duplicate const '{name}'. k6 exits 107 (ScriptException) when two traffic cases sanitize to the same identifier.",
                            line_num + 1
                        ));
                    }
                }
                // Extract the metric name from the string literal
                // Pattern: new Trend('metric_name') or new Rate("metric_name")
                if let Some(start) = trimmed.find('\'') {
                    if let Some(end) = trimmed[start + 1..].find('\'') {
                        let metric_name = &trimmed[start + 1..start + 1 + end];
                        if !Self::is_valid_k6_metric_name(metric_name) {
                            errors.push(format!(
                                "Line {}: Invalid k6 metric name '{}'. Metric names must only contain ASCII letters, numbers, or underscores and start with a letter or underscore.",
                                line_num + 1,
                                metric_name
                            ));
                        }
                    }
                } else if let Some(start) = trimmed.find('"') {
                    if let Some(end) = trimmed[start + 1..].find('"') {
                        let metric_name = &trimmed[start + 1..start + 1 + end];
                        if !Self::is_valid_k6_metric_name(metric_name) {
                            errors.push(format!(
                                "Line {}: Invalid k6 metric name '{}'. Metric names must only contain ASCII letters, numbers, or underscores and start with a letter or underscore.",
                                line_num + 1,
                                metric_name
                            ));
                        }
                    }
                }
            }

            // Issue #79 (g): k6/goja rejects `\x` without two hex digits
            // (`invalid escape: \x: len("") != 2`). Catch it here so a
            // WAF URI with a trailing `\x` fails in-process instead of
            // after a 32-target spawn with 0 requests. Skip `//` comments:
            // they are not string literals, and a generated comment that
            // mentions the escape must not trip this check.
            if !trimmed.starts_with("//") {
                if let Some(col) = Self::invalid_js_hex_escape_column(trimmed) {
                    errors.push(format!(
                        "Line {}:{}: invalid JS hex escape \\x (k6 requires two hex digits). Static paths must be JSON-encoded, not dumped into a template literal.",
                        line_num + 1,
                        col + 1
                    ));
                }
            }

            // Check for invalid JavaScript variable names (containing dots)
            if trimmed.starts_with("const ") || trimmed.starts_with("let ") {
                if let Some(equals_pos) = trimmed.find('=') {
                    let var_decl = &trimmed[..equals_pos];
                    // Check if variable name contains a dot (invalid identifier)
                    // But exclude string literals
                    if var_decl.contains('.')
                        && !var_decl.contains("'")
                        && !var_decl.contains("\"")
                        && !var_decl.trim().starts_with("//")
                    {
                        errors.push(format!(
                            "Line {}: Invalid JavaScript variable name with dot: {}. Variable names cannot contain dots.",
                            line_num + 1,
                            var_decl.trim()
                        ));
                    }
                }
            }
        }

        errors
    }

    /// Column of an unescaped `\x` that is not followed by two hex digits.
    ///
    /// k6 (goja) treats `\x` as a 2-digit hex escape in string and template
    /// literals. A WAF URI like `/static/\\attacker.com\share\x` dumped raw
    /// into `` `${BASE_URL}...` `` trips `invalid escape: \x: len("") != 2`.
    /// A doubled backslash (`\\x`) is a real backslash plus `x` and is fine.
    fn invalid_js_hex_escape_column(line: &str) -> Option<usize> {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            if bytes[i] == b'\\' && bytes[i + 1] == b'x' {
                let mut preceding = 0usize;
                let mut j = i;
                while j > 0 && bytes[j - 1] == b'\\' {
                    preceding += 1;
                    j -= 1;
                }
                // The `\` at i is a real escape iff it is not itself escaped
                // (even number of backslashes in front of it).
                if preceding.is_multiple_of(2) {
                    let hex_ok = i + 3 < bytes.len()
                        && bytes[i + 2].is_ascii_hexdigit()
                        && bytes[i + 3].is_ascii_hexdigit();
                    if !hex_ok {
                        return Some(i);
                    }
                }
            }
            i += 1;
        }
        None
    }

    /// Check if a string is a valid k6 metric name
    ///
    /// k6 metric names must:
    /// - Only contain ASCII letters, numbers, or underscores
    /// - Start with a letter or underscore (not a number)
    /// - Be at most 128 characters
    fn is_valid_k6_metric_name(name: &str) -> bool {
        if name.is_empty() || name.len() > 128 {
            return false;
        }

        let mut chars = name.chars();

        // First character must be a letter or underscore
        if let Some(first) = chars.next() {
            if !first.is_ascii_alphabetic() && first != '_' {
                return false;
            }
        }

        // Remaining characters must be alphanumeric or underscore
        for ch in chars {
            if !ch.is_ascii_alphanumeric() && ch != '_' {
                return false;
            }
        }

        true
    }
}

/// Join `--base-path` onto a request path without producing `//`.
///
/// `--base-path /` means root, not a prefix named `/`. Concatenating it
/// with a traffic-file URI that already starts with `/` sent
/// `//oauth/authorize` on Srikanth's --targets-file + verbatim command (#79).
fn join_base_path(base_path: &str, raw_path: &str) -> String {
    let joined = join_base_path_raw(base_path, raw_path);
    // Always a path: a joined value without a leading '/' (e.g. a base path
    // of "@host:port") would become part of the URL authority once appended
    // to the target URL.
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

fn join_base_path_raw(base_path: &str, raw_path: &str) -> String {
    match base_path {
        "" | "/" => raw_path.to_string(),
        bp => {
            let bp = bp.trim_end_matches('/');
            if raw_path.starts_with('/') {
                format!("{}{}", bp, raw_path)
            } else {
                format!("{}/{}", bp, raw_path)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_base_path_does_not_double_slash() {
        assert_eq!(
            join_base_path(
                "/",
                "/oauth/authorize?redirect_uri=https%3A%2F%2Fevil.example%2Flanding"
            ),
            "/oauth/authorize?redirect_uri=https%3A%2F%2Fevil.example%2Flanding"
        );
        assert_eq!(join_base_path("", "/pets"), "/pets");
        assert_eq!(join_base_path("/v1", "/pets"), "/v1/pets");
        assert_eq!(join_base_path("/v1/", "pets"), "/v1/pets");
        assert_eq!(join_base_path("@localhost:6565", "/pets"), "/@localhost:6565/pets");
        assert_eq!(join_base_path("", "pets"), "/pets");
    }

    #[test]
    fn test_k6_config_creation() {
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::RampUp,
            duration_secs: 60,
            max_vus: 10,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        assert_eq!(config.duration_secs, 60);
        assert_eq!(config.max_vus, 10);
    }

    #[test]
    fn test_script_generator_creation() {
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let templates = vec![];
        let generator = K6ScriptGenerator::new(config, templates);

        assert_eq!(generator.templates.len(), 0);
    }

    #[test]
    fn colliding_operation_titles_get_unique_const_names() {
        // #79 (g): two YAML cases titled "normal request allowed" used to
        // emit `const normal_request_allowed_latency` twice. k6 then exited
        // 107 on every target with 0 requests.
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        fn tmpl(id: &str, path: &str) -> RequestTemplate {
            RequestTemplate {
                operation: ApiOperation {
                    method: "get".to_string(),
                    path: path.to_string(),
                    operation: Operation::default(),
                    operation_id: Some(id.to_string()),
                },
                path_params: HashMap::new(),
                query_params: HashMap::new(),
                headers: HashMap::new(),
                body: None,
            }
        }

        let config = K6Config {
            target_url: "https://example.test".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 5,
            max_vus: 1,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let generator = K6ScriptGenerator::new(
            config,
            vec![
                tmpl("normal request allowed", "/a"),
                tmpl("normal request allowed", "/b"),
            ],
        );
        let script = generator.generate().expect("script generates");
        let latency = script
            .lines()
            .filter(|l| l.contains("new Trend(") && l.contains("normal_request_allowed"))
            .collect::<Vec<_>>();
        assert_eq!(latency.len(), 2, "expected two Trend consts, got {latency:#?}");
        assert!(
            script.contains("const normal_request_allowed_latency = new Trend"),
            "first collision keeps the base name"
        );
        assert!(
            script.contains("const normal_request_allowed_2_latency = new Trend")
                || script.contains("const normal_request_allowed_latency_2 = new Trend"),
            "second collision must be renamed, script snippet:\n{}",
            latency.join("\n")
        );
        let errors = K6ScriptGenerator::validate_script(&script);
        assert!(errors.is_empty(), "validate_script: {errors:#?}");
    }

    #[test]
    fn werkzeug_unc_backslash_x_is_json_encoded_not_template_literal() {
        // #79 (g) round 2: werkzeug_cve-2026-48818.yaml uri
        // `/static/\\attacker.com\share\x` dumped into a template literal
        // made k6/goja exit on `invalid escape: \x: len("") != 2`.
        // Static paths are now JSON strings concatenated onto BASE_URL.
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let path = "/static/\\\\attacker.com\\share\\x";
        let template = RequestTemplate {
            operation: ApiOperation {
                method: "get".to_string(),
                path: path.to_string(),
                operation: Operation::default(),
                operation_id: Some("literal UNC double-backslash path blocked".to_string()),
            },
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let config = K6Config {
            target_url: "https://example.test".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 5,
            max_vus: 1,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let script = K6ScriptGenerator::new(config, vec![template])
            .generate()
            .expect("script generates");
        let encoded = serde_json::to_string(path).expect("path JSON");
        assert!(
            script.contains(&format!("BASE_URL + {encoded}")),
            "expected BASE_URL + {encoded} in script:\n{script}"
        );
        assert!(
            !script.contains("${BASE_URL}/static/"),
            "must not dump the raw path into a template literal:\n{script}"
        );
        let errors = K6ScriptGenerator::validate_script(&script);
        assert!(errors.is_empty(), "validate_script: {errors:#?}\n{script}");
    }

    #[test]
    fn validate_script_flags_bare_hex_escape_in_template_literal() {
        // The 0.3.217 smoking gun, reduced: a template literal with a
        // trailing `\x` must fail validation before k6 is spawned.
        let bad = r#"
import http from 'k6/http';
import { check, sleep } from 'k6';
import { Rate, Trend } from 'k6/metrics';
const t_latency = new Trend('t_latency');
export default function() {
    const res = http.get(`${BASE_URL}/static/\\attacker.com\share\x`);
}
"#;
        let errors = K6ScriptGenerator::validate_script(bad);
        assert!(
            errors.iter().any(|e| e.contains("invalid JS hex escape")),
            "expected hex-escape error, got {errors:#?}"
        );
        assert!(K6ScriptGenerator::invalid_js_hex_escape_column(
            r#"http.get(`${BASE_URL}/static/\\attacker.com\share\x`)"#
        )
        .is_some());
        assert!(K6ScriptGenerator::invalid_js_hex_escape_column(
            r#"BASE_URL + "/static/\\\\attacker.com\\share\\x""#
        )
        .is_none());
    }

    #[test]
    fn test_sanitize_js_identifier() {
        // Test case from issue #79: names with dots
        assert_eq!(
            K6ScriptGenerator::sanitize_js_identifier("billing.subscriptions.v1"),
            "billing_subscriptions_v1"
        );

        // Test other invalid characters
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("get user"), "get_user");

        // Test names starting with numbers
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("123invalid"), "_123invalid");

        // Test already valid identifiers
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("getUsers"), "getUsers");

        // Test with multiple consecutive invalid chars
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("test...name"), "test_name");

        // Test empty string (should return default)
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier(""), "operation");

        // Test with special characters
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("test@name#value"), "test_name_value");

        // Test CRUD flow names with dots (issue #79 follow-up)
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("plans.list"), "plans_list");
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("plans.create"), "plans_create");
        assert_eq!(
            K6ScriptGenerator::sanitize_js_identifier("plans.update-pricing-schemes"),
            "plans_update_pricing_schemes"
        );
        assert_eq!(K6ScriptGenerator::sanitize_js_identifier("users CRUD"), "users_CRUD");
    }

    #[test]
    fn test_sanitize_k6_metric_name_short_passthrough() {
        // Names within the limit should pass through unchanged.
        let short = "billing_subscriptions_list";
        let out = K6ScriptGenerator::sanitize_k6_metric_name(short);
        assert_eq!(out, short);
        assert!(K6ScriptGenerator::is_valid_k6_metric_name(&format!("{out}_latency")));
    }

    #[test]
    fn test_sanitize_k6_metric_name_truncates_long_microsoft_graph_id() {
        // Real example from issue #79 (Srikanth's microsoft-graph.yaml run):
        // operationId nested deep enough that the sanitized name + `_latency`
        // exceeds k6's 128-char limit and gets rejected by validate_script.
        let long = "drives.drive.items.driveItem.workbook.worksheets.workbookWorksheet.\
                    charts.workbookChart.axes.categoryAxis.format.line.clear";
        let metric = K6ScriptGenerator::sanitize_k6_metric_name(long);

        // Base must fit within MAX_LEN, leaving room for `_latency` / `_errors`.
        assert!(
            metric.len() <= K6ScriptGenerator::K6_METRIC_NAME_BASE_MAX_LEN,
            "metric base len {} exceeded cap {}",
            metric.len(),
            K6ScriptGenerator::K6_METRIC_NAME_BASE_MAX_LEN
        );

        // Both the bare metric and the suffixed forms must pass k6's validator.
        assert!(K6ScriptGenerator::is_valid_k6_metric_name(&metric));
        assert!(K6ScriptGenerator::is_valid_k6_metric_name(&format!("{metric}_latency")));
        assert!(K6ScriptGenerator::is_valid_k6_metric_name(&format!("{metric}_errors")));
        // Worst-case suffix used by `k6_crud_flow.hbs`.
        assert!(K6ScriptGenerator::is_valid_k6_metric_name(&format!("{metric}_step99_latency")));
    }

    #[test]
    fn test_sanitize_k6_metric_name_distinct_long_names_get_distinct_metrics() {
        // Two long names that share a long common prefix must NOT collide
        // after truncation — the trailing hash makes them distinct.
        let prefix = "a".repeat(150);
        let a = format!("{prefix}.foo");
        let b = format!("{prefix}.bar");
        let ma = K6ScriptGenerator::sanitize_k6_metric_name(&a);
        let mb = K6ScriptGenerator::sanitize_k6_metric_name(&b);
        assert_ne!(ma, mb, "distinct long names produced the same metric name");
    }

    #[test]
    fn test_sanitize_k6_metric_name_truncated_starts_with_letter() {
        // Truncation must preserve the "starts with letter or _" k6 rule.
        let long = format!("{}123end", "x".repeat(120));
        let metric = K6ScriptGenerator::sanitize_k6_metric_name(&long);
        assert!(K6ScriptGenerator::is_valid_k6_metric_name(&metric));
    }

    #[test]
    fn test_microsoft_graph_long_operation_id_passes_validation() {
        // End-to-end: an ApiOperation with a microsoft-graph-style long
        // operationId must produce a script that passes validate_script.
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let long_op_id = "drives.drive.items.driveItem.workbook.worksheets.\
            workbookWorksheet.charts.workbookChart.axes.categoryAxis.format.\
            line.clear";

        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/drives/{drive-id}/items/{item-id}/workbook/worksheets/{worksheet-id}/charts/{chart-id}/axes/categoryAxis/format/line/clear".to_string(),
            operation: Operation::default(),
            operation_id: Some(long_op_id.to_string()),
        };
        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: Some("/v1.0".to_string()),
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("script generates");

        let errors = K6ScriptGenerator::validate_script(&script);
        assert!(
            errors.is_empty(),
            "validate_script returned errors for long operationId: {errors:#?}"
        );
    }

    /// Round 62 (#79) — the abort-on-error valve must default on (round 60),
    /// drop out entirely under `--no-abort-on-error`, and honour a tuned rate.
    /// Srikanth's WAF stress runs sat at ~95.2% rejections, just over the
    /// hard-coded 0.95, so the valve stopped legitimate stress tests at ~2min.
    #[test]
    fn test_abort_valve_opt_out_and_rate() {
        fn base_config() -> K6Config {
            K6Config {
                target_url: "https://api.example.com".to_string(),
                base_path: None,
                scenario: LoadScenario::Constant,
                duration_secs: 30,
                max_vus: 5,
                threshold_percentile: "p(95)".to_string(),
                threshold_ms: 500,
                max_error_rate: 0.05,
                auth_header: None,
                custom_headers: HashMap::new(),
                skip_tls_verify: false,
                security_testing_enabled: false,
                chunked_request_bodies: false,
                arrival_rate: None,
                no_keep_alive: false,
                geo_source_ips: Vec::new(),
                geo_source_headers: Vec::new(),
            }
        }

        // Default: valve on at 0.95 (unchanged round-60 behaviour).
        let default_script = K6ScriptGenerator::new(base_config(), vec![])
            .generate()
            .expect("script generates");
        assert!(
            default_script.contains("abortOnFail: true") && default_script.contains("rate<0.95"),
            "default script must keep the 0.95 abort valve"
        );

        // --no-abort-on-error: the abortOnFail object is omitted entirely so a
        // stress run executes its full duration regardless of error rate.
        let stress_script = K6ScriptGenerator::new(base_config(), vec![])
            .with_abort_valve(false, 0.95)
            .generate()
            .expect("script generates");
        // Match the threshold object (`abortOnFail: true`), not the word alone:
        // the template comment legitimately mentions "abortOnFail".
        assert!(
            !stress_script.contains("abortOnFail: true"),
            "--no-abort-on-error must drop the abortOnFail threshold"
        );
        // The pass/fail threshold still records the failure rate.
        assert!(stress_script.contains("rate<0.05"));

        // --abort-on-error-rate 0.99: valve on, but only fires above 99%.
        let tuned_script = K6ScriptGenerator::new(base_config(), vec![])
            .with_abort_valve(true, 0.99)
            .generate()
            .expect("script generates");
        assert!(
            tuned_script.contains("abortOnFail: true") && tuned_script.contains("rate<0.99"),
            "--abort-on-error-rate must retune the valve threshold"
        );
    }

    #[test]
    fn test_script_generation_with_dots_in_name() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        // Create an operation with a name containing dots (like in issue #79)
        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/billing/subscriptions".to_string(),
            operation: Operation::default(),
            operation_id: Some("billing.subscriptions.v1".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script contains sanitized variable names (no dots in variable identifiers)
        assert!(
            script.contains("const billing_subscriptions_v1_latency"),
            "Script should contain sanitized variable name for latency"
        );
        assert!(
            script.contains("const billing_subscriptions_v1_errors"),
            "Script should contain sanitized variable name for errors"
        );

        // Verify variable names do NOT contain dots (check the actual variable identifier, not string literals)
        // The pattern "const billing.subscriptions" would indicate a variable name with dots
        assert!(
            !script.contains("const billing.subscriptions"),
            "Script should not contain variable names with dots - this would cause 'Unexpected token .' error"
        );

        // Verify metric name strings are sanitized (no dots) - k6 requires valid metric names
        // Metric names must only contain ASCII letters, numbers, or underscores
        assert!(
            script.contains("'billing_subscriptions_v1_latency'"),
            "Metric name strings should be sanitized (no dots) - k6 validation requires valid metric names"
        );
        assert!(
            script.contains("'billing_subscriptions_v1_errors'"),
            "Metric name strings should be sanitized (no dots) - k6 validation requires valid metric names"
        );

        // Verify the original display name is still used in comments and strings (for readability)
        assert!(
            script.contains("billing.subscriptions.v1"),
            "Script should contain original name in comments/strings for readability"
        );

        // Most importantly: verify the variable usage doesn't have dots
        assert!(
            script.contains("billing_subscriptions_v1_latency.add"),
            "Variable usage should use sanitized name"
        );
        assert!(
            script.contains("billing_subscriptions_v1_errors.add"),
            "Variable usage should use sanitized name"
        );
    }

    /// Issue #79 (round 5) regression: `--rps` with the default `ramp-up`
    /// scenario produced 0 requests because the script took
    /// `preAllocatedVUs` from the *last* stage's target — and ramp-up's last
    /// stage is the ramp-DOWN to `target: 0`. The fix is to use the
    /// configured `max_vus` directly when `arrival_rate` is set, and the full
    /// `duration_secs` rather than the last stage's duration.
    #[test]
    fn test_rps_with_ramp_up_uses_full_vu_pool_and_duration() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("listUsers".to_string()),
        };
        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::RampUp,
            duration_secs: 600,
            max_vus: 100,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: Some(ArrivalRate::RequestsPerSecond(100)),
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        assert!(
            script.contains("constant-arrival-rate"),
            "with --rps set, executor must switch to constant-arrival-rate"
        );
        assert!(
            script.contains("rate: 100,"),
            "one operation per iteration keeps the iteration rate at 100"
        );
        assert!(
            script.contains("duration: '600s'"),
            "duration must come from --duration, not the ramp-down stage; got:\n{}",
            script
        );
        assert!(
            script.contains("preAllocatedVUs: 100,"),
            "preAllocatedVUs must equal --vus, not the last stage's target=0; got:\n{}",
            script
        );
        assert!(
            script.contains("maxVUs: 100,"),
            "maxVUs must equal --vus, not the last stage's target=0; got:\n{}",
            script
        );
        // Make sure the regression — `preAllocatedVUs: 0` from the ramp-down —
        // can never silently come back. Walk the lines so we don't false-
        // positive on the explanatory comment that lives in the template.
        for (idx, line) in script.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") || trimmed.starts_with("/*") {
                continue;
            }
            assert!(
                !trimmed.starts_with("preAllocatedVUs: 0"),
                "regression at line {}: preAllocatedVUs is 0 — constant-arrival-rate \
                 will run no VUs (issue #79 round 5 ramp-up bug). Line: {:?}",
                idx + 1,
                line,
            );
        }
    }

    #[test]
    fn request_rate_to_iteration_rate_rounds_up_and_has_minimum_one() {
        assert_eq!(iterations_per_second(100, 1), 100);
        assert_eq!(iterations_per_second(12_000, 19), 632);
        assert_eq!(iterations_per_second(3, 19), 1);
        assert_eq!(iterations_per_second(20, 19), 2);
    }

    /// Render the plain k6 script for `ops` GET operations at `rate`.
    fn render_ops_at_rate(ops: usize, rate: Option<ArrivalRate>) -> String {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let templates = (0..ops)
            .map(|index| RequestTemplate {
                operation: ApiOperation {
                    method: "get".to_string(),
                    path: format!("/item-{index}"),
                    operation: Operation::default(),
                    operation_id: Some(format!("item{index}")),
                },
                path_params: HashMap::new(),
                query_params: HashMap::new(),
                headers: HashMap::new(),
                body: None,
            })
            .collect();
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 10,
            max_vus: 10,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: rate,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        K6ScriptGenerator::new(config, templates).generate().unwrap()
    }

    #[test]
    fn multi_operation_render_holds_the_request_rate_exactly() {
        let script = render_ops_at_rate(19, Some(ArrivalRate::RequestsPerSecond(12_000)));
        // 12000 requests per 19 s of iterations = 12000 requests/s exactly.
        assert!(script.contains("rate: 12000,"), "{script}");
        assert!(script.contains("timeUnit: '19s',"), "{script}");
    }

    /// #1986: `--iterations-per-sec N` renders `rate: N` per `1s`, whatever
    /// the operation count, and drops the ramping-vus pacing sleep.
    #[test]
    fn iteration_rate_render_sets_rate_per_second() {
        let script = render_ops_at_rate(19, Some(ArrivalRate::IterationsPerSecond(50)));
        assert!(script.contains("executor: 'constant-arrival-rate'"), "{script}");
        assert!(script.contains("rate: 50,"), "{script}");
        assert!(script.contains("timeUnit: '1s',"), "{script}");
        assert!(script.contains("950 requests/sec (#1986)"), "{script}");
        assert!(!script.contains("sleep(1);"), "{script}");
        assert!(!script.contains("ramping-vus"), "{script}");
    }

    #[test]
    fn no_rate_keeps_ramping_vus() {
        let script = render_ops_at_rate(3, None);
        assert!(script.contains("executor: 'ramping-vus'"), "{script}");
        assert!(!script.contains("executor: 'constant-arrival-rate'"), "{script}");
        assert!(script.contains("sleep(1);"), "{script}");
    }

    #[test]
    fn arrival_rate_from_flags() {
        assert_eq!(ArrivalRate::from_flags(None, None), Ok(None));
        assert_eq!(
            ArrivalRate::from_flags(Some(100), None),
            Ok(Some(ArrivalRate::RequestsPerSecond(100)))
        );
        assert_eq!(
            ArrivalRate::from_flags(None, Some(7)),
            Ok(Some(ArrivalRate::IterationsPerSecond(7)))
        );
        // 0 has always meant "not set" for --rps; --ips follows.
        assert_eq!(ArrivalRate::from_flags(Some(0), None), Ok(None));
        assert_eq!(ArrivalRate::from_flags(None, Some(0)), Ok(None));
        let err = ArrivalRate::from_flags(Some(1), Some(1)).unwrap_err();
        assert!(err.contains("mutually exclusive"), "{err}");
    }

    #[test]
    fn arrival_rate_math_for_both_modes() {
        let rps = ArrivalRate::RequestsPerSecond(12_000);
        assert_eq!(rps.k6_rate(19), (12_000, 19));
        assert_eq!(rps.iterations_per_second(19), 632);
        assert_eq!(rps.requests_per_second(19), 12_000);
        assert!((rps.exact_iterations_per_second(19) - 631.578).abs() < 0.01);
        assert_eq!(rps.k6_rate(0), (12_000, 1), "zero ops counts as one");

        let ips = ArrivalRate::IterationsPerSecond(632);
        assert_eq!(ips.k6_rate(19), (632, 1));
        assert_eq!(ips.iterations_per_second(19), 632);
        assert_eq!(ips.requests_per_second(19), 12_008);
        assert_eq!(ips.exact_iterations_per_second(19), 632.0);
        assert_eq!(
            ArrivalRate::IterationsPerSecond(u32::MAX).requests_per_second(u64::MAX),
            u64::MAX,
            "saturates instead of overflowing"
        );
    }

    #[test]
    fn arrival_rate_summary_prints_both_rates() {
        assert_eq!(
            ArrivalRate::RequestsPerSecond(12_000).summary(19),
            "Requested rate: --rps 12000 requests/s over 19 ops/iteration = 631.58 iterations/s"
        );
        assert_eq!(
            ArrivalRate::IterationsPerSecond(50).summary(19),
            "Requested rate: --iterations-per-sec 50 iterations/s × 19 ops/iteration = 950 requests/s"
        );
    }

    /// Companion to the test above: confirm `--cps` flips `noConnectionReuse`
    /// on. Issue #79 (round 5).
    #[test]
    fn test_cps_sets_no_connection_reuse() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/u".to_string(),
            operation: Operation::default(),
            operation_id: Some("u".to_string()),
        };
        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: true,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let script = K6ScriptGenerator::new(config, vec![template]).generate().unwrap();
        assert!(
            script.contains("noConnectionReuse: true"),
            "--cps must set noConnectionReuse: true on the k6 options block"
        );
        assert!(
            script.contains("Total Connections:"),
            "--cps summary must include connection-rate output (Srikanth's round-5 ask)"
        );
        assert!(
            script.contains("Connection Rate:"),
            "--cps summary must include 'Connection Rate:' (Srikanth's round-5 ask)"
        );
    }

    /// Issue #79 round 6 follow-up: Srikanth reported `--vus 5 -d 600s` taking
    /// until the 6-minute mark to reach 5 VUs because the script always set
    /// `startVUs: 0`, so k6's `ramping-vus` linearly ramped 0 → 5 over the
    /// whole window. For `--scenario constant` we now seed startVUs at the
    /// target so the test runs at full concurrency from t=0.
    #[test]
    fn test_constant_scenario_starts_at_target_vus() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/u".to_string(),
            operation: Operation::default(),
            operation_id: Some("u".to_string()),
        };
        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 600,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let script = K6ScriptGenerator::new(config, vec![template]).generate().unwrap();
        assert!(
            script.contains("startVUs: 5,"),
            "--scenario constant must seed startVUs at max_vus, not 0; got:\n{}",
            script
        );
        // RampUp should still start at 0 — confirm we didn't break ramps.
        let ramp_config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::RampUp,
            duration_secs: 600,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let ramp_template = RequestTemplate {
            operation: ApiOperation {
                method: "get".to_string(),
                path: "/u".to_string(),
                operation: Operation::default(),
                operation_id: Some("u".to_string()),
            },
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let ramp_script =
            K6ScriptGenerator::new(ramp_config, vec![ramp_template]).generate().unwrap();
        assert!(
            ramp_script.contains("startVUs: 0,"),
            "--scenario ramp-up must keep startVUs at 0 so stages drive the ramp; got:\n{}",
            ramp_script
        );
    }

    /// Issue #79 round 6 follow-up: srikr's `--rps 100 --vus 5` summary showed
    /// no "Connections opened" line because the client-side connection counter
    /// was reading `http_req_connecting.values.count` — a field that doesn't
    /// exist (k6's Trend metric only emits avg/min/med/max/p90/p95). The fix
    /// adds a dedicated Counter (`mockforge_connections_opened`) that the
    /// template increments whenever `res.timings.connecting > 0`. This test
    /// guards both the metric declaration and the per-request increment so
    /// the connection counter can't silently regress.
    #[test]
    fn test_connections_opened_counter_present() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/u".to_string(),
            operation: Operation::default(),
            operation_id: Some("u".to_string()),
        };
        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: Some(ArrivalRate::RequestsPerSecond(50)),
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let script = K6ScriptGenerator::new(config, vec![template]).generate().unwrap();
        assert!(
            script.contains("new Counter('mockforge_connections_opened')"),
            "template must declare the mockforge_connections_opened Counter"
        );
        assert!(
            script.contains("mockforge_connections_opened.add(1)"),
            "template must increment mockforge_connections_opened on new TCP connect"
        );
        assert!(
            script.contains("res.timings.connecting > 0"),
            "template must gate the connection-opened increment on \
             res.timings.connecting > 0 (only fires when a fresh socket was opened)"
        );
    }

    #[test]
    fn test_validate_script_valid() {
        let valid_script = r#"
import http from 'k6/http';
import { check, sleep } from 'k6';
import { Rate, Trend } from 'k6/metrics';

const test_latency = new Trend('test_latency');
const test_errors = new Rate('test_errors');

export default function() {
    const res = http.get('https://example.com');
    test_latency.add(res.timings.duration);
    test_errors.add(res.status !== 200);
}
"#;

        let errors = K6ScriptGenerator::validate_script(valid_script);
        assert!(errors.is_empty(), "Valid script should have no validation errors");
    }

    #[test]
    fn test_validate_script_invalid_metric_name() {
        let invalid_script = r#"
import http from 'k6/http';
import { check, sleep } from 'k6';
import { Rate, Trend } from 'k6/metrics';

const test_latency = new Trend('test.latency');
const test_errors = new Rate('test_errors');

export default function() {
    const res = http.get('https://example.com');
    test_latency.add(res.timings.duration);
}
"#;

        let errors = K6ScriptGenerator::validate_script(invalid_script);
        assert!(
            !errors.is_empty(),
            "Script with invalid metric name should have validation errors"
        );
        assert!(
            errors.iter().any(|e| e.contains("Invalid k6 metric name")),
            "Should detect invalid metric name with dot"
        );
    }

    #[test]
    fn test_validate_script_missing_imports() {
        let invalid_script = r#"
const test_latency = new Trend('test_latency');
export default function() {}
"#;

        let errors = K6ScriptGenerator::validate_script(invalid_script);
        assert!(!errors.is_empty(), "Script missing imports should have validation errors");
    }

    #[test]
    fn test_validate_script_metric_name_validation() {
        // Test that validate_script correctly identifies invalid metric names
        // Valid metric names should pass
        let valid_script = r#"
import http from 'k6/http';
import { check, sleep } from 'k6';
import { Rate, Trend } from 'k6/metrics';
const test_latency = new Trend('test_latency');
const test_errors = new Rate('test_errors');
export default function() {}
"#;
        let errors = K6ScriptGenerator::validate_script(valid_script);
        assert!(errors.is_empty(), "Valid metric names should pass validation");

        // Invalid metric names should fail
        let invalid_cases = vec![
            ("test.latency", "dot in metric name"),
            ("123test", "starts with number"),
            ("test-latency", "hyphen in metric name"),
            ("test@latency", "special character"),
        ];

        for (invalid_name, description) in invalid_cases {
            let script = format!(
                r#"
import http from 'k6/http';
import {{ check, sleep }} from 'k6';
import {{ Rate, Trend }} from 'k6/metrics';
const test_latency = new Trend('{}');
export default function() {{}}
"#,
                invalid_name
            );
            let errors = K6ScriptGenerator::validate_script(&script);
            assert!(
                !errors.is_empty(),
                "Metric name '{}' ({}) should fail validation",
                invalid_name,
                description
            );
        }
    }

    #[test]
    fn test_skip_tls_verify_with_body() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Create an operation with a request body
        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("createUser".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({"name": "test"})),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: true,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script includes TLS skip option for requests with body
        assert!(
            script.contains("insecureSkipTLSVerify: true"),
            "Script should include insecureSkipTLSVerify option when skip_tls_verify is true"
        );
    }

    #[test]
    fn test_skip_tls_verify_without_body() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        // Create an operation without a request body
        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("getUsers".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: true,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script includes TLS skip option for requests without body
        assert!(
            script.contains("insecureSkipTLSVerify: true"),
            "Script should include insecureSkipTLSVerify option when skip_tls_verify is true (no body)"
        );
    }

    #[test]
    fn test_no_skip_tls_verify() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        // Create an operation
        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("getUsers".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script does NOT include TLS skip option when skip_tls_verify is false
        assert!(
            !script.contains("insecureSkipTLSVerify"),
            "Script should NOT include insecureSkipTLSVerify option when skip_tls_verify is false"
        );
    }

    #[test]
    fn test_skip_tls_verify_multiple_operations() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Create multiple operations - one with body, one without
        let operation1 = ApiOperation {
            method: "get".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("getUsers".to_string()),
        };

        let operation2 = ApiOperation {
            method: "post".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("createUser".to_string()),
        };

        let template1 = RequestTemplate {
            operation: operation1,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let template2 = RequestTemplate {
            operation: operation2,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({"name": "test"})),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: true,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template1, template2]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script includes TLS skip option ONCE in global options
        // (k6 only supports insecureSkipTLSVerify as a global option, not per-request)
        let skip_count = script.matches("insecureSkipTLSVerify: true").count();
        assert_eq!(
            skip_count, 1,
            "Script should include insecureSkipTLSVerify exactly once in global options (not per-request)"
        );

        // Verify it appears in the options block, before scenarios
        let options_start = script.find("export const options = {").expect("Should have options");
        let scenarios_start = script.find("scenarios:").expect("Should have scenarios");
        let options_prefix = &script[options_start..scenarios_start];
        assert!(
            options_prefix.contains("insecureSkipTLSVerify: true"),
            "insecureSkipTLSVerify should be in global options block"
        );
    }

    #[test]
    fn test_dynamic_params_in_body() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Create an operation with dynamic placeholders in the body
        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/resources".to_string(),
            operation: Operation::default(),
            operation_id: Some("createResource".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({
                "name": "load-test-${__VU}",
                "iteration": "${__ITER}"
            })),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script contains dynamic body indication
        assert!(
            script.contains("Dynamic body with runtime placeholders"),
            "Script should contain comment about dynamic body"
        );

        // Verify the script contains the __VU variable reference
        assert!(
            script.contains("__VU"),
            "Script should contain __VU reference for dynamic VU-based values"
        );

        // Verify the script contains the __ITER variable reference
        assert!(
            script.contains("__ITER"),
            "Script should contain __ITER reference for dynamic iteration values"
        );
    }

    #[test]
    fn test_dynamic_params_with_uuid() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Create an operation with UUID placeholder
        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/resources".to_string(),
            operation: Operation::default(),
            operation_id: Some("createResource".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({
                "id": "${__UUID}"
            })),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // As of k6 v1.0.0+, webcrypto is globally available - no import needed
        // Verify the script does NOT include the old experimental webcrypto import
        assert!(
            !script.contains("k6/experimental/webcrypto"),
            "Script should NOT include deprecated k6/experimental/webcrypto import"
        );

        // Verify crypto.randomUUID() is in the generated code
        assert!(
            script.contains("crypto.randomUUID()"),
            "Script should contain crypto.randomUUID() for UUID placeholder"
        );
    }

    #[test]
    fn test_dynamic_params_with_counter() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Create an operation with COUNTER placeholder
        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/resources".to_string(),
            operation: Operation::default(),
            operation_id: Some("createResource".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({
                "sequence": "${__COUNTER}"
            })),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script includes the global counter initialization
        assert!(
            script.contains("let globalCounter = 0"),
            "Script should include globalCounter initialization when COUNTER placeholder is used"
        );

        // Verify globalCounter++ is in the generated code
        assert!(
            script.contains("globalCounter++"),
            "Script should contain globalCounter++ for COUNTER placeholder"
        );
    }

    #[test]
    fn test_static_body_no_dynamic_marker() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Create an operation with static body (no placeholders)
        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/resources".to_string(),
            operation: Operation::default(),
            operation_id: Some("createResource".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({
                "name": "static-value",
                "count": 42
            })),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify the script does NOT contain dynamic body marker
        assert!(
            !script.contains("Dynamic body with runtime placeholders"),
            "Script should NOT contain dynamic body comment for static body"
        );

        // Verify it does NOT include unnecessary crypto imports
        assert!(
            !script.contains("webcrypto"),
            "Script should NOT include webcrypto import for static body"
        );

        // Verify it does NOT include global counter
        assert!(
            !script.contains("let globalCounter"),
            "Script should NOT include globalCounter for static body"
        );
    }

    #[test]
    fn test_security_testing_enabled_generates_calling_code() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("createUser".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({"name": "test"})),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: true,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify calling code is generated (not just function definitions)
        assert!(
            script.contains("getNextSecurityPayload"),
            "Script should contain getNextSecurityPayload() call when security_testing_enabled is true"
        );
        assert!(
            script.contains("applySecurityPayload"),
            "Script should contain applySecurityPayload() call when security_testing_enabled is true"
        );
        assert!(
            script.contains("secPayloadGroup"),
            "Script should contain secPayloadGroup variable when security_testing_enabled is true"
        );
        assert!(
            script.contains("secBodyPayload"),
            "Script should contain secBodyPayload variable when security_testing_enabled is true"
        );
        // Verify CookieJar skip when Cookie header payload is present
        assert!(
            script.contains("hasSecCookie"),
            "Script should track hasSecCookie for CookieJar conflict avoidance"
        );
        assert!(
            script.contains("secRequestOpts"),
            "Script should use secRequestOpts to conditionally skip CookieJar"
        );
        // Verify mutable headers copy for injection
        assert!(
            script.contains("const requestHeaders = { ..."),
            "Script should spread headers into mutable copy for security payload injection"
        );
        // Verify injectAsPath handling for path-based URI injection
        assert!(
            script.contains("secPayload.injectAsPath"),
            "Script should check injectAsPath for path-based URI injection"
        );
        // Verify formBody handling for form-encoded body delivery
        assert!(
            script.contains("secBodyPayload.formBody"),
            "Script should check formBody for form-encoded body delivery"
        );
        assert!(
            script.contains("application/x-www-form-urlencoded"),
            "Script should set Content-Type for form-encoded body"
        );
        // Verify secPayloadGroup is fetched per-operation (inside operation block), not per-iteration
        let op_comment_pos =
            script.find("// Operation 0:").expect("Should have Operation 0 comment");
        let sec_payload_pos = script
            .find("const secPayloadGroup = typeof getNextSecurityPayload")
            .expect("Should have secPayloadGroup assignment");
        assert!(
            sec_payload_pos > op_comment_pos,
            "secPayloadGroup should be fetched inside operation block (per-operation), not before it (per-iteration)"
        );
    }

    #[test]
    fn test_security_testing_disabled_no_calling_code() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("createUser".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({"name": "test"})),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify calling code is NOT generated
        assert!(
            !script.contains("getNextSecurityPayload"),
            "Script should NOT contain getNextSecurityPayload() when security_testing_enabled is false"
        );
        assert!(
            !script.contains("applySecurityPayload"),
            "Script should NOT contain applySecurityPayload() when security_testing_enabled is false"
        );
        assert!(
            !script.contains("secPayloadGroup"),
            "Script should NOT contain secPayloadGroup variable when security_testing_enabled is false"
        );
        assert!(
            !script.contains("secBodyPayload"),
            "Script should NOT contain secBodyPayload variable when security_testing_enabled is false"
        );
        assert!(
            !script.contains("hasSecCookie"),
            "Script should NOT contain hasSecCookie when security_testing_enabled is false"
        );
        assert!(
            !script.contains("secRequestOpts"),
            "Script should NOT contain secRequestOpts when security_testing_enabled is false"
        );
        assert!(
            !script.contains("injectAsPath"),
            "Script should NOT contain injectAsPath when security_testing_enabled is false"
        );
        assert!(
            !script.contains("formBody"),
            "Script should NOT contain formBody when security_testing_enabled is false"
        );
    }

    /// End-to-end test: simulates the real pipeline of template rendering + enhanced script
    /// injection. This is what actually runs when a user passes `--security-test`.
    /// Verifies that the FINAL script has both function definitions AND calling code.
    #[test]
    fn test_security_e2e_definitions_and_calls_both_present() {
        use crate::security_payloads::{
            SecurityPayloads, SecurityTestConfig, SecurityTestGenerator,
        };
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        // Step 1: Generate base script with security_testing_enabled=true (template renders calling code)
        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("createUser".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({"name": "test"})),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: true,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let mut script = generator.generate().expect("Should generate base script");

        // Step 2: Simulate what generate_enhanced_script() does — inject function definitions
        let security_config = SecurityTestConfig::default().enable();
        let payloads = SecurityPayloads::get_payloads(&security_config);
        assert!(!payloads.is_empty(), "Should have built-in payloads");

        let mut additional_code = String::new();
        additional_code
            .push_str(&SecurityTestGenerator::generate_payload_selection(&payloads, false));
        additional_code.push('\n');
        additional_code.push_str(&SecurityTestGenerator::generate_apply_payload(&[]));
        additional_code.push('\n');

        // Insert definitions before 'export const options' (same as generate_enhanced_script)
        if let Some(pos) = script.find("export const options") {
            script.insert_str(
                pos,
                &format!("\n// === Advanced Testing Features ===\n{}\n", additional_code),
            );
        }

        // Step 3: Verify the FINAL script has BOTH definitions AND calls
        // Function definitions (injected by generate_enhanced_script)
        assert!(
            script.contains("function getNextSecurityPayload()"),
            "Final script must contain getNextSecurityPayload function DEFINITION"
        );
        assert!(
            script.contains("function applySecurityPayload("),
            "Final script must contain applySecurityPayload function DEFINITION"
        );
        assert!(
            script.contains("securityPayloads"),
            "Final script must contain securityPayloads array"
        );

        // Calling code (rendered by template)
        assert!(
            script.contains("const secPayloadGroup = typeof getNextSecurityPayload"),
            "Final script must contain secPayloadGroup assignment (template calling code)"
        );
        assert!(
            script.contains("applySecurityPayload(payload, [], secBodyPayload)"),
            "Final script must contain applySecurityPayload CALL with secBodyPayload"
        );
        assert!(
            script.contains("const requestHeaders = { ..."),
            "Final script must spread headers for security payload header injection"
        );
        assert!(
            script.contains("for (const secPayload of secPayloadGroup)"),
            "Final script must loop over secPayloadGroup"
        );
        assert!(
            script.contains("secPayload.injectAsPath"),
            "Final script must check injectAsPath for path-based URI injection"
        );
        assert!(
            script.contains("secBodyPayload.formBody"),
            "Final script must check formBody for form-encoded body delivery"
        );

        // Verify ordering: definitions come BEFORE export default function (which has the calls)
        let def_pos = script.find("function getNextSecurityPayload()").unwrap();
        let call_pos =
            script.find("const secPayloadGroup = typeof getNextSecurityPayload").unwrap();
        let options_pos = script.find("export const options").unwrap();
        let default_fn_pos = script.find("export default function").unwrap();

        assert!(
            def_pos < options_pos,
            "Function definitions must appear before export const options"
        );
        assert!(
            call_pos > default_fn_pos,
            "Calling code must appear inside export default function"
        );
    }

    /// Test that URI security payload injection is generated for GET requests
    #[test]
    fn test_security_uri_injection_for_get_requests() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("listUsers".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: true,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify URI injection code is present for GET requests
        assert!(
            script.contains("requestUrl"),
            "Script should build requestUrl variable for URI payload injection"
        );
        assert!(
            script.contains("secPayload.location === 'uri'"),
            "Script should check for URI-location payloads"
        );
        // URI payloads are URL-encoded for valid HTTP; WAF decodes before inspection
        assert!(
            script.contains("'test=' + encodeURIComponent(secPayload.payload)"),
            "Script should URL-encode security payload in query string for valid HTTP"
        );
        // Verify injectAsPath check for path-based injection
        assert!(
            script.contains("secPayload.injectAsPath"),
            "Script should check injectAsPath for path-based URI injection"
        );
        assert!(
            script.contains("encodeURI(secPayload.payload)"),
            "Script should use encodeURI for path-based injection"
        );
        // Verify the GET request uses requestUrl
        assert!(
            script.contains("http.get(requestUrl,"),
            "GET request should use requestUrl (with URI injection) instead of inline URL"
        );
    }

    /// Test that URI security payload injection is generated for POST requests with body
    #[test]
    fn test_security_uri_injection_for_post_requests() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;
        use serde_json::json;

        let operation = ApiOperation {
            method: "post".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("createUser".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: Some(json!({"name": "test"})),
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: true,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // POST with body should get BOTH URI injection AND body injection
        assert!(
            script.contains("requestUrl"),
            "POST script should build requestUrl for URI payload injection"
        );
        assert!(
            script.contains("secPayload.location === 'uri'"),
            "POST script should check for URI-location payloads"
        );
        assert!(
            script.contains("applySecurityPayload(payload, [], secBodyPayload)"),
            "POST script should apply security body payload to request body"
        );
        // Verify the POST request uses requestUrl
        assert!(
            script.contains("http.post(requestUrl,"),
            "POST request should use requestUrl (with URI injection) instead of inline URL"
        );
    }

    /// Test that security is disabled - no URI injection code present
    #[test]
    fn test_no_uri_injection_when_security_disabled() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("listUsers".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Verify NO security injection code when disabled
        assert!(
            !script.contains("requestUrl"),
            "Script should NOT have requestUrl when security is disabled"
        );
        assert!(
            !script.contains("secPayloadGroup"),
            "Script should NOT have secPayloadGroup when security is disabled"
        );
        assert!(
            !script.contains("secBodyPayload"),
            "Script should NOT have secBodyPayload when security is disabled"
        );
    }

    /// Test that scripts create a fresh CookieJar per request (not a shared constant)
    #[test]
    fn test_uses_per_request_cookie_jar() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/api/users".to_string(),
            operation: Operation::default(),
            operation_id: Some("listUsers".to_string()),
        };

        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };

        let config = K6Config {
            target_url: "https://api.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 5,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };

        let generator = K6ScriptGenerator::new(config, vec![template]);
        let script = generator.generate().expect("Should generate script");

        // Each request must create a fresh CookieJar to prevent Set-Cookie accumulation
        assert!(
            script.contains("jar: new http.CookieJar()"),
            "Script should create fresh CookieJar per request"
        );
        assert!(
            !script.contains("jar: null"),
            "Script should NOT use jar: null (does not disable default VU cookie jar in k6)"
        );
        assert!(
            !script.contains("EMPTY_JAR"),
            "Script should NOT use shared EMPTY_JAR (accumulates Set-Cookie responses)"
        );
    }

    /// Round 63 (#79): a `Connection` header stays in the script (it is the
    /// WAF case) and `force_http1` documents GODEBUG=http2client=0. Stripping
    /// the header would skip the hop-by-hop test.
    #[test]
    fn connection_header_forces_http1_comment_and_stays_on_the_wire() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let operation = ApiOperation {
            method: "get".to_string(),
            path: "/hop".to_string(),
            operation: Operation::default(),
            operation_id: Some("hop".to_string()),
        };
        let mut headers = HashMap::new();
        headers.insert("Connection".to_string(), "Transfer-Encoding, keep-alive".to_string());
        let template = RequestTemplate {
            operation,
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers,
            body: None,
        };
        let config = K6Config {
            target_url: "https://waf.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 1,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: true,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let generator = K6ScriptGenerator::new(config, vec![template]);
        assert!(generator.should_force_http1());
        let data = generator.build_template_data().expect("template data");
        assert!(data.force_http1);
        let script = generator.generate().expect("script generates");
        assert!(
            script.contains("GODEBUG=http2client=0"),
            "script must tell a manual k6 run to disable HTTP/2"
        );
        assert!(
            script.contains("Transfer-Encoding, keep-alive"),
            "Connection value must stay in the script; stripping it skips the WAF case"
        );
        assert!(
            script.contains("\"Connection\"") || script.contains("Connection"),
            "Connection header key must stay on the wire"
        );
    }

    /// `--wafbench-verbatim` forces the HTTP/1.1 comment even when this
    /// particular file has no Connection header (the mix usually does).
    #[test]
    fn verbatim_flag_forces_http1_comment_without_connection_header() {
        let config = K6Config {
            target_url: "https://waf.example.com".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 1,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: true,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let generator = K6ScriptGenerator::new(config, vec![]).with_force_http1(true);
        assert!(generator.should_force_http1());
        let script = generator.generate().expect("script generates");
        assert!(script.contains("GODEBUG=http2client=0"));
    }

    /// Round 65 (#79) — auto-off when op count or duration is huge.
    #[test]
    fn resolve_per_op_metrics_auto_and_explicit() {
        let (on, warn) = resolve_per_op_metrics(None, 10, 60);
        assert!(on);
        assert!(warn.is_none());

        let (off, warn) = resolve_per_op_metrics(None, PER_OP_METRICS_AUTO_OPS_THRESHOLD, 60);
        assert!(!off);
        assert!(warn.as_ref().unwrap().contains("Auto-disabled"));

        let (off, warn) = resolve_per_op_metrics(None, 10, PER_OP_METRICS_AUTO_DURATION_SECS);
        assert!(!off);
        assert!(warn.as_ref().unwrap().contains("duration"));

        let (forced_on, warn) =
            resolve_per_op_metrics(Some(true), PER_OP_METRICS_AUTO_OPS_THRESHOLD, 86_400);
        assert!(forced_on);
        assert!(warn.is_none());

        let (forced_off, warn) = resolve_per_op_metrics(Some(false), 1, 1);
        assert!(!forced_off);
        assert!(warn.is_none());
    }

    #[test]
    fn resolve_max_concurrency_auto_caps_huge_specs() {
        let (n, warn) = resolve_max_concurrency(None, 10, 50);
        assert_eq!(n, MAX_CONCURRENCY_DEFAULT);
        assert!(warn.is_none());

        let (n, warn) = resolve_max_concurrency(None, HUGE_SPEC_OPS_THRESHOLD, 50);
        assert_eq!(n, MAX_CONCURRENCY_HUGE_SPEC);
        assert!(warn.as_ref().unwrap().contains("Auto-capped"));

        let (n, warn) = resolve_max_concurrency(Some(20), HUGE_SPEC_OPS_THRESHOLD, 50);
        assert_eq!(n, 20);
        assert!(warn.is_none());

        // Never exceed target count.
        let (n, _) = resolve_max_concurrency(Some(100), 10, 3);
        assert_eq!(n, 3);
    }

    /// Round 65 (#79) — huge-op scripts omit Trend/Rate per operation.
    #[test]
    fn per_op_metrics_false_omits_trend_rate_declarations() {
        use crate::spec_parser::ApiOperation;
        use openapiv3::Operation;

        let config = K6Config {
            target_url: "http://localhost:3000".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 30,
            max_vus: 1,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let template = RequestTemplate {
            operation: ApiOperation {
                method: "get".to_string(),
                path: "/users".to_string(),
                operation: Operation::default(),
                operation_id: Some("get_users".to_string()),
            },
            path_params: HashMap::new(),
            query_params: HashMap::new(),
            headers: HashMap::new(),
            body: None,
        };
        let on_script = K6ScriptGenerator::new(
            K6Config {
                target_url: "http://localhost:3000".to_string(),
                base_path: None,
                scenario: LoadScenario::Constant,
                duration_secs: 30,
                max_vus: 1,
                threshold_percentile: "p(95)".to_string(),
                threshold_ms: 500,
                max_error_rate: 0.05,
                auth_header: None,
                custom_headers: HashMap::new(),
                skip_tls_verify: false,
                security_testing_enabled: false,
                chunked_request_bodies: false,
                arrival_rate: None,
                no_keep_alive: false,
                geo_source_ips: Vec::new(),
                geo_source_headers: Vec::new(),
            },
            vec![template.clone()],
        )
        .with_per_op_metrics(true)
        .generate()
        .unwrap();
        assert!(
            on_script.contains("new Trend(") && on_script.contains("_latency"),
            "per_op_metrics=true must emit per-op Trend"
        );

        let off_script = K6ScriptGenerator::new(config, vec![template])
            .with_per_op_metrics(false)
            .generate()
            .unwrap();
        assert!(
            off_script.contains("Per-operation Trend/Rate metrics omitted"),
            "per_op_metrics=false must document the omission"
        );
        assert!(
            !off_script.contains("get_users_latency") && !off_script.contains("get_users_errors"),
            "per_op_metrics=false must not declare per-op Trend/Rate vars"
        );
    }

    /// #1766: a verbatim-mode string body is sent as written, and a body on
    /// GET/HEAD goes through `http.request` (k6's `http.get`/`http.head` take
    /// `(url, params)`, so the body argument would land in the params slot).
    #[test]
    fn verbatim_string_bodies_are_unquoted_and_head_bodies_use_http_request() {
        use crate::spec_parser::ApiOperation;
        fn tmpl(method: &str, body: Value) -> RequestTemplate {
            RequestTemplate {
                operation: ApiOperation {
                    method: method.to_string(),
                    path: "/x".to_string(),
                    operation: Default::default(),
                    operation_id: Some(format!("{method} case")),
                },
                path_params: HashMap::new(),
                query_params: HashMap::new(),
                headers: HashMap::new(),
                body: Some(body),
            }
        }
        let config = || K6Config {
            target_url: "http://t.test".to_string(),
            base_path: None,
            scenario: LoadScenario::Constant,
            duration_secs: 5,
            max_vus: 1,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            auth_header: None,
            custom_headers: HashMap::new(),
            skip_tls_verify: false,
            security_testing_enabled: false,
            chunked_request_bodies: false,
            arrival_rate: None,
            no_keep_alive: false,
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
        };
        let xml = Value::String("<a id=\"1\"/>".to_string());
        let templates = vec![tmpl("post", xml.clone()), tmpl("head", xml.clone())];
        let verbatim = K6ScriptGenerator::new(config(), templates.clone())
            .with_raw_string_bodies(true)
            .generate()
            .unwrap();
        assert!(verbatim.contains("http.post(BASE_URL + \"/x\", payload,"), "{verbatim}");
        assert!(
            verbatim.contains("http.request('HEAD', BASE_URL + \"/x\", payload,"),
            "{verbatim}"
        );
        assert!(!verbatim.contains("http.head("), "{verbatim}");
        // Default (non-verbatim) behaviour is unchanged for string values.
        let normal = K6ScriptGenerator::new(config(), templates).generate().unwrap();
        assert!(normal.contains("http.post(BASE_URL + \"/x\", JSON.stringify(payload),"));
    }
}
