//! Bench command implementation

use crate::crud_flow::{CrudFlowConfig, CrudFlowDetector};
use crate::data_driven::{DataDistribution, DataDrivenConfig, DataDrivenGenerator, DataMapping};
use crate::dynamic_params::{DynamicParamProcessor, DynamicPlaceholder};
use crate::error::{BenchError, Result};
use crate::executor::K6Executor;
use crate::invalid_data::{InvalidDataConfig, InvalidDataGenerator};
use crate::k6_gen::{K6Config, K6ScriptGenerator};
use crate::mock_integration::{
    MockIntegrationConfig, MockIntegrationGenerator, MockServerDetector,
};
use crate::owasp_api::{OwaspApiConfig, OwaspApiGenerator, OwaspCategory, ReportFormat};
use crate::parallel_executor::{AggregatedResults, ParallelExecutor};
use crate::parallel_requests::{ParallelConfig, ParallelRequestGenerator};
use crate::param_overrides::ParameterOverrides;
use crate::reporter::TerminalReporter;
use crate::request_gen::RequestGenerator;
use crate::scenarios::LoadScenario;
use crate::security_payloads::{
    SecurityCategory, SecurityPayload, SecurityPayloads, SecurityTestConfig, SecurityTestGenerator,
};
use crate::spec_dependencies::{
    topological_sort, DependencyDetector, ExtractedValues, SpecDependencyConfig,
};
use crate::spec_parser::SpecParser;
use crate::target_parser::parse_targets_file;
use crate::wafbench::WafBenchLoader;
use mockforge_openapi::multi_spec::{
    load_specs_from_directory, load_specs_from_files, merge_specs, ConflictStrategy,
};
use mockforge_openapi::spec::OpenApiSpec;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Parse a list of `Key:Value` header strings into a `HashMap`.
///
/// Each element is one header in `Key:Value` form, supplied via a repeated
/// `--headers` flag (`--headers "A:1" --headers "B:2"`). One header per flag
/// means header VALUES may freely contain commas (#761) -- e.g. a Cookie value
/// like `expires=Thu, 01 Jan 2099` is preserved intact, because we no longer
/// split on commas. Empty elements are skipped so a stray flag is harmless.
pub fn parse_header_string(inputs: &[String]) -> Result<HashMap<String, String>> {
    let mut headers = HashMap::new();

    for pair in inputs {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let parts: Vec<&str> = pair.splitn(2, ':').collect();
        if parts.len() != 2 {
            return Err(BenchError::Other(format!(
                "Invalid header format: '{}'. Expected 'Key:Value'",
                pair
            )));
        }
        headers.insert(parts[0].trim().to_string(), parts[1].trim().to_string());
    }

    Ok(headers)
}

/// Printed whenever `--conformance` is in play (#980).
///
/// Conformance is a functional correctness check: 1 VU, 1 iteration per
/// endpoint, iteration count driven by the spec's endpoints. Every load-shaping
/// flag is discarded.
///
/// Two things this has to say, because the earlier wording said neither and a
/// user acted on the gap (#79 round 64 follow-up):
///
/// 1. `--rps` is ignored too. `target_rps` is never read on the conformance
///    path, but the old message named only `--vus` and `-d`, so anyone tuning
///    throughput got no signal.
/// 2. `--conformance` REPLACES the load run, it does not run alongside it.
///    `BenchCommand::execute` returns into the conformance path before the load
///    path is reached, so a command carrying a full set of load flags produces
///    `k6-conformance.js` and no `k6-script.js`, with no load traffic at all.
///
/// Shared by the single-target and multi-target conformance paths so the two
/// cannot drift; `conformance_advisory_names_every_discarded_flag` guards it.
const CONFORMANCE_REPLACES_LOAD_ADVISORY: &str =
    "Conformance mode REPLACES the load run: 1 VU, 1 iteration per endpoint. \
     --vus, --rps and -d are ignored here. Run bench a second time without \
     --conformance if you also want a load test. To send more traffic from a \
     custom-check file, use `chain_iterations` / `repeat` in the YAML, or pass \
     --conformance-custom without --spec and give --vus, --rps or -d to run \
     it as a load test (#1788).";

/// `note` of `traffic-breakdown.json` (#79 (e), #1986).
const TRAFFIC_BREAKDOWN_NOTE: &str = "Plan, not k6 counters. unique_cases is the YAML case count (not traffic on the wire). effective_iterations_per_second is --iterations-per-sec as given, or --rps divided by requests_per_iteration (the requests one k6 iteration of the generated script sends). projected_per_second is unique_cases * effective_iterations_per_second; projected_over_run is projected_per_second * duration_secs. Both assume each k6 iteration sends every unique case. Whole numbers are exact; any other value is rounded to 2 decimal places. projected_* are null when neither --rps nor --iterations-per-sec is set.";

/// Effective iteration rate for the WAF traffic breakdown (#1986).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrafficProjectionRate {
    rate: crate::k6_gen::ArrivalRate,
    /// Requests one k6 iteration of the generated script sends (at least 1).
    requests_per_iteration: u64,
}

impl TrafficProjectionRate {
    /// `unique` × iterations/s × `secs` as an exact fraction `(num, den)`.
    fn projection(&self, unique: usize, secs: u64) -> (u128, u128) {
        let base = (unique as u128).saturating_mul(u128::from(secs));
        match self.rate {
            crate::k6_gen::ArrivalRate::RequestsPerSecond(r) => (
                base.saturating_mul(u128::from(r)),
                u128::from(self.requests_per_iteration.max(1)),
            ),
            crate::k6_gen::ArrivalRate::IterationsPerSecond(i) => {
                (base.saturating_mul(u128::from(i)), 1)
            }
        }
    }

    /// `"rps"` or `"iterations_per_sec"`: which flag was given.
    fn flag_key(&self) -> &'static str {
        match self.rate {
            crate::k6_gen::ArrivalRate::RequestsPerSecond(_) => "rps",
            crate::k6_gen::ArrivalRate::IterationsPerSecond(_) => "iterations_per_sec",
        }
    }

    /// Where the iteration rate comes from, e.g. `50 iterations/s from --rps
    /// 950 / 19 requests per iteration`.
    fn basis(&self) -> String {
        let (num, den) = self.projection(1, 1);
        let ips = exact_or_rounded_text(num, den);
        match self.rate {
            crate::k6_gen::ArrivalRate::RequestsPerSecond(r) => format!(
                "{ips} iterations/s from --rps {r} / {} requests per iteration",
                self.requests_per_iteration.max(1)
            ),
            crate::k6_gen::ArrivalRate::IterationsPerSecond(i) => {
                format!("{ips} iterations/s from --iterations-per-sec {i}")
            }
        }
    }
}

/// `num / den` as JSON: an integer when exact, otherwise rounded to 2
/// decimal places (the rule `TRAFFIC_BREAKDOWN_NOTE` states).
fn exact_or_rounded_json(num: u128, den: u128) -> serde_json::Value {
    let den = den.max(1);
    if num.is_multiple_of(den) {
        serde_json::json!(u64::try_from(num / den).unwrap_or(u64::MAX))
    } else {
        serde_json::json!(((num as f64 / den as f64) * 100.0).round() / 100.0)
    }
}

/// Text form of [`exact_or_rounded_json`].
fn exact_or_rounded_text(num: u128, den: u128) -> String {
    let den = den.max(1);
    if num.is_multiple_of(den) {
        (num / den).to_string()
    } else {
        format!("{:.2}", num as f64 / den as f64)
    }
}

/// Printed instead of the advisory above when a custom-check-only run switches
/// to load mode (#1788).
fn conformance_load_banner(
    plan: &crate::conformance::load::LoadPlan,
    backend: &str,
    vus_sized_from_rps: bool,
) -> String {
    // #1986: with --iterations-per-sec the request cap and an automatic pool
    // size depend on the pass size, which the executor fills in later.
    let workers = match (plan.iterations_per_sec, vus_sized_from_rps) {
        (Some(_), true) => {
            "workers sized from --iterations-per-sec x requests per pass (pass --vus to change)"
                .to_string()
        }
        (None, true) => {
            format!("{} concurrent worker(s) (sized from --rps; pass --vus to change)", plan.vus)
        }
        (_, false) => format!("{} concurrent worker(s)", plan.vus),
    };
    let rate = match (plan.iterations_per_sec, plan.rps) {
        (Some(ips), _) => format!(
            ", at {ips} passes/s over the check list (--iterations-per-sec; requests/s = {ips} x requests per pass)"
        ),
        (None, Some(r)) => format!(", capped at {r} requests/s"),
        (None, None) => String::new(),
    };
    format!(
        "Conformance load mode ({backend}): {workers} replay the custom check \
         list for {}s{rate}. Without --vus/--rps/--iterations-per-sec/-d this run is a single pass.",
        plan.duration.as_secs(),
    )
}

/// Checks that need exact wire bytes (header lists, `raw_path`) use the raw
/// client, which opens a new connection per request. Under load that is a
/// connection-rate test, so say so.
fn warn_if_wire_checks_under_load(
    executor: &crate::conformance::executor::NativeConformanceExecutor,
    load: bool,
) {
    let n = executor.wire_check_count();
    if load && n > 0 {
        TerminalReporter::print_warning(&format!(
            "{n} check(s) use the raw wire client (header lists, raw_path), which opens a new \
             connection for every request; under load they measure connection setup too."
        ));
    }
}

/// Say so when a rate-capped load run fell well short of its cap, because the
/// workers (or the target) could not keep up: more `--vus` may help.
fn warn_if_below_rps(report: &crate::conformance::report::ConformanceReport) {
    let Some(load) = report.load() else { return };
    let (Some(cap), Some(got)) = (load["rps_cap"].as_f64(), load["achieved_rps"].as_f64()) else {
        return;
    };
    if got < cap * 0.9 {
        TerminalReporter::print_warning(&format!(
            "Achieved {got:.1} requests/s against a cap of {cap:.0}: the {} worker(s) were \
             waiting on responses. Raise --vus to reach the rate.",
            load["vus"]
        ));
    }
}

/// Which load flags the user actually typed (clap defaults do not count), plus
/// the load-run export cap. Filled in by the CLI; `Default` means single pass
/// (#1788).
#[derive(Debug, Clone, Default)]
pub struct ConformanceLoadFlags {
    /// `--vus` was given on the command line.
    pub vus_explicit: bool,
    /// `-d` / `--duration` was given on the command line.
    pub duration_explicit: bool,
    /// `--export-requests-cap`; `None` uses the default (1000), `0` is unlimited.
    pub export_cap: Option<usize>,
}

/// Bench command configuration
pub struct BenchCommand {
    /// OpenAPI spec file(s) - can specify multiple
    pub spec: Vec<PathBuf>,
    /// Directory containing OpenAPI spec files (discovers .json, .yaml, .yml files)
    pub spec_dir: Option<PathBuf>,
    /// Conflict resolution strategy when merging multiple specs: "error" (default), "first", "last"
    pub merge_conflicts: String,
    /// Spec mode: "merge" (default) combines all specs, "sequential" runs them in order
    pub spec_mode: String,
    /// Dependency configuration file for cross-spec value passing (used with sequential mode)
    pub dependency_config: Option<PathBuf>,
    pub target: String,
    /// API base path prefix (e.g., "/api" or "/v2/api")
    /// If None, extracts from OpenAPI spec's servers URL
    pub base_path: Option<String>,
    pub duration: String,
    pub vus: u32,
    /// Target requests-per-second. When `Some(n)`, the generated k6 script
    /// switches to `constant-arrival-rate` executor at `n` RPS with `vus`
    /// pre-allocated. When `None`, uses the legacy `ramping-vus` executor
    /// where RPS is implicit (VUs × 1 req/sec from the script's `sleep(1)`).
    /// Issue #79 — Srikanth's round-3 reply.
    pub target_rps: Option<u32>,
    /// Target k6 iterations per second (`--iterations-per-sec` / `--ips`).
    /// One iteration sends every operation of the script once. Mutually
    /// exclusive with `target_rps`. Issue #1986.
    pub target_ips: Option<u32>,
    /// When true, every k6 request opens a new TCP/TLS connection
    /// (`noConnectionReuse: true` and `--no-vu-connection-reuse`). Lets users
    /// drive a high connections-per-second rate to exercise connection-limit
    /// chaos and observe TCP-level fault injection. Issue #79.
    pub no_keep_alive: bool,
    pub scenario: String,
    pub operations: Option<String>,
    /// Exclude operations from testing (comma-separated)
    ///
    /// Supports "METHOD /path" or just "METHOD" to exclude all operations of that type.
    pub exclude_operations: Option<String>,
    pub auth: Option<String>,
    /// Additional headers, one `Key:Value` per entry (repeated `--headers` flag).
    /// One header per entry so values may contain commas (#761).
    pub headers: Vec<String>,
    pub output: PathBuf,
    pub generate_only: bool,
    pub script_output: Option<PathBuf>,
    pub threshold_percentile: String,
    pub threshold_ms: u64,
    pub max_error_rate: f64,
    /// Round 62 (#79) — emit the k6 `abortOnFail` memory safety valve. Default
    /// true (round-60 behaviour). `--no-abort-on-error` sets this false so a
    /// stress run against a high-rejection WAF/proxy runs its full duration
    /// instead of aborting when the error rate crosses `abort_on_error_rate`.
    pub abort_on_error: bool,
    /// Round 62 (#79) — failure-rate threshold (0.0-1.0) for the abort valve.
    /// Default 0.95. Tunable via `--abort-on-error-rate`; ignored when
    /// `abort_on_error` is false.
    pub abort_on_error_rate: f64,
    /// Round 65 (#79) — per-op Trend/Rate metrics in the rendered k6 script.
    /// `None` = auto (off when ops >= 500 or duration >= 1h). `Some(true)` /
    /// `Some(false)` from `--per-op-metrics` / `--no-per-op-metrics`.
    pub per_op_metrics: Option<bool>,
    pub verbose: bool,
    pub skip_tls_verify: bool,
    /// When true, set `Transfer-Encoding: chunked` on every k6 request body so
    /// the server experiences chunked-encoded traffic. See
    /// `K6ScriptTemplateData::chunked_request_bodies` for caveats — k6's Go
    /// transport may still send Content-Length in some cases.
    pub chunked_request_bodies: bool,
    /// Optional file containing multiple targets
    pub targets_file: Option<PathBuf>,
    /// Maximum number of parallel executions (for multi-target mode)
    pub max_concurrency: Option<u32>,
    /// Round 66 (#79) — multi-target only. Re-run the full target list until
    /// this wall-clock duration elapses. Pair with a short `--duration` (the
    /// per-batch k6 run) so every target keeps getting traffic without one
    /// batch holding the box for the whole longevity window.
    pub repeat_until: Option<String>,
    /// Round 66 (#79) — multi-target only. Re-run the full target list this
    /// many times. Combines with `--repeat-until` (stop at whichever hits
    /// first). `None` means a single pass unless `--repeat-until` is set.
    pub rounds: Option<u32>,
    /// Results format: "per-target", "aggregated", or "both"
    pub results_format: String,
    /// Optional file containing parameter value overrides (JSON or YAML)
    ///
    /// Allows users to provide custom values for path parameters, query parameters,
    /// headers, and request bodies instead of auto-generated placeholder values.
    pub params_file: Option<PathBuf>,

    // === CRUD Flow Options ===
    /// Enable CRUD flow mode
    pub crud_flow: bool,
    /// Custom CRUD flow configuration file
    pub flow_config: Option<PathBuf>,
    /// Fields to extract from responses
    pub extract_fields: Option<String>,

    // === Parallel Execution Options ===
    /// Number of resources to create in parallel
    pub parallel_create: Option<u32>,

    // === Data-Driven Testing Options ===
    /// Test data file (CSV or JSON)
    pub data_file: Option<PathBuf>,
    /// Data distribution strategy
    pub data_distribution: String,
    /// Data column to field mappings
    pub data_mappings: Option<String>,
    /// Enable per-URI control mode (each row specifies method, uri, body, etc.)
    pub per_uri_control: bool,

    // === Invalid Data Testing Options ===
    /// Percentage of requests with invalid data
    pub error_rate: Option<f64>,
    /// Types of invalid data to generate
    pub error_types: Option<String>,

    // === Security Testing Options ===
    /// Enable security testing
    pub security_test: bool,
    /// Custom security payloads file
    pub security_payloads: Option<PathBuf>,
    /// Security test categories
    pub security_categories: Option<String>,
    /// Fields to target for security injection
    pub security_target_fields: Option<String>,

    // === WAFBench Integration ===
    /// WAFBench test directory or glob pattern for loading CRS attack patterns
    pub wafbench_dir: Option<String>,
    /// Cycle through ALL WAFBench payloads instead of random sampling
    pub wafbench_cycle_all: bool,
    /// Send traffic cases exactly as written instead of extracting an attack
    /// payload from them (#994). See the CLI flag docs for why this exists.
    pub wafbench_verbatim: bool,

    // === OpenAPI 3.0.0 Conformance Testing ===
    /// Enable conformance testing mode
    pub conformance: bool,
    /// API key for conformance security tests
    pub conformance_api_key: Option<String>,
    /// Basic auth credentials for conformance security tests (user:pass)
    pub conformance_basic_auth: Option<String>,
    /// Conformance report output file
    pub conformance_report: PathBuf,
    /// Conformance categories to test (comma-separated, e.g. "parameters,security")
    pub conformance_categories: Option<String>,
    /// Conformance report format: "json" or "sarif"
    pub conformance_report_format: String,
    /// Custom headers to inject into every conformance request (for authentication).
    /// Each entry is "Header-Name: value" format.
    pub conformance_headers: Vec<String>,
    /// When true, test ALL operations for method/response/body categories
    /// instead of just one representative per feature check.
    pub conformance_all_operations: bool,
    /// Optional YAML file with custom conformance checks
    pub conformance_custom: Option<PathBuf>,
    /// #1951 - generated URI/parameter range requests, run as custom
    /// conformance checks (`--uri-start/--uri-end/--param-start/--param-end`).
    pub param_matrix: Option<crate::conformance::param_matrix::ParamMatrix>,
    /// Delay in milliseconds between consecutive conformance requests.
    /// Useful when testing against rate-limited APIs.
    pub conformance_delay_ms: u64,
    /// Use k6 for conformance test execution instead of the native Rust executor
    pub use_k6: bool,
    /// Regex filter for custom conformance checks — only checks whose name or
    /// path matches the pattern are included. Example: "wafcrs|ssl" to test
    /// only checks with "wafcrs" or "ssl" in the name/path.
    pub conformance_custom_filter: Option<String>,
    /// Compare WAF outcomes with a CRS version from the reference file.
    pub crs: Option<String>,
    /// Optional CRS reference JSON path. Defaults to `tools/crs-reference.json` beside checks.
    pub crs_reference: Option<PathBuf>,
    /// Optional prior conformance JSON report to diff against.
    pub baseline: Option<PathBuf>,
    /// When true, export all request/response pairs to
    /// `conformance-requests.json` in the output directory.
    pub export_requests: bool,
    /// Which of `--vus` / `-d` were explicit, and the load-run export cap (#1788).
    pub conformance_load: ConformanceLoadFlags,
    /// When true, validate each request against the OpenAPI spec and report
    /// violations to `conformance-request-violations.json`.
    pub validate_requests: bool,
    /// Issue #79 round 13 (4) — when true, replace the standard
    /// conformance run with a positive + per-category negative
    /// self-test driver. Verifies that the server actually rejects
    /// the negatives with 4xx (i.e. its validator is wired correctly).
    /// Useful to confirm the round-13 (3) validator-bypass fix took
    /// effect against the user's spec.
    pub conformance_self_test: bool,
    /// Round 23 (c-iii) — when true, capture every self-test probe's
    /// full request/response to `conformance-self-test-requests.jsonl`.
    /// No effect outside `--conformance-self-test`.
    pub conformance_self_test_capture: bool,
    /// Round 25 (21.3 / a2 / a3) — when true, validate every probe's
    /// response body against the spec's response schema for the actual
    /// status returned. Requires `--conformance-self-test-capture`
    /// because validation reads the captured body. No effect outside
    /// `--conformance-self-test`.
    pub validate_response_schemas: bool,
    /// Round 47 (#79) — repeat the full self-test probe matrix this
    /// many times in sequence. Defaults to 1. Combines with
    /// `--conformance-delay` to keep a steady probe rate for network-
    /// failure simulation.
    pub conformance_self_test_iterations: u32,
    /// Round 47 (#79) — alternative to iterations: keep firing the
    /// probe matrix until this duration elapses. Overrides
    /// `conformance_self_test_iterations` when present (iterations
    /// becomes the floor — at least one matrix is always fired).
    pub conformance_self_test_duration: Option<String>,

    /// Round 18.5 — local source IPs to bind self-test requests to.
    /// Each entry must be a valid `IpAddr` and already assigned to
    /// an interface on the host. Operations round-robin through the
    /// pool. Empty → one default client.
    pub source_ips: Vec<String>,
    /// Round 18.5 — fake source IPs to advertise via forwarded-IP
    /// headers (rotated per operation). Used for GEODB testing
    /// where the destination reads the IP from a header.
    pub geo_source_ips: Vec<String>,
    /// Round 18.5 — which forwarded-IP header(s) to populate when
    /// `geo_source_ips` is non-empty. Empty → default 3-header set
    /// (X-Forwarded-For, True-Client-IP, CF-Connecting-IP).
    pub geo_source_headers: Vec<String>,

    /// Round 21.1 — cap the HTML conformance report's missed-negative
    /// drill-down at N rows. `Some(0)` means no cap; `None` keeps the
    /// default of 200. The JSON report always carries the full set
    /// regardless of this knob — it only controls what the HTML drill
    /// view shows so a 50 000-violation run doesn't produce a 5 MB
    /// browser-choking HTML file by default.
    pub report_missed_cap: Option<u32>,

    /// What `--conformance-fail-on` makes a conformance self-test run fail
    /// for. `Off` keeps the behaviour the self-test always had: report,
    /// and succeed. A gate that is on fails the run, and refuses to pass
    /// when the run cannot judge the target.
    pub conformance_fail_on: crate::conformance::self_test::SelfTestGate,

    /// Round 57 (#79) — when true, run k6 load with
    /// `K6_DISCARD_RESPONSE_BODIES=true` so it does not buffer response bodies
    /// in memory. Exposes the r56 env var as a first-class flag for scale /
    /// stress runs. Only affects the plain (status-only) load paths; the
    /// conformance / self-test / CRUD-extraction paths that read the body
    /// ignore it. Multi-target load already discards by default (r56).
    pub discard_response_bodies: bool,

    /// Round 61 (#79) — k6 DNS resolution policy (`preferIPv6`, `onlyIPv6`,
    /// `preferIPv4`, `onlyIPv4`, `any`). `None` → k6 default (`preferIPv4`).
    /// Passed to k6 as `--dns "policy=<value>"`. Lets a GEODB IPv6 test pin
    /// hostname targets to their AAAA record while keeping the hostname on the
    /// wire (Srikanth's WAF routes by Host/SNI, so the target must be a name).
    pub dns_policy: Option<String>,

    /// Round 67 (#79) — suppress per-run k6 artifacts: `k6-output.log` plus
    /// the automatic debug sidecars (`conformance-failure-details.json`,
    /// `conformance-network-events.json`), and stop buffering k6's whole
    /// output in memory. Srikanth's 24–48h `--repeat-until` campaigns wrote
    /// a full k6 dump per round × target and filled the disk. `summary.json`
    /// (results parsing) and an explicit `--export-requests` dump are
    /// unaffected.
    pub no_k6_logs: bool,

    /// Round 67 (#79) — campaign mode only (`--repeat-until` / `--rounds`):
    /// keep only the newest N `round_*` directories and prune older ones
    /// after each round (log rotation). Per-round stats survive in
    /// `campaign.jsonl` and `round-summaries/` at the base output dir.
    /// `Some(0)` keeps only the campaign-level stats.
    pub keep_rounds: Option<u32>,

    // === OWASP API Security Top 10 Testing ===
    /// Enable OWASP API Security Top 10 testing mode
    pub owasp_api_top10: bool,
    /// OWASP API categories to test (comma-separated)
    pub owasp_categories: Option<String>,
    /// Authorization header name for OWASP auth tests
    pub owasp_auth_header: String,
    /// Valid authorization token for OWASP baseline requests
    pub owasp_auth_token: Option<String>,
    /// File containing admin/privileged paths to test
    pub owasp_admin_paths: Option<PathBuf>,
    /// Fields containing resource IDs for BOLA testing
    pub owasp_id_fields: Option<String>,
    /// OWASP report output file
    pub owasp_report: Option<PathBuf>,
    /// OWASP report format (json, sarif)
    pub owasp_report_format: String,
    /// Number of iterations per VU for OWASP tests (default: 1)
    pub owasp_iterations: u32,
}

/// Round 18.5 / 19 — parse a list of CLI IP strings. Each entry may be:
/// - a single IPv4/IPv6 (`10.0.0.5` / `2001:db8::1`)
/// - a comma-separated list (`10.0.0.5,10.0.0.6,2001:db8::1`)
/// - a CIDR range (`10.0.0.0/29` expands to 8 hosts;
///   `2001:db8::/126` expands to 4 IPv6 hosts)
///
/// CIDR ranges are capped at `MAX_CIDR_EXPANSION` (256) host
/// addresses to avoid OOM'ing on `/8` typos. The cap is generous
/// for GEODB testing (you want 20–100 IPs, not 10M) and the warning
/// names the cap so it's debuggable.
///
/// Malformed entries log a warning and are dropped; the bench
/// continues with whatever resolved cleanly.
fn parse_ip_list(raw: &[String], flag_name: &str) -> Vec<std::net::IpAddr> {
    use std::net::IpAddr;
    const MAX_CIDR_EXPANSION: usize = 256;
    let mut out = Vec::new();
    for entry in raw {
        for piece in entry.split(',') {
            let s = piece.trim();
            if s.is_empty() {
                continue;
            }
            // CIDR form: `ip/prefix`
            if let Some((addr_part, prefix_part)) = s.split_once('/') {
                let prefix: u32 = match prefix_part.parse() {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(target: "mockforge::bench", "ignoring --{flag_name} '{s}': bad CIDR prefix: {e}");
                        continue;
                    }
                };
                let net_addr: IpAddr = match addr_part.parse() {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!(target: "mockforge::bench", "ignoring --{flag_name} '{s}': bad CIDR address: {e}");
                        continue;
                    }
                };
                expand_cidr(net_addr, prefix, MAX_CIDR_EXPANSION, flag_name, s, &mut out);
                continue;
            }
            // Round 22.4 — range form: `start-end` (Srikanth (h)).
            // Lets users specify non-power-of-2 ranges without
            // finding a clean prefix. IPv4 only for now (the most
            // common case); IPv6 ranges with `:` collide with the
            // address literal so they'd need a different separator.
            if let Some((start_str, end_str)) = s.split_once('-') {
                let start_s = start_str.trim();
                let end_s = end_str.trim();
                // Reject ambiguous IPv6 ranges (contain `:`) so we
                // don't accidentally parse `2001:db8::1-2001:db8::5`
                // as a half address.
                if start_s.contains(':') || end_s.contains(':') {
                    tracing::warn!(target: "mockforge::bench", "--{flag_name} '{s}': IPv6 range syntax not supported (use CIDR like 2001:db8::/126 instead)");
                    continue;
                }
                let start: IpAddr = match start_s.parse() {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!(target: "mockforge::bench", "ignoring --{flag_name} '{s}': bad range start: {e}");
                        continue;
                    }
                };
                let end: IpAddr = match end_s.parse() {
                    Ok(a) => a,
                    Err(e) => {
                        tracing::warn!(target: "mockforge::bench", "ignoring --{flag_name} '{s}': bad range end: {e}");
                        continue;
                    }
                };
                expand_range(start, end, MAX_CIDR_EXPANSION, flag_name, s, &mut out);
                continue;
            }
            // Plain IP form
            match s.parse::<IpAddr>() {
                Ok(ip) => out.push(ip),
                Err(e) => {
                    tracing::warn!(target: "mockforge::bench", "ignoring malformed --{flag_name} value '{s}': {e}");
                }
            }
        }
    }
    out
}

/// Round 22.4 — expand an inclusive `start-end` IPv4 range to host
/// addresses, capped at `cap`. Returns silently on a backwards or
/// mixed-family range with a warning.
fn expand_range(
    start: std::net::IpAddr,
    end: std::net::IpAddr,
    cap: usize,
    flag_name: &str,
    raw: &str,
    out: &mut Vec<std::net::IpAddr>,
) {
    use std::net::{IpAddr, Ipv4Addr};
    let (start_v4, end_v4) = match (start, end) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (a, b),
        _ => {
            tracing::warn!(target: "mockforge::bench", "--{flag_name} '{raw}': range start/end must both be IPv4");
            return;
        }
    };
    let start_u32 = u32::from(start_v4);
    let end_u32 = u32::from(end_v4);
    if end_u32 < start_u32 {
        tracing::warn!(target: "mockforge::bench", "--{flag_name} '{raw}': range end {end_v4} is before start {start_v4}");
        return;
    }
    let total = (end_u32 - start_u32).saturating_add(1) as usize;
    let take = total.min(cap);
    if total > cap {
        tracing::warn!(target: "mockforge::bench", "--{flag_name} '{raw}': range has {total} addresses, capping at {cap}");
    }
    for i in 0..take as u32 {
        out.push(IpAddr::V4(Ipv4Addr::from(start_u32 + i)));
    }
}

/// Expand a CIDR (IPv4 or IPv6) into individual host IPs, appending
/// to `out`. Capped at `cap` to prevent runaway expansion on a `/8`
/// typo. When the cap kicks in we log a warning and skip the rest.
fn expand_cidr(
    net: std::net::IpAddr,
    prefix: u32,
    cap: usize,
    flag_name: &str,
    raw: &str,
    out: &mut Vec<std::net::IpAddr>,
) {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    match net {
        IpAddr::V4(ipv4) => {
            if prefix > 32 {
                tracing::warn!(target: "mockforge::bench", "ignoring --{flag_name} '{raw}': IPv4 prefix must be <= 32");
                return;
            }
            let total: u64 = 1u64 << (32 - prefix);
            let take = total.min(cap as u64) as u32;
            if total > cap as u64 {
                tracing::warn!(target: "mockforge::bench", "--{flag_name} '{raw}': CIDR has {total} addresses, capping at {cap}");
            }
            let mask: u32 = if prefix == 0 {
                0
            } else {
                !0u32 << (32 - prefix)
            };
            let net_u32 = u32::from(ipv4) & mask;
            for i in 0..take {
                out.push(IpAddr::V4(Ipv4Addr::from(net_u32.wrapping_add(i))));
            }
        }
        IpAddr::V6(ipv6) => {
            if prefix > 128 {
                tracing::warn!(target: "mockforge::bench", "ignoring --{flag_name} '{raw}': IPv6 prefix must be <= 128");
                return;
            }
            // Total addresses = 2^(128-prefix). Cap at u128::MAX
            // conceptually but since `cap` is small (256) we just
            // iterate up to cap.
            let mask: u128 = if prefix == 0 {
                0
            } else {
                !0u128 << (128 - prefix)
            };
            let net_u128 = u128::from(ipv6) & mask;
            let remaining_bits = 128 - prefix;
            // Compute total carefully — for prefix=0 this is 2^128
            // which overflows; we just clamp via take.
            let total_capped = if remaining_bits >= 64 {
                cap as u128
            } else {
                (1u128 << remaining_bits).min(cap as u128)
            };
            if remaining_bits < 128 && (1u128 << remaining_bits) > cap as u128 {
                tracing::warn!(target: "mockforge::bench", "--{flag_name} '{raw}': IPv6 CIDR exceeds {cap} addresses, capping");
            }
            for i in 0..total_capped {
                out.push(IpAddr::V6(Ipv6Addr::from(net_u128.wrapping_add(i))));
            }
        }
    }
}

impl BenchCommand {
    /// Whether the k6 script should carry the security payload-injection layer.
    ///
    /// This is the ONLY place the answer is computed. It used to be spelled out
    /// at four separate call sites, which is the #79 drift shape: the template
    /// gates `{{#if security_testing_enabled}}` on it, so any site that
    /// disagreed with another produced either dead code or a call to an
    /// undefined function.
    ///
    /// #997: `--wafbench-verbatim` turns it OFF. In verbatim mode
    /// `--wafbench-dir` supplies the REQUESTS, not a payload pool, so treating
    /// it as a pool made the injector append `&test=<payload>` to requests the
    /// user asked to be sent exactly as written. That corrupted the very cases
    /// under test and, worse, appended attack payloads to `expected: 200` cases,
    /// so a correctly-behaving WAF would block them and the run would report a
    /// failure the user did not write.
    pub fn security_testing_enabled(&self) -> bool {
        if self.wafbench_verbatim {
            return false;
        }
        self.security_test || self.wafbench_dir.is_some()
    }

    /// Load and merge specs from --spec files and --spec-dir
    pub async fn load_and_merge_specs(&self) -> Result<OpenApiSpec> {
        let mut all_specs: Vec<(PathBuf, OpenApiSpec)> = Vec::new();

        // Load specs from --spec flags
        if !self.spec.is_empty() {
            let specs = load_specs_from_files(self.spec.clone())
                .await
                .map_err(|e| BenchError::Other(format!("Failed to load spec files: {}", e)))?;
            all_specs.extend(specs);
        }

        // Load specs from --spec-dir if provided
        if let Some(spec_dir) = &self.spec_dir {
            let dir_specs = load_specs_from_directory(spec_dir).await.map_err(|e| {
                BenchError::Other(format!("Failed to load specs from directory: {}", e))
            })?;
            all_specs.extend(dir_specs);
        }

        if all_specs.is_empty() {
            return Err(BenchError::Other(
                "No spec files provided. Use --spec or --spec-dir.".to_string(),
            ));
        }

        // If only one spec, return it directly (extract just the OpenApiSpec)
        if all_specs.len() == 1 {
            // Safe to unwrap because we just checked len() == 1
            return Ok(all_specs.into_iter().next().expect("checked len() == 1 above").1);
        }

        // Merge multiple specs
        let conflict_strategy = match self.merge_conflicts.as_str() {
            "first" => ConflictStrategy::First,
            "last" => ConflictStrategy::Last,
            _ => ConflictStrategy::Error,
        };

        merge_specs(all_specs, conflict_strategy)
            .map_err(|e| BenchError::Other(format!("Failed to merge specs: {}", e)))
    }

    /// Get a display name for the spec(s)
    fn get_spec_display_name(&self) -> String {
        if self.spec.len() == 1 {
            self.spec[0].to_string_lossy().to_string()
        } else if !self.spec.is_empty() {
            format!("{} spec files", self.spec.len())
        } else if let Some(dir) = &self.spec_dir {
            format!("specs from {}", dir.display())
        } else {
            "no specs".to_string()
        }
    }

    /// Round 29 — capacity advisory. Counts the targets-file entries
    /// (or 1 for single-target), multiplies by VUs and configured RPS,
    /// and prints a warning when the product exceeds rule-of-thumb
    /// limits a single client can handle. The detailed sizing table
    /// lives in `book/src/reference/bench-capacity-sizing.md`; this
    /// just nudges the user toward it before they hang their VM.
    async fn advise_capacity(&self) {
        if let Some(msg) = self.capacity_advisory().await {
            TerminalReporter::print_warning(&msg);
        }
    }

    /// The capacity advisory text, or `None` below the threshold. With
    /// `--iterations-per-sec` the request rate is the iteration rate times
    /// the requests one iteration sends, so the spec (or traffic file) is
    /// read to count them, only when the advisory is printed (#1986).
    async fn capacity_advisory(&self) -> Option<String> {
        let target_count = self
            .targets_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.as_array().map(|a| a.len()))
            .unwrap_or(1);
        let vus = self.vus.max(1);
        // 50 targets × 5 VUs = 250 is roughly where Srikanth's 15GB
        // client started hanging on a 10 MB spec. Surface a warning
        // well before that.
        let load_product = target_count * vus as usize;
        if load_product < 150 {
            return None;
        }
        let targets = target_count.max(1) as u64;
        let rps_total = match self.arrival_rate().ok().flatten() {
            None => "0".to_string(),
            Some(crate::k6_gen::ArrivalRate::RequestsPerSecond(r)) => {
                u64::from(r).saturating_mul(targets).to_string()
            }
            Some(rate @ crate::k6_gen::ArrivalRate::IterationsPerSecond(i)) => {
                match self.planned_requests_per_iteration().await {
                    Some(n) => rate.requests_per_second(n).saturating_mul(targets).to_string(),
                    None => format!("{i} iterations/s × requests per iteration, per target"),
                }
            }
        };
        let est_ram_gb =
            (vus as usize * 50) / 1024 + (target_count * 10 * 2) / 1024 + target_count / 2;
        let est_cores = ((vus as usize) / 50).max(2);
        Some(format!(
            "Capacity advisory: targets={target_count}, VUs={vus}, RPS-total≈{rps_total}. \
             Single-client estimate: ~{est_cores} CPU cores, ~{est_ram_gb} GB RAM. \
             If your machine is below that, expect OOM hangs partway through the run. \
             See https://docs.mockforge.dev/reference/bench-capacity-sizing.html \
             for the sizing table and sharding guide."
        ))
    }

    /// Requests one k6 iteration of this run's script will send, read the
    /// way the run reads its inputs: traffic cases under
    /// `--wafbench-verbatim`, CRUD steps under `--crud-flow`, otherwise the
    /// spec operations left after `--operations` / `--exclude-operations`.
    /// `None` if the inputs can't be read here (the run reports that error).
    async fn planned_requests_per_iteration(&self) -> Option<u64> {
        if self.wafbench_verbatim {
            let mut loader = WafBenchLoader::new();
            loader.load_from_pattern(self.wafbench_dir.as_ref()?).ok()?;
            let cases = crate::wafbench::traffic_cases_to_templates(loader.test_cases()).len();
            return Some(cases.max(1) as u64);
        }
        let parser = SpecParser::from_spec(self.load_and_merge_specs().await.ok()?);
        if self.crud_flow {
            let config = self.build_crud_flow_config().unwrap_or_default();
            let flows = if config.flows.is_empty() {
                CrudFlowDetector::detect_flows(&parser.get_operations())
            } else {
                config.flows
            };
            return Some(Self::crud_requests_per_iteration(&flows));
        }
        let (operations, _) = self.selected_operations(&parser).ok()?;
        Some(operations.len().max(1) as u64)
    }

    /// Spec operations after `--operations` and `--exclude-operations`, and
    /// how many the exclusion removed.
    fn selected_operations(
        &self,
        parser: &SpecParser,
    ) -> Result<(Vec<crate::spec_parser::ApiOperation>, usize)> {
        let mut operations = if let Some(filter) = &self.operations {
            parser.filter_operations(filter)?
        } else {
            parser.get_operations()
        };
        let mut excluded_count = 0;
        if let Some(exclude) = &self.exclude_operations {
            let before_count = operations.len();
            operations = parser.exclude_operations(operations, exclude)?;
            excluded_count = before_count - operations.len();
        }
        Ok((operations, excluded_count))
    }

    /// Execute the bench command
    /// #1951 - the generated URI/parameter ranges run only through the
    /// native single-target conformance executor, as a custom-check-only run.
    fn check_param_matrix_mode(&self) -> Result<()> {
        let Some(matrix) = &self.param_matrix else {
            return Ok(());
        };
        let conflict = if !self.conformance {
            Some("it needs --conformance")
        } else if self.use_k6 {
            Some("it runs on the native executor, not --use-k6")
        } else if self.targets_file.is_some() {
            Some("it does not support --targets-file")
        } else if self.conformance_self_test {
            Some("it cannot be combined with --conformance-self-test")
        } else if !self.spec.is_empty() || self.spec_dir.is_some() {
            Some("it replaces the spec-driven checks; drop --spec/--spec-dir")
        } else {
            None
        };
        if let Some(reason) = conflict {
            return Err(BenchError::Other(format!("--uri-start/--uri-end: {reason}")));
        }
        TerminalReporter::print_progress(&format!(
            "Generated ranges: {} requests to /waf-fp/uri{}..uri{}, parameters p{}..p{} each",
            matrix.request_count(),
            matrix.uri_start,
            matrix.uri_end,
            matrix.param_start,
            matrix.param_end
        ));
        Ok(())
    }

    /// The `constant-arrival-rate` target from `--rps` / `--iterations-per-sec`
    /// (#1948, #1986). `None` keeps the `ramping-vus` executor.
    pub fn arrival_rate(&self) -> Result<Option<crate::k6_gen::ArrivalRate>> {
        crate::k6_gen::ArrivalRate::from_flags(self.target_rps, self.target_ips)
            .map_err(BenchError::Other)
    }

    /// Requests one CRUD-flow iteration sends: every flow once, one request
    /// per step (#1986).
    fn crud_requests_per_iteration(flows: &[crate::crud_flow::CrudFlow]) -> u64 {
        flows.iter().map(|f| f.steps.len() as u64).sum::<u64>().max(1)
    }

    /// Arrival-rate keys for `k6_crud_flow.hbs` (#1986): `arrival_rate`,
    /// `arrival_time_unit_secs` and `arrival_rate_note`. One CRUD iteration
    /// runs every flow once and each step sends one request, so the requests
    /// per iteration are the total step count.
    fn crud_flow_rate_data(
        &self,
        flows: &[crate::crud_flow::CrudFlow],
    ) -> Result<(Option<u32>, u64, String)> {
        let requests_per_iteration = Self::crud_requests_per_iteration(flows);
        Ok(match self.arrival_rate()? {
            Some(rate) => {
                let (k6_rate, time_unit) = rate.k6_rate(requests_per_iteration);
                TerminalReporter::print_progress(&rate.summary(requests_per_iteration));
                (
                    Some(k6_rate),
                    time_unit,
                    crate::k6_gen::arrival_rate_note(rate, requests_per_iteration),
                )
            }
            None => (None, 1, String::new()),
        })
    }

    /// Pre-flight VU sufficiency check for an open-model run (#79, #1948,
    /// #1986). Probes the target, then prints [`Self::vu_sufficiency_message`].
    async fn warn_if_vus_insufficient(&self, rate: crate::k6_gen::ArrivalRate, num_ops: u32) {
        let probe =
            crate::preflight::probe_target_latency(&self.target, 3, self.skip_tls_verify).await;
        match self.vu_sufficiency_message(rate, num_ops, probe.as_ref()) {
            Some((true, msg)) => TerminalReporter::print_warning(&msg),
            Some((false, msg)) => TerminalReporter::print_progress(&msg),
            None => {}
        }
    }

    /// The VU sufficiency verdict for either rate flag: `(is_warning, text)`,
    /// or `None` when there is nothing to say (enough VUs, no probe). The VU
    /// need is iterations/s × ops × latency, which is requests/s × latency,
    /// so it is computed from the iteration rate in both modes.
    fn vu_sufficiency_message(
        &self,
        rate: crate::k6_gen::ArrivalRate,
        num_ops: u32,
        probe: Option<&crate::preflight::ProbeResult>,
    ) -> Option<(bool, String)> {
        let iteration_rate = rate.iterations_per_second(u64::from(num_ops));
        let (required_vus, basis) = match probe {
            Some(p) => (
                p.required_vus(iteration_rate, num_ops),
                format!("avg {:.1}ms (measured)", p.avg_latency.as_secs_f64() * 1000.0),
            ),
            None => {
                // Static fallback: ~100ms heuristic × num_ops per iteration.
                let fallback = (iteration_rate as u64)
                    .saturating_mul(num_ops.max(1) as u64)
                    .div_ceil(10)
                    .min(u32::MAX as u64) as u32;
                (fallback, "~100ms (default — probe failed)".to_string())
            }
        };

        if self.vus < required_vus {
            // Round 10 (#79): Srikanth's 11422-op spec at --rps 100 produced
            // a recommendation of ~10,740 VUs, which is absurd in practice.
            // When the recommendation goes super-linear, the real fix is to
            // reduce the workload (use --operations filter), not bump VUs.
            // Cap the suggestion at 1000 and steer the user toward filtering.
            const VU_RECOMMENDATION_CAP: u32 = 1000;
            let recommendation = required_vus.max(self.vus + 1);
            if recommendation > VU_RECOMMENDATION_CAP {
                Some((
                    true,
                    format!(
                        "Workload is very large: {} iterations/s × {} ops/iteration × {} \
                         baseline ⇒ ~{} VUs needed end-to-end, far beyond what's \
                         practical to drive. Two ways to fix:\n  1. Reduce \
                         operations per iteration with `--operations 'pattern,…'` \
                         (or `--exclude-operations`) to focus the bench on a \
                         representative subset.\n  2. Drop `{}` and use \
                         `--vus {}` alone — closed-model load runs as fast as \
                         the VU pool allows, bounded by latency, with no per-\
                         iteration deadline. Expect 1-iteration coverage of ~{} \
                         operations in {}s.",
                        iteration_rate,
                        num_ops,
                        basis,
                        recommendation,
                        rate.flag(),
                        self.vus.max(5),
                        num_ops,
                        Self::parse_duration(&self.duration).unwrap_or(0),
                    ),
                ))
            } else {
                Some((
                    true,
                    format!(
                        "--vus {} may be insufficient for {} {} ({} requests/s, {} \
                         ops/iteration, baseline latency {}). Each VU sends one request \
                         at a time, so required ≈ requests/s × latency_secs VUs. Bump \
                         --vus to ~{} if you see \"Insufficient VUs\" warnings.",
                        self.vus,
                        rate.flag(),
                        rate.value(),
                        rate.requests_per_second(u64::from(num_ops)),
                        num_ops,
                        basis,
                        recommendation,
                    ),
                ))
            }
        } else if probe.is_some() {
            Some((
                false,
                format!(
                    "Pre-flight probe: target latency {}, {} ops/iteration — --vus {} \
                     is sufficient for {} {}",
                    basis,
                    num_ops,
                    self.vus,
                    rate.flag(),
                    rate.value(),
                ),
            ))
        } else {
            None
        }
    }

    pub async fn execute(&self) -> Result<()> {
        // Round 23 — Srikanth flagged that k6 _does_ support per-VU source
        // IPs via `--local-ips` (the round-22 warning that said otherwise
        // was wrong). The k6 path now forwards `--source-ip` straight to
        // `k6 run --local-ips`, so the only case worth flagging is the
        // self-test+k6 combo: self-test returns before k6 ever launches,
        // so `--use-k6` on that command is a no-op.
        if self.conformance_self_test && self.use_k6 {
            TerminalReporter::print_warning(
                "--use-k6 has no effect with --conformance-self-test: the self-test driver runs and returns before k6 is invoked. Drop one or the other depending on whether you want the spec-driven self-test or a k6 bench run.",
            );
        }

        // Round 29 — Srikanth's "5 VUs against 50 targets hung the VM"
        // report. Print an up-front capacity advisory so the user knows
        // BEFORE the run starts that their config exceeds what one
        // client can comfortably handle. Pure heuristic; rules of
        // thumb live in book/src/reference/bench-capacity-sizing.md.
        self.advise_capacity().await;
        self.check_param_matrix_mode()?;

        // Check if we're in multi-target mode
        if let Some(targets_file) = &self.targets_file {
            // Round 48 (#79) — Srikanth on 0.3.192: --conformance-self-test
            // with --targets-file silently ignored both the self-test
            // driver AND the round-47 iterations/duration knobs because
            // the dispatch above returned into `execute_multi_target_conformance`
            // which runs the regular k6 conformance flow. Now route to
            // a dedicated multi-target self-test path that runs the
            // self-test driver against EACH target with the same
            // iteration/duration loop the single-target path got in r47.
            if self.conformance && self.conformance_self_test {
                return self.execute_multi_target_self_test(targets_file).await;
            }
            if self.conformance {
                return self.execute_multi_target_conformance(targets_file).await;
            }
            return self.execute_multi_target(targets_file).await;
        }

        // Check if we're in sequential spec mode (for dependency handling)
        if self.spec_mode == "sequential" && (self.spec.len() > 1 || self.spec_dir.is_some()) {
            return self.execute_sequential_specs().await;
        }

        // Single target mode (existing behavior)
        // Print header
        TerminalReporter::print_header(
            &self.get_spec_display_name(),
            &self.target,
            0, // Will be updated later
            &self.scenario,
            Self::parse_duration(&self.duration)?,
        );

        // Conformance testing comes before the k6 check: its driver makes
        // its own requests and needs no k6, and its one k6-based path,
        // `--use-k6`, checks for k6 itself. Checking first made every
        // conformance run fail on a machine without k6, the self-test
        // included, so it could not be used as a CI gate there.
        if self.conformance {
            return self.execute_conformance_test().await;
        }

        // Validate k6 installation. `--generate-only` writes the script and
        // never runs k6, so it works without k6 installed (#1954).
        if !self.generate_only {
            if !K6Executor::is_k6_installed() {
                TerminalReporter::print_error("k6 is not installed");
                TerminalReporter::print_warning(
                    "Install k6 from: https://k6.io/docs/get-started/installation/",
                );
                return Err(BenchError::K6NotFound);
            }
            K6Executor::warn_if_pre_v1().await;
        }

        // Load and parse spec(s).
        //
        // #997: verbatim mode derives every request from the traffic file, so a
        // spec supplies nothing. Requiring one anyway forced users to pass an
        // unrelated file just to satisfy the check. It stays OPTIONAL rather
        // than ignored: a spec is still honoured for --base-path resolution.
        let spec_supplied = !self.spec.is_empty() || self.spec_dir.is_some();
        let merged_spec = if self.wafbench_verbatim && !spec_supplied {
            tracing::info!(
                target: "mockforge::bench",
                "--wafbench-verbatim without --spec: sending only the traffic file's requests"
            );
            OpenApiSpec {
                spec: Default::default(),
                file_path: None,
                raw_document: None,
            }
        } else {
            TerminalReporter::print_progress("Loading OpenAPI specification(s)...");
            self.load_and_merge_specs().await?
        };
        let parser = SpecParser::from_spec(merged_spec);
        if self.spec.len() > 1 || self.spec_dir.is_some() {
            TerminalReporter::print_success(&format!(
                "Loaded and merged {} specification(s)",
                self.spec.len() + self.spec_dir.as_ref().map(|_| 1).unwrap_or(0)
            ));
        } else {
            TerminalReporter::print_success("Specification loaded");
        }

        // Check for mock server integration
        let mock_config = self.build_mock_config().await;
        if mock_config.is_mock_server {
            TerminalReporter::print_progress("Mock server integration enabled");
        }

        // Check for CRUD flow mode
        if self.crud_flow {
            return self.execute_crud_flow(&parser).await;
        }

        // Check for OWASP API Top 10 testing mode
        if self.owasp_api_top10 {
            return self.execute_owasp_test(&parser).await;
        }

        // Get operations
        TerminalReporter::print_progress("Extracting API operations...");
        let (operations, excluded_count) = self.selected_operations(&parser)?;
        if let (Some(exclude), true) = (&self.exclude_operations, excluded_count > 0) {
            TerminalReporter::print_progress(&format!(
                "Excluded {} operations matching '{}'",
                excluded_count, exclude
            ));
        }

        // #997: in verbatim mode the spec is optional, so an empty operation set
        // is expected rather than an error — the traffic file supplies the
        // requests. Erroring here would make --wafbench-verbatim unusable
        // without an unrelated spec, which is the thing that check exists to
        // prevent in every OTHER mode.
        if operations.is_empty() && !self.wafbench_verbatim {
            return Err(BenchError::Other("No operations found in spec".to_string()));
        }

        TerminalReporter::print_success(&format!("Found {} operations", operations.len()));

        // Load parameter overrides if provided
        let param_overrides = if let Some(params_file) = &self.params_file {
            TerminalReporter::print_progress("Loading parameter overrides...");
            let overrides = ParameterOverrides::from_file(params_file)?;
            TerminalReporter::print_success(&format!(
                "Loaded parameter overrides ({} operation-specific, {} defaults)",
                overrides.operations.len(),
                if overrides.defaults.is_empty() { 0 } else { 1 }
            ));
            Some(overrides)
        } else {
            None
        };

        // Generate request templates
        TerminalReporter::print_progress("Generating request templates...");
        let templates: Vec<_> = operations
            .iter()
            .map(|op| {
                let op_overrides = param_overrides.as_ref().map(|po| {
                    po.get_for_operation(op.operation_id.as_deref(), &op.method, &op.path)
                });
                RequestGenerator::generate_template_with_overrides(op, op_overrides.as_ref())
            })
            .collect::<Result<Vec<_>>>()?;
        TerminalReporter::print_success("Request templates generated");

        // #994: verbatim mode replaces the spec-derived templates outright. The
        // spec still loads (it supplies base path and is often required by other
        // flags), but every request now comes from the traffic file, sent as
        // written. Anything else would silently mix fuzzed spec endpoints into a
        // run the user asked to be literal.
        let templates = if self.wafbench_verbatim {
            let verbatim = self.load_verbatim_templates()?;
            if verbatim.is_empty() {
                return Err(BenchError::Other(
                    "--wafbench-verbatim was set but no traffic cases were loaded. Check \
                     --wafbench-dir points at a file, directory or glob containing cases with \
                     a `request.uri`."
                        .to_string(),
                ));
            }
            TerminalReporter::print_success(&format!(
                "Verbatim mode: {} request(s) will be sent exactly as written (spec endpoints not used)",
                verbatim.len()
            ));
            verbatim
        } else {
            templates
        };

        // Parse headers
        let custom_headers = self.parse_headers()?;

        // Round 63 (#79): WAF `Connection` headers are hop-by-hop. HTTP/2
        // rejects them; keep the header and force HTTP/1.1 for k6.
        let force_http1 = crate::request_gen::should_force_k6_http1(
            self.wafbench_verbatim,
            &templates,
            &custom_headers,
        );

        // Resolve base path (CLI option takes priority over spec's servers URL)
        let base_path = self.resolve_base_path(&parser);
        if let Some(ref bp) = base_path {
            TerminalReporter::print_progress(&format!("Using base path: {}", bp));
        }

        // Generate k6 script
        TerminalReporter::print_progress("Generating k6 load test script...");
        let scenario =
            LoadScenario::from_str(&self.scenario).map_err(BenchError::InvalidScenario)?;

        let security_testing_enabled = self.security_testing_enabled();

        // Issue #79 round 6 follow-up — Srikanth reported k6 emitting
        // "Insufficient VUs, reached 5 active VUs and cannot initialize more"
        // when running `--rps 100 --vus 5`. With the `constant-arrival-rate`
        // executor, k6 needs roughly `rps × avg_request_seconds` VUs to keep
        // up; if `--vus` is too low it can't sustain the rate. Warn pre-flight
        // so users know to bump `--vus` rather than chase the warning.
        //
        // Round 8 (#79): the static 100ms heuristic was wrong for fast targets
        // (~2ms latency). Probe the actual target first to measure baseline
        // latency, then derive a more accurate sizing recommendation. Fall
        // back to the 100ms heuristic only when the probe can't reach the
        // target (auth-gated endpoints, strict WAFs, etc).
        //
        // #1948: --rps is requests/s. k6's constant-arrival-rate counts
        // iterations and every iteration runs all N operations, so the arrival
        // rate is ceil(rps / N) and the VU need is about rps × latency.
        // #1986: --iterations-per-sec sets the iteration rate directly; the
        // request rate is then ips × N. Both rates are printed either way.
        let num_ops = operations.len() as u32;
        if let Some(rate) = self.arrival_rate()? {
            TerminalReporter::print_progress(&rate.summary(u64::from(num_ops)));
            self.warn_if_vus_insufficient(rate, num_ops).await;
        }

        let k6_config = K6Config {
            target_url: self.target.clone(),
            base_path,
            scenario,
            duration_secs: Self::parse_duration(&self.duration)?,
            max_vus: self.vus,
            threshold_percentile: self.threshold_percentile.clone(),
            threshold_ms: self.threshold_ms,
            max_error_rate: self.max_error_rate,
            auth_header: self.auth.clone(),
            custom_headers,
            skip_tls_verify: self.skip_tls_verify,
            security_testing_enabled,
            chunked_request_bodies: self.chunked_request_bodies,
            arrival_rate: self.arrival_rate()?,
            no_keep_alive: self.no_keep_alive,
            // Round 22.3 — wire `--geo-source-ip` / `--geo-source-header`
            // through to the k6 generator so the rendered script
            // rotates the forwarded-IP headers per iteration. Pre-fix
            // these were Vec::new() and the script never set the
            // headers in bench mode.
            geo_source_ips: parse_ip_list(&self.geo_source_ips, "geo-source-ip")
                .into_iter()
                .map(|ip| ip.to_string())
                .collect(),
            geo_source_headers: if self.geo_source_headers.is_empty()
                && !self.geo_source_ips.is_empty()
            {
                crate::conformance::self_test::default_geo_source_headers()
            } else {
                self.geo_source_headers.clone()
            },
        };

        // Round 65 (#79) — collapse per-op metrics on huge / longevity runs
        // so k6 RSS stays bounded (Srikanth's 1750-op / 24h SIGKILL).
        let duration_secs = Self::parse_duration(&self.duration)?;
        let (per_op_metrics, per_op_warn) = crate::k6_gen::resolve_per_op_metrics(
            self.per_op_metrics,
            templates.len(),
            duration_secs,
        );
        if let Some(msg) = per_op_warn {
            TerminalReporter::print_warning(&msg);
        }

        // One k6 iteration sends one request per template (#1986); the WAF
        // traffic breakdown projects from the same count.
        let requests_per_iteration = templates.len().max(1) as u64;
        let generator = K6ScriptGenerator::new(k6_config, templates)
            .with_abort_valve(self.abort_on_error, self.abort_on_error_rate)
            .with_force_http1(force_http1)
            .with_raw_string_bodies(self.wafbench_verbatim)
            .with_per_op_metrics(per_op_metrics);
        let mut script = generator.generate()?;
        TerminalReporter::print_success("k6 script generated");

        // Check if any advanced features are enabled
        let has_advanced_features = self.data_file.is_some()
            || self.error_rate.is_some()
            || self.security_test
            || self.parallel_create.is_some()
            || self.wafbench_dir.is_some();

        // Enhance script with advanced features
        if has_advanced_features {
            script = self.generate_enhanced_script(&script, requests_per_iteration)?;
        }

        // Add mock server integration code
        if mock_config.is_mock_server {
            let setup_code = MockIntegrationGenerator::generate_setup(&mock_config);
            let teardown_code = MockIntegrationGenerator::generate_teardown(&mock_config);
            let helper_code = MockIntegrationGenerator::generate_vu_id_helper();

            // Insert mock server code after imports
            if let Some(import_end) = script.find("export const options") {
                script.insert_str(
                    import_end,
                    &format!(
                        "\n// === Mock Server Integration ===\n{}\n{}\n{}\n",
                        helper_code, setup_code, teardown_code
                    ),
                );
            }
        }

        // Validate the generated script
        TerminalReporter::print_progress("Validating k6 script...");
        let validation_errors = K6ScriptGenerator::validate_script(&script);
        if !validation_errors.is_empty() {
            TerminalReporter::print_error("Script validation failed");
            for error in &validation_errors {
                eprintln!("  {}", error);
            }
            return Err(BenchError::Other(format!(
                "Generated k6 script has {} validation error(s). Please check the output above.",
                validation_errors.len()
            )));
        }
        TerminalReporter::print_success("Script validation passed");

        // Write script to file
        let script_path = if let Some(output) = &self.script_output {
            output.clone()
        } else {
            self.output.join("k6-script.js")
        };

        if let Some(parent) = script_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&script_path, &script)?;
        TerminalReporter::print_success(&format!("Script written to: {}", script_path.display()));

        // If generate-only mode, exit here
        if self.generate_only {
            Self::print_k6_run_hint(&script_path, force_http1);
            return Ok(());
        }

        // Execute k6
        TerminalReporter::print_progress("Executing load test...");
        if force_http1 {
            TerminalReporter::print_progress(
                "Forcing HTTP/1.1 (GODEBUG=http2client=0): Connection headers are hop-by-hop and HTTP/2 rejects them. The header stays on the wire.",
            );
        }
        // Round 57 (#79) — `--discard-response-bodies` opts a single-target
        // load run into K6_DISCARD_RESPONSE_BODIES. Safe here: this is the
        // plain load path (status/latency only), not conformance/extraction.
        let executor = K6Executor::new()?
            .with_local_ips(self.source_ips.join(","))
            .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
            .with_discard_response_bodies(self.discard_response_bodies)
            .with_force_http1(force_http1)
            .with_capture_logs(!self.no_k6_logs);

        std::fs::create_dir_all(&self.output)?;

        let results = executor.execute(&script_path, Some(&self.output), self.verbose).await?;

        // Print results
        let duration_secs = Self::parse_duration(&self.duration)?;
        TerminalReporter::print_summary_full(
            &results,
            duration_secs,
            self.no_keep_alive,
            Some(num_ops),
        );

        self.reprint_traffic_file_breakdown();
        println!("\nResults saved to: {}", self.output.display());

        Ok(())
    }

    /// Execute multi-target bench testing
    async fn execute_multi_target(&self, targets_file: &Path) -> Result<()> {
        TerminalReporter::print_progress("Parsing targets file...");
        let targets = parse_targets_file(targets_file)?;
        let num_targets = targets.len();
        TerminalReporter::print_success(&format!("Loaded {} targets", num_targets));

        if targets.is_empty() {
            return Err(BenchError::Other("No targets found in file".to_string()));
        }

        // Round 65 (#79) — pass the explicit override (or None for auto).
        // ParallelExecutor resolves the final concurrency after it knows
        // the op count from the shared / per-target specs.
        let max_concurrency = self.max_concurrency.map(|n| n as usize);

        // Print header for multi-target mode
        TerminalReporter::print_header(
            &self.get_spec_display_name(),
            &format!("{} targets", num_targets),
            0,
            &self.scenario,
            Self::parse_duration(&self.duration)?,
        );

        // Create parallel executor
        let executor = ParallelExecutor::new(
            BenchCommand {
                // Clone all fields except targets_file (we don't need it in the executor)
                spec: self.spec.clone(),
                spec_dir: self.spec_dir.clone(),
                merge_conflicts: self.merge_conflicts.clone(),
                spec_mode: self.spec_mode.clone(),
                dependency_config: self.dependency_config.clone(),
                target: self.target.clone(), // Not used in multi-target mode, but kept for compatibility
                base_path: self.base_path.clone(),
                duration: self.duration.clone(),
                vus: self.vus,
                target_rps: self.target_rps,
                target_ips: self.target_ips,
                no_keep_alive: self.no_keep_alive,
                scenario: self.scenario.clone(),
                operations: self.operations.clone(),
                exclude_operations: self.exclude_operations.clone(),
                auth: self.auth.clone(),
                headers: self.headers.clone(),
                output: self.output.clone(),
                generate_only: self.generate_only,
                script_output: self.script_output.clone(),
                threshold_percentile: self.threshold_percentile.clone(),
                threshold_ms: self.threshold_ms,
                max_error_rate: self.max_error_rate,
                abort_on_error: self.abort_on_error,
                abort_on_error_rate: self.abort_on_error_rate,
                per_op_metrics: self.per_op_metrics,
                verbose: self.verbose,
                skip_tls_verify: self.skip_tls_verify,
                chunked_request_bodies: self.chunked_request_bodies,
                targets_file: None,
                max_concurrency: None,
                repeat_until: self.repeat_until.clone(),
                rounds: self.rounds,
                results_format: self.results_format.clone(),
                params_file: self.params_file.clone(),
                crud_flow: self.crud_flow,
                flow_config: self.flow_config.clone(),
                extract_fields: self.extract_fields.clone(),
                parallel_create: self.parallel_create,
                data_file: self.data_file.clone(),
                data_distribution: self.data_distribution.clone(),
                data_mappings: self.data_mappings.clone(),
                per_uri_control: self.per_uri_control,
                error_rate: self.error_rate,
                error_types: self.error_types.clone(),
                security_test: self.security_test,
                security_payloads: self.security_payloads.clone(),
                security_categories: self.security_categories.clone(),
                security_target_fields: self.security_target_fields.clone(),
                wafbench_dir: self.wafbench_dir.clone(),
                wafbench_cycle_all: self.wafbench_cycle_all,
                wafbench_verbatim: self.wafbench_verbatim,
                owasp_api_top10: self.owasp_api_top10,
                owasp_categories: self.owasp_categories.clone(),
                owasp_auth_header: self.owasp_auth_header.clone(),
                owasp_auth_token: self.owasp_auth_token.clone(),
                owasp_admin_paths: self.owasp_admin_paths.clone(),
                owasp_id_fields: self.owasp_id_fields.clone(),
                owasp_report: self.owasp_report.clone(),
                owasp_report_format: self.owasp_report_format.clone(),
                owasp_iterations: self.owasp_iterations,
                conformance: false,
                // Round 64 (#79) — Srikanth on 0.3.210 ran
                //   mockforge bench --use-k6 --targets-file vs_list3.json \
                //     --conformance-basic-auth user:pass ...
                // and the credentials never reached the wire (absent from both
                // his PCAP and his proxy). Round 47 taught `parse_headers()` to
                // fold these auth shortcuts into the shared header map so the
                // same flags work for plain bench, but THIS clone nulled them
                // out before `ParallelExecutor` ever called `parse_headers()`.
                // Single-target worked; multi-target silently sent nothing.
                //
                // These three must survive the clone or the fold has nothing to
                // fold. `conformance_api_key` is still conformance-only by
                // design (see parse_headers), but is preserved so multi-target
                // emits the same "only fires under --conformance" warning as
                // single-target rather than swallowing the flag.
                conformance_api_key: self.conformance_api_key.clone(),
                conformance_basic_auth: self.conformance_basic_auth.clone(),
                conformance_report: PathBuf::from("conformance-report.json"),
                conformance_categories: None,
                conformance_report_format: "json".to_string(),
                // Also carries round 46's `--auth-bearer`, which CLI dispatch
                // injects here as `Authorization: Bearer ...`. Dropping it had
                // the same effect as dropping --conformance-basic-auth.
                conformance_headers: self.conformance_headers.clone(),
                conformance_all_operations: false,
                conformance_custom: None,
                param_matrix: None,
                conformance_delay_ms: 0,
                use_k6: false,
                conformance_custom_filter: None,
                crs: None,
                crs_reference: None,
                baseline: None,
                export_requests: false,
                conformance_load: ConformanceLoadFlags::default(),
                validate_requests: false,
                conformance_self_test: false,
                conformance_self_test_capture: false,
                conformance_self_test_iterations: 1,
                conformance_self_test_duration: None,
                validate_response_schemas: false,
                // Issue #79 r54 (Srikanth on 0.3.200): these were hardcoded to
                // empty, so `--source-ip` / `--geo-source-ip` were silently
                // dropped in multi-target (`--targets-file`) mode. Carry them
                // through to the ParallelExecutor so k6 gets `--local-ips`.
                source_ips: self.source_ips.clone(),
                geo_source_ips: self.geo_source_ips.clone(),
                geo_source_headers: self.geo_source_headers.clone(),
                report_missed_cap: None,
                conformance_fail_on: crate::conformance::self_test::SelfTestGate::Off,
                // Round 57 (#79) — carry the flag through; the multi-target
                // plain-load path already discards by default (r56), so this
                // keeps the per-target command faithful to the parent.
                discard_response_bodies: self.discard_response_bodies,
                // Round 61 (#79) — carry the DNS policy so per-target k6 runs
                // resolve hostnames with the same IPv6/IPv4 preference.
                dns_policy: self.dns_policy.clone(),
                // Round 67 (#79) — campaign log control: suppress per-run k6
                // artifacts and prune old round_* dirs after each round.
                no_k6_logs: self.no_k6_logs,
                keep_rounds: self.keep_rounds,
            },
            targets,
            max_concurrency,
        );

        // Execute all targets
        let start_time = std::time::Instant::now();
        let aggregated_results = executor.execute_all().await?;
        let elapsed = start_time.elapsed();

        // Organize and report results
        self.report_multi_target_results(&aggregated_results, elapsed)?;

        Ok(())
    }

    /// Report results for multi-target execution
    fn report_multi_target_results(
        &self,
        results: &AggregatedResults,
        elapsed: std::time::Duration,
    ) -> Result<()> {
        // Print summary
        TerminalReporter::print_multi_target_summary(results);

        // Print elapsed time
        let total_secs = elapsed.as_secs();
        let hours = total_secs / 3600;
        let minutes = (total_secs % 3600) / 60;
        let seconds = total_secs % 60;
        if hours > 0 {
            println!("\n  Total Elapsed Time:   {}h {}m {}s", hours, minutes, seconds);
        } else if minutes > 0 {
            println!("\n  Total Elapsed Time:   {}m {}s", minutes, seconds);
        } else {
            println!("\n  Total Elapsed Time:   {}s", seconds);
        }

        // Save aggregated summary if requested
        if self.results_format == "aggregated" || self.results_format == "both" {
            let summary_path = self.output.join("aggregated_summary.json");
            let summary_json =
                crate::parallel_executor::targets_summary_json(results, elapsed.as_secs());

            std::fs::write(&summary_path, serde_json::to_string_pretty(&summary_json)?)?;
            TerminalReporter::print_success(&format!(
                "Aggregated summary saved to: {}",
                summary_path.display()
            ));
        }

        // Write CSV with all per-target results for easy parsing
        let csv_path = self.output.join("all_targets.csv");
        let _ = std::fs::write(&csv_path, crate::parallel_executor::targets_csv(results));

        self.reprint_traffic_file_breakdown();
        println!("\nResults saved to: {}", self.output.display());
        println!("  - Per-target results: {}", self.output.join("target_*").display());
        println!("  - All targets CSV:    {}", csv_path.display());
        if self.results_format == "aggregated" || self.results_format == "both" {
            println!(
                "  - Aggregated summary: {}",
                self.output.join("aggregated_summary.json").display()
            );
        }
        // Round 67 (#79) — campaign runs write per-round stats as they go so
        // a killed / pruned campaign still leaves an auditable trail.
        if self.repeat_until.is_some() || self.rounds.map(|r| r > 1).unwrap_or(false) {
            println!(
                "  - Per-round stats:    {} (+ {})",
                self.output.join("campaign.jsonl").display(),
                self.output.join("round-summaries").display()
            );
        }

        Ok(())
    }

    /// Parse duration string (e.g., "30s", "5m", "1h") to seconds
    pub fn parse_duration(duration: &str) -> Result<u64> {
        let duration = duration.trim();

        if let Some(secs) = duration.strip_suffix('s') {
            secs.parse::<u64>()
                .map_err(|_| BenchError::Other(format!("Invalid duration: {}", duration)))
        } else if let Some(mins) = duration.strip_suffix('m') {
            mins.parse::<u64>()
                .map(|m| m * 60)
                .map_err(|_| BenchError::Other(format!("Invalid duration: {}", duration)))
        } else if let Some(hours) = duration.strip_suffix('h') {
            hours
                .parse::<u64>()
                .map(|h| h * 3600)
                .map_err(|_| BenchError::Other(format!("Invalid duration: {}", duration)))
        } else {
            // Try parsing as seconds without suffix
            duration
                .parse::<u64>()
                .map_err(|_| BenchError::Other(format!("Invalid duration: {}", duration)))
        }
    }

    /// Round 63 (#79): generate-only still has to tell the user how to run
    /// the script. Connection-header cases need GODEBUG=http2client=0 or
    /// k6/Go ALPN-negotiates HTTP/2 and rejects the header.
    fn print_k6_run_hint(script_path: &Path, force_http1: bool) {
        println!("\nScript generated successfully. Run it with:");
        if force_http1 {
            println!("  GODEBUG=http2client=0 k6 run {}", script_path.display());
            println!(
                "  (HTTP/1.1: a Connection header is on the wire; HTTP/2 rejects it. mockforge bench sets this automatically when it invokes k6.)"
            );
        } else {
            println!("  k6 run {}", script_path.display());
        }
    }

    /// Load traffic cases from `--wafbench-dir` and turn them into templates
    /// that are sent exactly as written (#994).
    ///
    /// Reuses the same loader as the payload path, so every input form keeps
    /// working: a single file, a directory (recursive), or a glob. Only the
    /// interpretation changes.
    pub(crate) fn load_verbatim_templates(
        &self,
    ) -> Result<Vec<crate::request_gen::RequestTemplate>> {
        let Some(pattern) = self.wafbench_dir.as_ref() else {
            return Err(BenchError::Other(
                "--wafbench-verbatim requires --wafbench-dir pointing at your traffic file(s)"
                    .to_string(),
            ));
        };

        let mut loader = WafBenchLoader::new();
        loader.load_from_pattern(pattern)?;
        let templates = crate::wafbench::traffic_cases_to_templates(loader.test_cases());
        // Verbatim: every traffic case is one request of the script, so one
        // iteration sends `templates.len()` requests (#1986).
        self.emit_traffic_file_breakdown(
            loader.stats(),
            "what to expect in proxy logs",
            templates.len().max(1) as u64,
        );

        Ok(templates)
    }

    /// Parse headers from the repeated `--headers "Key:Value"` flags.
    pub fn parse_headers(&self) -> Result<HashMap<String, String>> {
        let mut headers = parse_header_string(&self.headers)?;

        // Round 47 (#79) — Srikanth on 0.3.191 tried
        // `mockforge bench --conformance-basic-auth user:pass --spec ...`
        // (no `--conformance` flag) and the auth never landed because
        // the bench path only reads `self.headers`. Fold the
        // conformance auth shortcuts (basic, api-key, the round-46
        // --auth-bearer collected in `conformance_headers`) into the
        // shared header map so the SAME auth flags work whether the
        // run is plain bench, conformance, or self-test. De-dup
        // case-insensitively on header name; explicit
        // `--header "Authorization: ..."` keeps priority.
        let already_has = |hs: &HashMap<String, String>, name: &str| -> bool {
            hs.keys().any(|k| k.eq_ignore_ascii_case(name))
        };

        if !already_has(&headers, "Authorization") {
            if let Some(b) = self.conformance_basic_auth.as_ref().filter(|s| !s.is_empty()) {
                use base64::Engine as _;
                let encoded = base64::engine::general_purpose::STANDARD.encode(b.as_bytes());
                headers.insert("Authorization".to_string(), format!("Basic {}", encoded));
            }
        }

        // `--conformance-headers "Name: value"` was already conformance-
        // only; reuse the same flag for bench. Round 46's --auth-bearer
        // injects `Authorization: Bearer ...` into this list at CLI
        // dispatch time, so this single pass also picks up the bearer
        // token for plain bench.
        for line in &self.conformance_headers {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            let value = value.trim();
            if name.is_empty() || already_has(&headers, name) {
                continue;
            }
            headers.insert(name.to_string(), value.to_string());
        }

        // `--conformance-api-key` is conformance-test-specific (probe
        // pattern over multiple header names). Forwarding it to plain
        // bench as a simple header would mislead a user expecting the
        // probe behaviour, so we leave that path conformance-only and
        // surface a one-line note when it's set without `--conformance`.
        if !self.conformance && self.conformance_api_key.is_some() {
            TerminalReporter::print_warning(
                "--conformance-api-key only fires under --conformance. For plain bench use --header 'X-API-Key: ...'.",
            );
        }

        Ok(headers)
    }

    fn parse_extracted_values(output_dir: &Path) -> Result<ExtractedValues> {
        let extracted_path = output_dir.join("extracted_values.json");
        if !extracted_path.exists() {
            return Ok(ExtractedValues::new());
        }

        let content = std::fs::read_to_string(&extracted_path)
            .map_err(|e| BenchError::ResultsParseError(e.to_string()))?;
        let parsed: serde_json::Value = serde_json::from_str(&content)
            .map_err(|e| BenchError::ResultsParseError(e.to_string()))?;

        let mut extracted = ExtractedValues::new();
        if let Some(values) = parsed.as_object() {
            for (key, value) in values {
                extracted.set(key.clone(), value.clone());
            }
        }

        Ok(extracted)
    }

    /// Resolve the effective base path for API endpoints
    ///
    /// Priority:
    /// 1. CLI --base-path option (if provided, even if empty string)
    /// 2. Base path extracted from OpenAPI spec's servers URL
    /// 3. None (no base path)
    ///
    /// An empty string from CLI explicitly disables base path.
    fn resolve_base_path(&self, parser: &SpecParser) -> Option<String> {
        // CLI option takes priority (including empty string to disable)
        if let Some(cli_base_path) = &self.base_path {
            if cli_base_path.is_empty() {
                // Empty string explicitly means "no base path"
                return None;
            }
            return Some(cli_base_path.clone());
        }

        // Fall back to spec's base path
        parser.get_base_path()
    }

    /// Build mock server integration configuration
    async fn build_mock_config(&self) -> MockIntegrationConfig {
        // Check if target looks like a mock server
        if MockServerDetector::looks_like_mock_server(&self.target) {
            // Try to detect if it's actually a MockForge server
            if let Ok(info) = MockServerDetector::detect(&self.target).await {
                if info.is_mockforge {
                    TerminalReporter::print_success(&format!(
                        "Detected MockForge server (version: {})",
                        info.version.as_deref().unwrap_or("unknown")
                    ));
                    return MockIntegrationConfig::mock_server();
                }
            }
        }
        MockIntegrationConfig::real_api()
    }

    /// Build CRUD flow configuration
    fn build_crud_flow_config(&self) -> Option<CrudFlowConfig> {
        if !self.crud_flow {
            return None;
        }

        // If flow_config file is provided, load it
        if let Some(config_path) = &self.flow_config {
            match CrudFlowConfig::from_file(config_path) {
                Ok(config) => return Some(config),
                Err(e) => {
                    TerminalReporter::print_warning(&format!(
                        "Failed to load flow config: {}. Using auto-detection.",
                        e
                    ));
                }
            }
        }

        // Parse extract fields
        let extract_fields = self
            .extract_fields
            .as_ref()
            .map(|f| f.split(',').map(|s| s.trim().to_string()).collect())
            .unwrap_or_else(|| vec!["id".to_string(), "uuid".to_string()]);

        Some(CrudFlowConfig {
            flows: Vec::new(), // Will be auto-detected
            default_extract_fields: extract_fields,
        })
    }

    /// Build data-driven testing configuration
    fn build_data_driven_config(&self) -> Option<DataDrivenConfig> {
        let data_file = self.data_file.as_ref()?;

        let distribution = DataDistribution::from_str(&self.data_distribution)
            .unwrap_or(DataDistribution::UniquePerVu);

        let mappings = self
            .data_mappings
            .as_ref()
            .map(|m| DataMapping::parse_mappings(m).unwrap_or_default())
            .unwrap_or_default();

        Some(DataDrivenConfig {
            file_path: data_file.to_string_lossy().to_string(),
            distribution,
            mappings,
            csv_has_header: true,
            per_uri_control: self.per_uri_control,
            per_uri_columns: crate::data_driven::PerUriColumns::default(),
        })
    }

    /// Build invalid data testing configuration
    fn build_invalid_data_config(&self) -> Option<InvalidDataConfig> {
        let error_rate = self.error_rate?;

        let error_types = self
            .error_types
            .as_ref()
            .map(|types| InvalidDataConfig::parse_error_types(types).unwrap_or_default())
            .unwrap_or_default();

        Some(InvalidDataConfig {
            error_rate,
            error_types,
            target_fields: Vec::new(),
        })
    }

    /// Build security testing configuration
    fn build_security_config(&self) -> Option<SecurityTestConfig> {
        if !self.security_test {
            return None;
        }

        let categories = self
            .security_categories
            .as_ref()
            .map(|cats| SecurityTestConfig::parse_categories(cats).unwrap_or_default())
            .unwrap_or_else(|| {
                let mut default = HashSet::new();
                default.insert(SecurityCategory::SqlInjection);
                default.insert(SecurityCategory::Xss);
                default
            });

        let target_fields = self
            .security_target_fields
            .as_ref()
            .map(|fields| fields.split(',').map(|f| f.trim().to_string()).collect())
            .unwrap_or_default();

        let custom_payloads_file =
            self.security_payloads.as_ref().map(|p| p.to_string_lossy().to_string());

        Some(SecurityTestConfig {
            enabled: true,
            categories,
            target_fields,
            custom_payloads_file,
            include_high_risk: false,
        })
    }

    /// Build parallel execution configuration
    fn build_parallel_config(&self) -> Option<ParallelConfig> {
        let count = self.parallel_create?;

        Some(ParallelConfig::new(count))
    }

    /// The rate the WAF traffic breakdown projects from (#79 (d)(e)): the
    /// effective iterations/s of this run. `--iterations-per-sec N` is N;
    /// `--rps R` is R / `requests_per_iteration`, the requests one k6
    /// iteration of the generated script sends (#1948, #1986).
    fn traffic_projection_rate(
        &self,
        requests_per_iteration: u64,
    ) -> Option<TrafficProjectionRate> {
        self.arrival_rate().ok().flatten().map(|rate| TrafficProjectionRate {
            rate,
            requests_per_iteration: requests_per_iteration.max(1),
        })
    }

    /// Unique vs projected for one bucket: unique_cases * effective
    /// iterations/s (Srikanth's #79 (d) example: 5 unique at 50 iterations/s
    /// → 250). Plan, not k6 counters.
    fn format_unique_total(unique: usize, rate: Option<&TrafficProjectionRate>) -> String {
        match rate {
            Some(r) => {
                let (num, den) = r.projection(unique, 1);
                format!(
                    "unique_cases={unique} projected_per_second={} ({unique} * {})",
                    exact_or_rounded_text(num, den),
                    r.basis()
                )
            }
            None => format!("unique_cases={unique}"),
        }
    }

    fn traffic_bucket_json(
        unique: usize,
        rate: Option<&TrafficProjectionRate>,
        duration_secs: Option<u64>,
    ) -> serde_json::Value {
        // #79 (e): this sidecar is the *plan*, not k6 counters. unique_cases
        // is the YAML case count, not "sent on the wire". projected_* is
        // unique_cases * effective iterations/s [* duration]. Do not invent a
        // rate when neither --rps nor --iterations-per-sec is set. Do not put
        // "sent" in the names. The 0.3.219 aliases (unique / total /
        // expected_requests) are gone: they duplicated the honest keys and
        // people read unique_* as observed traffic.
        let per_second = rate.map(|r| {
            let (num, den) = r.projection(unique, 1);
            exact_or_rounded_json(num, den)
        });
        let projected_over_run = match (rate, duration_secs) {
            (Some(r), Some(d)) => {
                let (num, den) = r.projection(unique, d);
                Some(exact_or_rounded_json(num, den))
            }
            _ => None,
        };
        serde_json::json!({
            "unique_cases": unique,
            "projected_per_second": per_second,
            "projected_over_run": projected_over_run,
        })
    }

    /// Print attack / normal / omitted counts per YAML file and write
    /// `traffic-breakdown.json` next to the other bench artifacts (#79 (d)(e)).
    /// `requests_per_iteration` is the request count of one iteration of the
    /// script this run renders (#1986).
    fn emit_traffic_file_breakdown(
        &self,
        stats: &crate::wafbench::WafBenchStats,
        phase: &str,
        requests_per_iteration: u64,
    ) {
        if stats.per_file.is_empty() {
            return;
        }
        let rate = self.traffic_projection_rate(requests_per_iteration);
        TerminalReporter::print_success(&format!("Traffic file breakdown ({phase}):"));
        for file in &stats.per_file {
            let other = if file.other > 0 {
                format!("  other={}", file.other)
            } else {
                String::new()
            };
            TerminalReporter::print_progress(&format!(
                "  {}: sent {}  attack(expected 403) {}  normal(expected 200) {}  omitted={}{other}",
                file.file,
                Self::format_unique_total(file.sent, rate.as_ref()),
                Self::format_unique_total(file.attack, rate.as_ref()),
                Self::format_unique_total(file.normal, rate.as_ref()),
                file.omitted
            ));
        }
        self.write_traffic_breakdown_json(stats, rate.as_ref(), requests_per_iteration);
    }

    /// Persist the same breakdown for automation (#79 (e)).
    fn write_traffic_breakdown_json(
        &self,
        stats: &crate::wafbench::WafBenchStats,
        rate: Option<&TrafficProjectionRate>,
        requests_per_iteration: u64,
    ) {
        if stats.per_file.is_empty() {
            return;
        }
        let duration_secs = Self::parse_duration(&self.duration).ok();
        let files: Vec<serde_json::Value> = stats
            .per_file
            .iter()
            .map(|file| {
                serde_json::json!({
                    "file": file.file,
                    "sent": Self::traffic_bucket_json(file.sent, rate, duration_secs),
                    "attack": Self::traffic_bucket_json(file.attack, rate, duration_secs),
                    "normal": Self::traffic_bucket_json(file.normal, rate, duration_secs),
                    "omitted": file.omitted,
                    "other": file.other,
                })
            })
            .collect();
        let (rps, ips) = match rate.map(|r| r.rate) {
            Some(crate::k6_gen::ArrivalRate::RequestsPerSecond(r)) => (Some(r), None),
            Some(crate::k6_gen::ArrivalRate::IterationsPerSecond(i)) => (None, Some(i)),
            None => (None, None),
        };
        let payload = serde_json::json!({
            "rate_flag": rate.map(|r| r.flag_key()),
            "rps": rps,
            "iterations_per_sec": ips,
            "requests_per_iteration": requests_per_iteration.max(1),
            "effective_iterations_per_second": rate.map(|r| {
                let (num, den) = r.projection(1, 1);
                exact_or_rounded_json(num, den)
            }),
            "basis": rate.map(|r| r.basis()),
            "duration_secs": duration_secs,
            "note": TRAFFIC_BREAKDOWN_NOTE,
            "files": files,
        });
        if let Some(parent) = self.output.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::create_dir_all(&self.output);
        let path = self.output.join("traffic-breakdown.json");
        if let Ok(body) = serde_json::to_string_pretty(&payload) {
            if std::fs::write(&path, body).is_ok() {
                TerminalReporter::print_progress(&format!(
                    "Traffic breakdown written to: {}",
                    path.display()
                ));
            }
        }
    }

    /// Long runs scroll the load-time breakdown off the screen. Print it
    /// again after k6 finishes, from the JSON we already wrote (#79 (d)).
    fn reprint_traffic_file_breakdown(&self) {
        let path = self.output.join("traffic-breakdown.json");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return;
        };
        let Some(files) = v.get("files").and_then(|f| f.as_array()) else {
            return;
        };
        if files.is_empty() {
            return;
        }
        TerminalReporter::print_success("Traffic file breakdown (end of run):");
        for file in files {
            let name = file.get("file").and_then(|x| x.as_str()).unwrap_or("?");
            let bucket = |key: &str| -> String {
                // End-of-run reprint reads unique_cases from the sidecar we
                // just wrote. Fall back to the 0.3.219 `unique` alias so a
                // leftover traffic-breakdown.json from that release still
                // prints instead of all zeros.
                let bucket = file.get(key);
                let unique = bucket
                    .and_then(|b| b.get("unique_cases").or_else(|| b.get("unique")))
                    .and_then(|u| u.as_u64())
                    .unwrap_or(0);
                // #1986: print the projection the sidecar recorded, so the
                // reprint matches the load-time lines and its basis.
                let projected =
                    bucket.and_then(|b| b.get("projected_per_second")).filter(|p| p.is_number());
                match (projected, v.get("basis").and_then(|b| b.as_str())) {
                    (Some(p), Some(basis)) => {
                        format!(
                            "unique_cases={unique} projected_per_second={p} ({unique} * {basis})"
                        )
                    }
                    _ => format!("unique_cases={unique}"),
                }
            };
            let omitted = file.get("omitted").and_then(|o| o.as_u64()).unwrap_or(0);
            let other = file.get("other").and_then(|o| o.as_u64()).unwrap_or(0);
            let other = if other > 0 {
                format!("  other={other}")
            } else {
                String::new()
            };
            TerminalReporter::print_progress(&format!(
                "  {name}: sent {}  attack(expected 403) {}  normal(expected 200) {}  omitted={omitted}{other}",
                bucket("sent"),
                bucket("attack"),
                bucket("normal"),
            ));
        }
        TerminalReporter::print_progress(&format!("  (also in {})", path.display()));
    }

    /// Load WAFBench payloads from the specified directory or pattern.
    ///
    /// #79: a missing `--wafbench-dir` path used to be a warning plus an
    /// empty payload pool. The k6 script still enabled security testing and
    /// crashed with `Cannot convert undefined or null to object` instead of
    /// saying the file was missing. Missing or empty is now an error.
    fn load_wafbench_payloads(&self, requests_per_iteration: u64) -> Result<Vec<SecurityPayload>> {
        let Some(ref wafbench_dir) = self.wafbench_dir else {
            return Ok(Vec::new());
        };

        let mut loader = WafBenchLoader::new();
        loader.load_from_pattern(wafbench_dir)?;

        let stats = loader.stats();

        if stats.files_processed == 0 {
            let mut msg = format!(
                "No WAFBench YAML files found matching '{wafbench_dir}'. \
                 --wafbench-dir is a file, a directory or a glob. A missing \
                 file is an error, not an empty payload pool."
            );
            if !stats.parse_errors.is_empty() {
                msg.push_str(" Parse errors:");
                for error in &stats.parse_errors {
                    msg.push_str(&format!("\n  - {error}"));
                }
            }
            return Err(BenchError::Other(msg));
        }

        TerminalReporter::print_progress(&format!(
            "Loaded {} WAFBench files, {} test cases, {} payloads",
            stats.files_processed, stats.test_cases_loaded, stats.payloads_extracted
        ));
        self.emit_traffic_file_breakdown(
            stats,
            "what to expect in proxy logs",
            requests_per_iteration,
        );

        // Print category breakdown
        for (category, count) in &stats.by_category {
            TerminalReporter::print_progress(&format!("  - {}: {} tests", category, count));
        }

        // Report any parse errors
        for error in &stats.parse_errors {
            TerminalReporter::print_warning(&format!("  Parse error: {}", error));
        }

        Ok(loader.to_security_payloads())
    }

    /// Generate enhanced k6 script with advanced features
    ///
    /// `requests_per_iteration` is how many requests one iteration of the
    /// script sends; the WAF traffic breakdown projects from it (#1986).
    pub(crate) fn generate_enhanced_script(
        &self,
        base_script: &str,
        requests_per_iteration: u64,
    ) -> Result<String> {
        let mut enhanced_script = base_script.to_string();
        let mut additional_code = String::new();

        // Add data-driven testing code
        if let Some(config) = self.build_data_driven_config() {
            TerminalReporter::print_progress("Adding data-driven testing support...");
            additional_code.push_str(&DataDrivenGenerator::generate_setup(&config));
            additional_code.push('\n');
            TerminalReporter::print_success("Data-driven testing enabled");
        }

        // Add invalid data generation code
        if let Some(config) = self.build_invalid_data_config() {
            TerminalReporter::print_progress("Adding invalid data testing support...");
            additional_code.push_str(&InvalidDataGenerator::generate_invalidation_logic());
            additional_code.push('\n');
            additional_code
                .push_str(&InvalidDataGenerator::generate_should_invalidate(config.error_rate));
            additional_code.push('\n');
            additional_code
                .push_str(&InvalidDataGenerator::generate_type_selection(&config.error_types));
            additional_code.push('\n');
            TerminalReporter::print_success(&format!(
                "Invalid data testing enabled ({}% error rate)",
                (self.error_rate.unwrap_or(0.0) * 100.0) as u32
            ));
        }

        // Add security testing code.
        //
        // #997: in verbatim mode nothing may be injected — see
        // `security_testing_enabled`. Both the payload pool and the
        // "requested" flag must go quiet together, otherwise the else-branch
        // below emits a warning about payloads that were never wanted.
        let verbatim = self.wafbench_verbatim;
        if verbatim && self.security_test {
            TerminalReporter::print_warning(
                "--security-test is ignored under --wafbench-verbatim: verbatim mode sends your \
                 traffic cases exactly as written and will not append attack payloads to them. \
                 Drop --wafbench-verbatim if you want payload injection.",
            );
        }
        let security_config = if verbatim {
            None
        } else {
            self.build_security_config()
        };
        let wafbench_payloads = if verbatim {
            Vec::new()
        } else {
            self.load_wafbench_payloads(requests_per_iteration)?
        };
        let security_requested =
            !verbatim && (security_config.is_some() || self.wafbench_dir.is_some());

        if security_config.is_some() || !wafbench_payloads.is_empty() {
            TerminalReporter::print_progress("Adding security testing support...");

            // Combine built-in payloads with WAFBench payloads
            let mut payload_list: Vec<SecurityPayload> = Vec::new();

            if let Some(ref config) = security_config {
                payload_list.extend(SecurityPayloads::get_payloads(config));
            }

            // Add WAFBench payloads
            if !wafbench_payloads.is_empty() {
                TerminalReporter::print_progress(&format!(
                    "Loading {} WAFBench attack patterns...",
                    wafbench_payloads.len()
                ));
                payload_list.extend(wafbench_payloads);
            }

            let target_fields =
                security_config.as_ref().map(|c| c.target_fields.clone()).unwrap_or_default();

            additional_code.push_str(&SecurityTestGenerator::generate_payload_selection(
                &payload_list,
                self.wafbench_cycle_all,
            ));
            additional_code.push('\n');
            additional_code
                .push_str(&SecurityTestGenerator::generate_apply_payload(&target_fields));
            additional_code.push('\n');
            additional_code.push_str(&SecurityTestGenerator::generate_security_checks());
            additional_code.push('\n');

            let mode = if self.wafbench_cycle_all {
                "cycle-all"
            } else {
                "random"
            };
            TerminalReporter::print_success(&format!(
                "Security testing enabled ({} payloads, {} mode)",
                payload_list.len(),
                mode
            ));
        } else if security_requested {
            // User requested security testing (e.g., --wafbench-dir) but no payloads were loaded.
            // The template has security_testing_enabled=true so it renders calling code.
            // We must inject stub definitions to avoid undefined function references.
            TerminalReporter::print_warning(
                "Security testing was requested but no payloads were loaded. \
                 Ensure --wafbench-dir points to valid CRS YAML files or add --security-test.",
            );
            additional_code
                .push_str(&SecurityTestGenerator::generate_payload_selection(&[], false));
            additional_code.push('\n');
            additional_code.push_str(&SecurityTestGenerator::generate_apply_payload(&[]));
            additional_code.push('\n');
        }

        // Add parallel execution code
        if let Some(config) = self.build_parallel_config() {
            TerminalReporter::print_progress("Adding parallel execution support...");
            additional_code.push_str(&ParallelRequestGenerator::generate_batch_helper(&config));
            additional_code.push('\n');
            TerminalReporter::print_success(&format!(
                "Parallel execution enabled (count: {})",
                config.count
            ));
        }

        // Insert additional code after the imports section
        if !additional_code.is_empty() {
            // Find the end of the import section
            if let Some(import_end) = enhanced_script.find("export const options") {
                enhanced_script.insert_str(
                    import_end,
                    &format!("\n// === Advanced Testing Features ===\n{}\n", additional_code),
                );
            }
        }

        Ok(enhanced_script)
    }

    /// Execute specs sequentially with dependency ordering and value passing
    async fn execute_sequential_specs(&self) -> Result<()> {
        TerminalReporter::print_progress("Sequential spec mode: Loading specs individually...");

        // Load all specs (without merging)
        let mut all_specs: Vec<(PathBuf, OpenApiSpec)> = Vec::new();

        if !self.spec.is_empty() {
            let specs = load_specs_from_files(self.spec.clone())
                .await
                .map_err(|e| BenchError::Other(format!("Failed to load spec files: {}", e)))?;
            all_specs.extend(specs);
        }

        if let Some(spec_dir) = &self.spec_dir {
            let dir_specs = load_specs_from_directory(spec_dir).await.map_err(|e| {
                BenchError::Other(format!("Failed to load specs from directory: {}", e))
            })?;
            all_specs.extend(dir_specs);
        }

        if all_specs.is_empty() {
            return Err(BenchError::Other(
                "No spec files found for sequential execution".to_string(),
            ));
        }

        TerminalReporter::print_success(&format!("Loaded {} spec(s)", all_specs.len()));

        // Load dependency config or auto-detect
        let execution_order = if let Some(config_path) = &self.dependency_config {
            TerminalReporter::print_progress("Loading dependency configuration...");
            let config = SpecDependencyConfig::from_file(config_path)?;

            if !config.disable_auto_detect && config.execution_order.is_empty() {
                // Auto-detect if config doesn't specify order
                self.detect_and_sort_specs(&all_specs)?
            } else {
                // Use configured order
                config.execution_order.iter().flat_map(|g| g.specs.clone()).collect()
            }
        } else {
            // Auto-detect dependencies
            self.detect_and_sort_specs(&all_specs)?
        };

        TerminalReporter::print_success(&format!(
            "Execution order: {}",
            execution_order
                .iter()
                .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join(" → ")
        ));

        // Execute each spec in order
        let mut extracted_values = ExtractedValues::new();
        let total_specs = execution_order.len();

        for (index, spec_path) in execution_order.iter().enumerate() {
            let spec_name = spec_path.file_name().unwrap_or_default().to_string_lossy().to_string();

            TerminalReporter::print_progress(&format!(
                "[{}/{}] Executing spec: {}",
                index + 1,
                total_specs,
                spec_name
            ));

            // Find the spec in our loaded specs (match by full path or filename)
            let spec = all_specs
                .iter()
                .find(|(p, _)| {
                    p == spec_path
                        || p.file_name() == spec_path.file_name()
                        || p.file_name() == Some(spec_path.as_os_str())
                })
                .map(|(_, s)| s.clone())
                .ok_or_else(|| {
                    BenchError::Other(format!("Spec not found: {}", spec_path.display()))
                })?;

            // Execute this spec with any extracted values from previous specs
            let new_values = self.execute_single_spec(&spec, &spec_name, &extracted_values).await?;

            // Merge extracted values for the next spec
            extracted_values.merge(&new_values);

            TerminalReporter::print_success(&format!(
                "[{}/{}] Completed: {} (extracted {} values)",
                index + 1,
                total_specs,
                spec_name,
                new_values.values.len()
            ));
        }

        TerminalReporter::print_success(&format!(
            "Sequential execution complete: {} specs executed",
            total_specs
        ));

        Ok(())
    }

    /// Detect dependencies and return topologically sorted spec paths
    fn detect_and_sort_specs(&self, specs: &[(PathBuf, OpenApiSpec)]) -> Result<Vec<PathBuf>> {
        TerminalReporter::print_progress("Auto-detecting spec dependencies...");

        let mut detector = DependencyDetector::new();
        let dependencies = detector.detect_dependencies(specs);

        if dependencies.is_empty() {
            TerminalReporter::print_progress("No dependencies detected, using file order");
            return Ok(specs.iter().map(|(p, _)| p.clone()).collect());
        }

        TerminalReporter::print_progress(&format!(
            "Detected {} cross-spec dependencies",
            dependencies.len()
        ));

        for dep in &dependencies {
            TerminalReporter::print_progress(&format!(
                "  {} → {} (via field '{}')",
                dep.dependency_spec.file_name().unwrap_or_default().to_string_lossy(),
                dep.dependent_spec.file_name().unwrap_or_default().to_string_lossy(),
                dep.field_name
            ));
        }

        topological_sort(specs, &dependencies)
    }

    /// Execute a single spec and extract values for dependent specs
    async fn execute_single_spec(
        &self,
        spec: &OpenApiSpec,
        spec_name: &str,
        _external_values: &ExtractedValues,
    ) -> Result<ExtractedValues> {
        let parser = SpecParser::from_spec(spec.clone());

        // For now, we execute in CRUD flow mode if enabled, otherwise standard mode
        if self.crud_flow {
            // Execute CRUD flow and extract values
            self.execute_crud_flow_with_extraction(&parser, spec_name).await
        } else {
            // Execute standard benchmark (no value extraction in non-CRUD mode)
            self.execute_standard_spec(&parser, spec_name).await?;
            Ok(ExtractedValues::new())
        }
    }

    /// Execute CRUD flow with value extraction for sequential mode
    async fn execute_crud_flow_with_extraction(
        &self,
        parser: &SpecParser,
        spec_name: &str,
    ) -> Result<ExtractedValues> {
        let operations = parser.get_operations();
        let flows = CrudFlowDetector::detect_flows(&operations);

        if flows.is_empty() {
            TerminalReporter::print_warning(&format!("No CRUD flows detected in {}", spec_name));
            return Ok(ExtractedValues::new());
        }

        TerminalReporter::print_progress(&format!(
            "  {} CRUD flow(s) in {}",
            flows.len(),
            spec_name
        ));

        // Generate and execute the CRUD flow script
        let mut handlebars = handlebars::Handlebars::new();
        // Register json helper for serializing arrays/objects in templates
        handlebars.register_helper(
            "json",
            Box::new(
                |h: &handlebars::Helper,
                 _: &handlebars::Handlebars,
                 _: &handlebars::Context,
                 _: &mut handlebars::RenderContext,
                 out: &mut dyn handlebars::Output|
                 -> handlebars::HelperResult {
                    let param = h.param(0).map(|v| v.value()).unwrap_or(&serde_json::Value::Null);
                    out.write(&serde_json::to_string(param).unwrap_or_else(|_| "[]".to_string()))?;
                    Ok(())
                },
            ),
        );
        let template = include_str!("templates/k6_crud_flow.hbs");
        let output_dir = self.output.join(format!("{}_results", spec_name.replace('.', "_")));

        let custom_headers = self.parse_headers()?;
        let config = self.build_crud_flow_config().unwrap_or_default();

        // Load parameter overrides if provided (for body configurations)
        let param_overrides = if let Some(params_file) = &self.params_file {
            let overrides = ParameterOverrides::from_file(params_file)?;
            Some(overrides)
        } else {
            None
        };

        // Generate stages from scenario
        let duration_secs = Self::parse_duration(&self.duration)?;
        let scenario =
            LoadScenario::from_str(&self.scenario).map_err(BenchError::InvalidScenario)?;
        let stages = scenario.generate_stages(duration_secs, self.vus);

        // Resolve base path (CLI option takes priority over spec's servers URL)
        let api_base_path = self.resolve_base_path(parser);

        // Build headers JSON string for the template
        let mut all_headers = custom_headers.clone();
        if let Some(auth) = &self.auth {
            all_headers.insert("Authorization".to_string(), auth.clone());
        }
        let headers_json = serde_json::to_string(&all_headers).unwrap_or_else(|_| "{}".to_string());

        // Track all dynamic placeholders across all operations
        let mut all_placeholders: HashSet<DynamicPlaceholder> = HashSet::new();

        let flows_data: Vec<serde_json::Value> = flows.iter().map(|f| {
            // Use the metric-name sanitizer (caps at 112 chars + hash suffix)
            // so deeply nested flow names don't blow past k6's 128-char limit
            // when concatenated with `_step{i}_latency`. See issue #79.
            let sanitized_name = K6ScriptGenerator::sanitize_k6_metric_name(&f.name);
            serde_json::json!({
                "name": sanitized_name.clone(),
                "display_name": f.name,
                "base_path": f.base_path,
                "steps": f.steps.iter().enumerate().map(|(idx, s)| {
                    // Parse operation to get method and path
                    let parts: Vec<&str> = s.operation.splitn(2, ' ').collect();
                    let method_raw = if !parts.is_empty() {
                        parts[0].to_uppercase()
                    } else {
                        "GET".to_string()
                    };
                    let method = if !parts.is_empty() {
                        let m = parts[0].to_lowercase();
                        // k6 uses 'del' for DELETE
                        if m == "delete" { "del".to_string() } else { m }
                    } else {
                        "get".to_string()
                    };
                    let raw_path = if parts.len() >= 2 { parts[1] } else { "/" };
                    // Prepend API base path if configured
                    let path = if let Some(ref bp) = api_base_path {
                        format!("{}{}", bp, raw_path)
                    } else {
                        raw_path.to_string()
                    };
                    let is_get_or_head = method == "get" || method == "head";
                    // POST, PUT, PATCH typically have bodies
                    let has_body = matches!(method.as_str(), "post" | "put" | "patch");

                    // Look up body from params file if available
                    let body_value = if has_body {
                        param_overrides.as_ref()
                            .map(|po| po.get_for_operation(None, &method_raw, raw_path))
                            .and_then(|oo| oo.body)
                            .unwrap_or_else(|| serde_json::json!({}))
                    } else {
                        serde_json::json!({})
                    };

                    // Process body for dynamic placeholders like ${__VU}, ${__ITER}, etc.
                    let processed_body = DynamicParamProcessor::process_json_body(&body_value);

                    // Also check for ${extracted.xxx} placeholders which need runtime substitution
                    let body_has_extracted_placeholders = processed_body.value.contains("${extracted.");
                    let body_is_dynamic = processed_body.is_dynamic || body_has_extracted_placeholders;

                    serde_json::json!({
                        "operation": s.operation,
                        "method": method,
                        "path": path,
                        "extract": s.extract,
                        "use_values": s.use_values,
                        "use_body": s.use_body,
                        "merge_body": if s.merge_body.is_empty() { None } else { Some(&s.merge_body) },
                        "inject_attacks": s.inject_attacks,
                        "attack_types": s.attack_types,
                        "description": s.description,
                        "display_name": s.description.clone().unwrap_or_else(|| format!("Step {}", idx)),
                        "is_get_or_head": is_get_or_head,
                        "has_body": has_body,
                        "body": processed_body.value,
                        "body_is_dynamic": body_is_dynamic,
                        "_placeholders": processed_body.placeholders.iter().map(|p| format!("{:?}", p)).collect::<Vec<_>>(),
                    })
                }).collect::<Vec<_>>(),
            })
        }).collect();

        // Collect all placeholders from all steps
        for flow_data in &flows_data {
            if let Some(steps) = flow_data.get("steps").and_then(|s| s.as_array()) {
                for step in steps {
                    if let Some(placeholders_arr) =
                        step.get("_placeholders").and_then(|p| p.as_array())
                    {
                        for p_str in placeholders_arr {
                            if let Some(p_name) = p_str.as_str() {
                                match p_name {
                                    "VU" => {
                                        all_placeholders.insert(DynamicPlaceholder::VU);
                                    }
                                    "Iteration" => {
                                        all_placeholders.insert(DynamicPlaceholder::Iteration);
                                    }
                                    "Timestamp" => {
                                        all_placeholders.insert(DynamicPlaceholder::Timestamp);
                                    }
                                    "UUID" => {
                                        all_placeholders.insert(DynamicPlaceholder::UUID);
                                    }
                                    "Random" => {
                                        all_placeholders.insert(DynamicPlaceholder::Random);
                                    }
                                    "Counter" => {
                                        all_placeholders.insert(DynamicPlaceholder::Counter);
                                    }
                                    "Date" => {
                                        all_placeholders.insert(DynamicPlaceholder::Date);
                                    }
                                    "VuIter" => {
                                        all_placeholders.insert(DynamicPlaceholder::VuIter);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }

        // Get required imports and globals based on placeholders used
        let required_imports = DynamicParamProcessor::get_required_imports(&all_placeholders);
        let required_globals = DynamicParamProcessor::get_required_globals(&all_placeholders);

        // Check if security testing is enabled
        let security_testing_enabled = self.security_testing_enabled();

        let (arrival_rate, arrival_time_unit_secs, arrival_rate_note) =
            self.crud_flow_rate_data(&flows)?;
        let data = serde_json::json!({
            "base_url": self.target,
            "flows": flows_data,
            "extract_fields": config.default_extract_fields,
            "duration_secs": duration_secs,
            "max_vus": self.vus,
            "arrival_rate": arrival_rate,
            "arrival_time_unit_secs": arrival_time_unit_secs,
            "arrival_rate_note": arrival_rate_note,
            "auth_header": self.auth,
            "custom_headers": custom_headers,
            "skip_tls_verify": self.skip_tls_verify,
            // Add missing template fields
            "stages": stages.iter().map(|s| serde_json::json!({
                "duration": s.duration,
                "target": s.target,
            })).collect::<Vec<_>>(),
            "threshold_percentile": self.threshold_percentile,
            "threshold_ms": self.threshold_ms,
            "max_error_rate": self.max_error_rate,
            "abort_on_error": self.abort_on_error,
            "abort_on_error_rate": self.abort_on_error_rate,
            "headers": headers_json,
            "dynamic_imports": required_imports,
            "dynamic_globals": required_globals,
            "extracted_values_output_path": output_dir.join("extracted_values.json").to_string_lossy(),
            // Security testing settings
            "security_testing_enabled": security_testing_enabled,
            "has_custom_headers": !custom_headers.is_empty(),
        });

        let mut script = handlebars
            .render_template(template, &data)
            .map_err(|e| BenchError::ScriptGenerationFailed(e.to_string()))?;

        // Enhance script with security testing support if enabled
        if security_testing_enabled {
            script =
                self.generate_enhanced_script(&script, Self::crud_requests_per_iteration(&flows))?;
        }

        // Write and execute script
        let script_path =
            self.output.join(format!("k6-{}-crud-flow.js", spec_name.replace('.', "_")));

        std::fs::create_dir_all(self.output.clone())?;
        std::fs::write(&script_path, &script)?;

        if !self.generate_only {
            let executor = K6Executor::new()?
                .with_local_ips(self.source_ips.join(","))
                .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
                .with_capture_logs(!self.no_k6_logs);
            std::fs::create_dir_all(&output_dir)?;

            executor.execute(&script_path, Some(&output_dir), self.verbose).await?;

            let extracted = Self::parse_extracted_values(&output_dir)?;
            TerminalReporter::print_progress(&format!(
                "  Extracted {} value(s) from {}",
                extracted.values.len(),
                spec_name
            ));
            return Ok(extracted);
        }

        Ok(ExtractedValues::new())
    }

    /// Execute standard (non-CRUD) spec benchmark
    async fn execute_standard_spec(&self, parser: &SpecParser, spec_name: &str) -> Result<()> {
        let mut operations = if let Some(filter) = &self.operations {
            parser.filter_operations(filter)?
        } else {
            parser.get_operations()
        };

        if let Some(exclude) = &self.exclude_operations {
            operations = parser.exclude_operations(operations, exclude)?;
        }

        if operations.is_empty() {
            TerminalReporter::print_warning(&format!("No operations found in {}", spec_name));
            return Ok(());
        }

        TerminalReporter::print_progress(&format!(
            "  {} operations in {}",
            operations.len(),
            spec_name
        ));

        // Generate request templates
        let templates: Vec<_> = operations
            .iter()
            .map(RequestGenerator::generate_template)
            .collect::<Result<Vec<_>>>()?;

        // Parse headers
        let custom_headers = self.parse_headers()?;

        // Resolve base path
        let base_path = self.resolve_base_path(parser);

        // Generate k6 script
        let scenario =
            LoadScenario::from_str(&self.scenario).map_err(BenchError::InvalidScenario)?;

        let security_testing_enabled = self.security_testing_enabled();

        let force_http1 = crate::request_gen::should_force_k6_http1(
            self.wafbench_verbatim,
            &templates,
            &custom_headers,
        );

        let duration_secs = Self::parse_duration(&self.duration)?;
        let (per_op_metrics, per_op_warn) = crate::k6_gen::resolve_per_op_metrics(
            self.per_op_metrics,
            templates.len(),
            duration_secs,
        );
        if let Some(msg) = per_op_warn {
            TerminalReporter::print_warning(&msg);
        }

        let k6_config = K6Config {
            target_url: self.target.clone(),
            base_path,
            scenario,
            duration_secs,
            max_vus: self.vus,
            threshold_percentile: self.threshold_percentile.clone(),
            threshold_ms: self.threshold_ms,
            max_error_rate: self.max_error_rate,
            auth_header: self.auth.clone(),
            custom_headers,
            skip_tls_verify: self.skip_tls_verify,
            security_testing_enabled,
            chunked_request_bodies: self.chunked_request_bodies,
            arrival_rate: self.arrival_rate()?,
            no_keep_alive: self.no_keep_alive,
            // Round 22.3 — see other K6Config site above.
            geo_source_ips: parse_ip_list(&self.geo_source_ips, "geo-source-ip")
                .into_iter()
                .map(|ip| ip.to_string())
                .collect(),
            geo_source_headers: if self.geo_source_headers.is_empty()
                && !self.geo_source_ips.is_empty()
            {
                crate::conformance::self_test::default_geo_source_headers()
            } else {
                self.geo_source_headers.clone()
            },
        };

        // One k6 iteration sends one request per template (#1986); the WAF
        // traffic breakdown projects from the same count.
        let requests_per_iteration = templates.len().max(1) as u64;
        let generator = K6ScriptGenerator::new(k6_config, templates)
            .with_abort_valve(self.abort_on_error, self.abort_on_error_rate)
            .with_force_http1(force_http1)
            .with_raw_string_bodies(self.wafbench_verbatim)
            .with_per_op_metrics(per_op_metrics);
        let mut script = generator.generate()?;

        // Enhance script with advanced features (security testing, etc.)
        let has_advanced_features = self.data_file.is_some()
            || self.error_rate.is_some()
            || self.security_test
            || self.parallel_create.is_some()
            || self.wafbench_dir.is_some();

        if has_advanced_features {
            script = self.generate_enhanced_script(&script, requests_per_iteration)?;
        }

        // Write and execute script
        let script_path = self.output.join(format!("k6-{}.js", spec_name.replace('.', "_")));

        std::fs::create_dir_all(self.output.clone())?;
        std::fs::write(&script_path, &script)?;

        if !self.generate_only {
            // Round 57 (#79) — honour `--discard-response-bodies` on the
            // standard (status-only) load path too.
            let executor = K6Executor::new()?
                .with_local_ips(self.source_ips.join(","))
                .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
                .with_discard_response_bodies(self.discard_response_bodies)
                .with_force_http1(force_http1)
                .with_capture_logs(!self.no_k6_logs);
            let output_dir = self.output.join(format!("{}_results", spec_name.replace('.', "_")));
            std::fs::create_dir_all(&output_dir)?;

            executor.execute(&script_path, Some(&output_dir), self.verbose).await?;
        }

        Ok(())
    }

    /// Execute CRUD flow testing mode
    async fn execute_crud_flow(&self, parser: &SpecParser) -> Result<()> {
        // Check if a custom flow config is provided
        let config = self.build_crud_flow_config().unwrap_or_default();

        // Use flows from config if provided, otherwise auto-detect
        let flows = if !config.flows.is_empty() {
            TerminalReporter::print_progress("Using custom flow configuration...");
            config.flows.clone()
        } else {
            TerminalReporter::print_progress("Detecting CRUD operations...");
            let operations = parser.get_operations();
            CrudFlowDetector::detect_flows(&operations)
        };

        if flows.is_empty() {
            return Err(BenchError::Other(
                "No CRUD flows detected in spec. Ensure spec has POST/GET/PUT/DELETE operations on related paths.".to_string(),
            ));
        }

        if config.flows.is_empty() {
            TerminalReporter::print_success(&format!("Detected {} CRUD flow(s)", flows.len()));
        } else {
            TerminalReporter::print_success(&format!("Loaded {} custom flow(s)", flows.len()));
        }

        for flow in &flows {
            TerminalReporter::print_progress(&format!(
                "  - {}: {} steps",
                flow.name,
                flow.steps.len()
            ));
        }

        // Generate CRUD flow script
        let mut handlebars = handlebars::Handlebars::new();
        // Register json helper for serializing arrays/objects in templates
        handlebars.register_helper(
            "json",
            Box::new(
                |h: &handlebars::Helper,
                 _: &handlebars::Handlebars,
                 _: &handlebars::Context,
                 _: &mut handlebars::RenderContext,
                 out: &mut dyn handlebars::Output|
                 -> handlebars::HelperResult {
                    let param = h.param(0).map(|v| v.value()).unwrap_or(&serde_json::Value::Null);
                    out.write(&serde_json::to_string(param).unwrap_or_else(|_| "[]".to_string()))?;
                    Ok(())
                },
            ),
        );
        let template = include_str!("templates/k6_crud_flow.hbs");

        let custom_headers = self.parse_headers()?;

        // Load parameter overrides if provided (for body configurations)
        let param_overrides = if let Some(params_file) = &self.params_file {
            TerminalReporter::print_progress("Loading parameter overrides...");
            let overrides = ParameterOverrides::from_file(params_file)?;
            TerminalReporter::print_success(&format!(
                "Loaded parameter overrides ({} operation-specific, {} defaults)",
                overrides.operations.len(),
                if overrides.defaults.is_empty() { 0 } else { 1 }
            ));
            Some(overrides)
        } else {
            None
        };

        // Generate stages from scenario
        let duration_secs = Self::parse_duration(&self.duration)?;
        let scenario =
            LoadScenario::from_str(&self.scenario).map_err(BenchError::InvalidScenario)?;
        let stages = scenario.generate_stages(duration_secs, self.vus);

        // Resolve base path (CLI option takes priority over spec's servers URL)
        let api_base_path = self.resolve_base_path(parser);
        if let Some(ref bp) = api_base_path {
            TerminalReporter::print_progress(&format!("Using base path: {}", bp));
        }

        // Build headers JSON string for the template
        let mut all_headers = custom_headers.clone();
        if let Some(auth) = &self.auth {
            all_headers.insert("Authorization".to_string(), auth.clone());
        }
        let headers_json = serde_json::to_string(&all_headers).unwrap_or_else(|_| "{}".to_string());

        // Track all dynamic placeholders across all operations
        let mut all_placeholders: HashSet<DynamicPlaceholder> = HashSet::new();

        let flows_data: Vec<serde_json::Value> = flows.iter().map(|f| {
            // Sanitize flow name for use as JavaScript variable and k6 metric names.
            // Use the metric-name sanitizer (caps at 112 chars + hash suffix) so
            // deeply nested flow names don't blow past k6's 128-char limit when
            // concatenated with `_step{i}_latency`. See issue #79.
            let sanitized_name = K6ScriptGenerator::sanitize_k6_metric_name(&f.name);
            serde_json::json!({
                "name": sanitized_name.clone(),  // Use sanitized name for variable names
                "display_name": f.name,          // Keep original for comments/display
                "base_path": f.base_path,
                "steps": f.steps.iter().enumerate().map(|(idx, s)| {
                    // Parse operation to get method and path
                    let parts: Vec<&str> = s.operation.splitn(2, ' ').collect();
                    let method_raw = if !parts.is_empty() {
                        parts[0].to_uppercase()
                    } else {
                        "GET".to_string()
                    };
                    let method = if !parts.is_empty() {
                        let m = parts[0].to_lowercase();
                        // k6 uses 'del' for DELETE
                        if m == "delete" { "del".to_string() } else { m }
                    } else {
                        "get".to_string()
                    };
                    let raw_path = if parts.len() >= 2 { parts[1] } else { "/" };
                    // Prepend API base path if configured
                    let path = if let Some(ref bp) = api_base_path {
                        format!("{}{}", bp, raw_path)
                    } else {
                        raw_path.to_string()
                    };
                    let is_get_or_head = method == "get" || method == "head";
                    // POST, PUT, PATCH typically have bodies
                    let has_body = matches!(method.as_str(), "post" | "put" | "patch");

                    // Look up body from params file if available (use raw_path for matching)
                    let body_value = if has_body {
                        param_overrides.as_ref()
                            .map(|po| po.get_for_operation(None, &method_raw, raw_path))
                            .and_then(|oo| oo.body)
                            .unwrap_or_else(|| serde_json::json!({}))
                    } else {
                        serde_json::json!({})
                    };

                    // Process body for dynamic placeholders like ${__VU}, ${__ITER}, etc.
                    let processed_body = DynamicParamProcessor::process_json_body(&body_value);
                    // Note: all_placeholders is captured by the closure but we can't mutate it directly
                    // We'll collect placeholders separately below

                    // Also check for ${extracted.xxx} placeholders which need runtime substitution
                    let body_has_extracted_placeholders = processed_body.value.contains("${extracted.");
                    let body_is_dynamic = processed_body.is_dynamic || body_has_extracted_placeholders;

                    serde_json::json!({
                        "operation": s.operation,
                        "method": method,
                        "path": path,
                        "extract": s.extract,
                        "use_values": s.use_values,
                        "use_body": s.use_body,
                        "merge_body": if s.merge_body.is_empty() { None } else { Some(&s.merge_body) },
                        "inject_attacks": s.inject_attacks,
                        "attack_types": s.attack_types,
                        "description": s.description,
                        "display_name": s.description.clone().unwrap_or_else(|| format!("Step {}", idx)),
                        "is_get_or_head": is_get_or_head,
                        "has_body": has_body,
                        "body": processed_body.value,
                        "body_is_dynamic": body_is_dynamic,
                        "_placeholders": processed_body.placeholders.iter().map(|p| format!("{:?}", p)).collect::<Vec<_>>(),
                    })
                }).collect::<Vec<_>>(),
            })
        }).collect();

        // Collect all placeholders from all steps
        for flow_data in &flows_data {
            if let Some(steps) = flow_data.get("steps").and_then(|s| s.as_array()) {
                for step in steps {
                    if let Some(placeholders_arr) =
                        step.get("_placeholders").and_then(|p| p.as_array())
                    {
                        for p_str in placeholders_arr {
                            if let Some(p_name) = p_str.as_str() {
                                // Parse placeholder from debug string
                                match p_name {
                                    "VU" => {
                                        all_placeholders.insert(DynamicPlaceholder::VU);
                                    }
                                    "Iteration" => {
                                        all_placeholders.insert(DynamicPlaceholder::Iteration);
                                    }
                                    "Timestamp" => {
                                        all_placeholders.insert(DynamicPlaceholder::Timestamp);
                                    }
                                    "UUID" => {
                                        all_placeholders.insert(DynamicPlaceholder::UUID);
                                    }
                                    "Random" => {
                                        all_placeholders.insert(DynamicPlaceholder::Random);
                                    }
                                    "Counter" => {
                                        all_placeholders.insert(DynamicPlaceholder::Counter);
                                    }
                                    "Date" => {
                                        all_placeholders.insert(DynamicPlaceholder::Date);
                                    }
                                    "VuIter" => {
                                        all_placeholders.insert(DynamicPlaceholder::VuIter);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }

        // Get required imports and globals based on placeholders used
        let required_imports = DynamicParamProcessor::get_required_imports(&all_placeholders);
        let required_globals = DynamicParamProcessor::get_required_globals(&all_placeholders);

        // Build invalid data config if error injection is enabled
        let invalid_data_config = self.build_invalid_data_config();
        let error_injection_enabled = invalid_data_config.is_some();
        let error_rate = self.error_rate.unwrap_or(0.0);
        let error_types: Vec<String> = invalid_data_config
            .as_ref()
            .map(|c| c.error_types.iter().map(|t| format!("{:?}", t)).collect())
            .unwrap_or_default();

        if error_injection_enabled {
            TerminalReporter::print_progress(&format!(
                "Error injection enabled ({}% rate)",
                (error_rate * 100.0) as u32
            ));
        }

        // Check if security testing is enabled
        let security_testing_enabled = self.security_testing_enabled();

        let (arrival_rate, arrival_time_unit_secs, arrival_rate_note) =
            self.crud_flow_rate_data(&flows)?;
        let data = serde_json::json!({
            "base_url": self.target,
            "flows": flows_data,
            "extract_fields": config.default_extract_fields,
            "duration_secs": duration_secs,
            "max_vus": self.vus,
            "arrival_rate": arrival_rate,
            "arrival_time_unit_secs": arrival_time_unit_secs,
            "arrival_rate_note": arrival_rate_note,
            "auth_header": self.auth,
            "custom_headers": custom_headers,
            "skip_tls_verify": self.skip_tls_verify,
            // Add missing template fields
            "stages": stages.iter().map(|s| serde_json::json!({
                "duration": s.duration,
                "target": s.target,
            })).collect::<Vec<_>>(),
            "threshold_percentile": self.threshold_percentile,
            "threshold_ms": self.threshold_ms,
            "max_error_rate": self.max_error_rate,
            "abort_on_error": self.abort_on_error,
            "abort_on_error_rate": self.abort_on_error_rate,
            "headers": headers_json,
            "dynamic_imports": required_imports,
            "dynamic_globals": required_globals,
            "extracted_values_output_path": self
                .output
                .join("crud_flow_extracted_values.json")
                .to_string_lossy(),
            // Error injection settings
            "error_injection_enabled": error_injection_enabled,
            "error_rate": error_rate,
            "error_types": error_types,
            // Security testing settings
            "security_testing_enabled": security_testing_enabled,
            "has_custom_headers": !custom_headers.is_empty(),
        });

        let mut script = handlebars
            .render_template(template, &data)
            .map_err(|e| BenchError::ScriptGenerationFailed(e.to_string()))?;

        // Enhance script with security testing support if enabled
        if security_testing_enabled {
            script =
                self.generate_enhanced_script(&script, Self::crud_requests_per_iteration(&flows))?;
        }

        // Validate the generated CRUD flow script
        TerminalReporter::print_progress("Validating CRUD flow script...");
        let validation_errors = K6ScriptGenerator::validate_script(&script);
        if !validation_errors.is_empty() {
            TerminalReporter::print_error("CRUD flow script validation failed");
            for error in &validation_errors {
                eprintln!("  {}", error);
            }
            return Err(BenchError::Other(format!(
                "CRUD flow script validation failed with {} error(s)",
                validation_errors.len()
            )));
        }

        TerminalReporter::print_success("CRUD flow script generated");

        // Write and execute script
        let script_path = if let Some(output) = &self.script_output {
            output.clone()
        } else {
            self.output.join("k6-crud-flow-script.js")
        };

        if let Some(parent) = script_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&script_path, &script)?;
        TerminalReporter::print_success(&format!("Script written to: {}", script_path.display()));

        if self.generate_only {
            println!("\nScript generated successfully. Run it with:");
            println!("  k6 run {}", script_path.display());
            return Ok(());
        }

        // Execute k6
        TerminalReporter::print_progress("Executing CRUD flow test...");
        let executor = K6Executor::new()?
            .with_local_ips(self.source_ips.join(","))
            .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
            .with_capture_logs(!self.no_k6_logs);
        std::fs::create_dir_all(&self.output)?;

        let results = executor.execute(&script_path, Some(&self.output), self.verbose).await?;

        let duration_secs = Self::parse_duration(&self.duration)?;
        TerminalReporter::print_summary_with_mode(&results, duration_secs, self.no_keep_alive);

        Ok(())
    }

    /// Execute OpenAPI 3.0.0 conformance testing mode
    /// #1788 — the load plan for a conformance run, or `None` for the default
    /// single pass.
    ///
    /// Load mode applies only to a custom-check-only run (`--conformance-custom`
    /// without `--spec`, not self-test) and only when `--vus`, `--rps`,
    /// `--iterations-per-sec` or `-d` was given explicitly. Built-in and spec-driven conformance stay one pass,
    /// for the reason #980 gave: that matrix is a correctness check (one probe
    /// per feature, some of them state-changing negatives), not traffic the
    /// user authored, and replaying it for a duration proves nothing.
    fn conformance_load_plan(&self) -> Result<Option<crate::conformance::load::LoadPlan>> {
        let in_scope = self.spec.is_empty()
            && (self.conformance_custom.is_some() || self.param_matrix.is_some())
            && !self.conformance_self_test;
        let plan = crate::conformance::load::LoadPlan::resolve(
            self.conformance_load.vus_explicit,
            self.vus,
            self.conformance_load.duration_explicit,
            Self::parse_duration(&self.duration)?,
            self.target_rps,
            self.target_ips,
            self.conformance_load.export_cap,
        )
        .map_err(BenchError::Other)?;
        if plan.is_some() && !in_scope {
            TerminalReporter::print_warning(
                "--vus, --rps, --iterations-per-sec and -d only apply to --conformance-custom \
                 runs without --spec; this conformance run stays a single pass.",
            );
            return Ok(None);
        }
        Ok(plan)
    }

    async fn execute_conformance_test(&self) -> Result<()> {
        use crate::conformance::generator::{ConformanceConfig, ConformanceGenerator};
        use crate::conformance::report::ConformanceReport;
        use crate::conformance::spec::ConformanceFeature;

        TerminalReporter::print_progress("OpenAPI 3.0.0 Conformance Testing Mode");

        // #1950: the CRS and baseline comparisons read one run's report;
        // per-target reports are not compared, so refuse rather than ignore.
        if (self.crs.is_some() || self.baseline.is_some()) && self.targets_file.is_some() {
            return Err(BenchError::Other(
                "--crs and --baseline compare a single-target run; they can't be used with \
                 --targets-file"
                    .into(),
            ));
        }

        let load_plan = self.conformance_load_plan()?;
        match &load_plan {
            Some(plan) => TerminalReporter::print_progress(&conformance_load_banner(
                plan,
                if self.use_k6 { "k6" } else { "native" },
                !self.conformance_load.vus_explicit
                    && (plan.rps.is_some() || plan.iterations_per_sec.is_some()),
            )),
            None => TerminalReporter::print_progress(CONFORMANCE_REPLACES_LOAD_ADVISORY),
        }

        // Parse category filter
        let categories = self.conformance_categories.as_ref().map(|cats_str| {
            cats_str
                .split(',')
                .filter_map(|s| {
                    let trimmed = s.trim();
                    if let Some(canonical) = ConformanceFeature::category_from_cli_name(trimmed) {
                        Some(canonical.to_string())
                    } else {
                        TerminalReporter::print_warning(&format!(
                            "Unknown conformance category: '{}'. Valid categories: {}",
                            trimmed,
                            ConformanceFeature::cli_category_names()
                                .iter()
                                .map(|(cli, _)| *cli)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                        None
                    }
                })
                .collect::<Vec<String>>()
        });

        // Parse custom headers from "Key: Value" format
        let custom_headers: Vec<(String, String)> = self
            .conformance_headers
            .iter()
            .filter_map(|h| {
                let (name, value) = h.split_once(':')?;
                Some((name.trim().to_string(), value.trim().to_string()))
            })
            .collect();

        if !custom_headers.is_empty() {
            TerminalReporter::print_progress(&format!(
                "Using {} custom header(s) for authentication",
                custom_headers.len()
            ));
        }

        if self.conformance_delay_ms > 0 {
            TerminalReporter::print_progress(&format!(
                "Using {}ms delay between conformance requests",
                self.conformance_delay_ms
            ));
        }

        // Ensure output dir exists so canonicalize works for the report path
        std::fs::create_dir_all(&self.output)?;

        let config = ConformanceConfig {
            target_url: self.target.clone(),
            api_key: self.conformance_api_key.clone(),
            basic_auth: self.conformance_basic_auth.clone(),
            skip_tls_verify: self.skip_tls_verify,
            categories,
            base_path: self.base_path.clone(),
            custom_headers,
            output_dir: Some(self.output.clone()),
            all_operations: self.conformance_all_operations,
            custom_checks_file: self.conformance_custom.clone(),
            request_delay_ms: self.conformance_delay_ms,
            custom_filter: self.conformance_custom_filter.clone(),
            export_requests: self.export_requests,
            validate_requests: self.validate_requests,
        };

        // Branch: spec-driven mode vs reference mode
        // Annotate operations if spec is provided (used by both native and k6 paths)
        // Round 18.1 — resolve the spec's base path so the self-test
        // path can prepend it to every URL. Pre-fix, self-test
        // ignored `--base-path /api` and hit the bare spec path,
        // returning 404 for every request on specs whose server is
        // proxied behind a base prefix.
        let mut resolved_base_path: Option<String> = None;
        let annotated_ops = if !self.spec.is_empty() {
            TerminalReporter::print_progress("Spec-driven conformance mode: analyzing spec...");
            let parser = SpecParser::from_file(&self.spec[0]).await?;
            resolved_base_path = self.resolve_base_path(&parser);

            // Issue #79 round 12 — Srikanth ran `--conformance --operations "GET,POST"`
            // and saw DELETE/PATCH exercised anyway. Conformance silently ignored
            // the filter. Apply it (and `--exclude-operations`) the same way the
            // regular bench path does so users can scope the run.
            let mut operations = if let Some(filter) = &self.operations {
                parser.filter_operations(filter)?
            } else {
                parser.get_operations()
            };
            if let Some(exclude) = &self.exclude_operations {
                let before_count = operations.len();
                operations = parser.exclude_operations(operations, exclude)?;
                let excluded_count = before_count - operations.len();
                if excluded_count > 0 {
                    TerminalReporter::print_progress(&format!(
                        "Excluded {} operations matching '{}'",
                        excluded_count, exclude
                    ));
                }
            }

            let annotated =
                crate::conformance::spec_driven::SpecDrivenConformanceGenerator::annotate_operations(
                    &operations,
                    parser.spec(),
                );
            TerminalReporter::print_success(&format!(
                "Analyzed {} operations, found {} feature annotations",
                operations.len(),
                annotated.iter().map(|a| a.features.len()).sum::<usize>()
            ));
            Some(annotated)
        } else {
            None
        };

        // Issue #79 round 13 (4) — `--conformance-self-test` replaces
        // the standard conformance run with a positive + per-category
        // negative driver that verifies the server actually rejects
        // bad requests with 4xx. Wires the spec-annotated operations
        // through `conformance::self_test::run_self_test` and prints
        // the resulting pass/fail matrix.
        if self.conformance_self_test {
            let Some(ops) = annotated_ops else {
                TerminalReporter::print_error(
                    "--conformance-self-test requires --spec; no operations to test",
                );
                return Ok(());
            };
            let cfg = crate::conformance::self_test::SelfTestConfig {
                target_url: self.target.clone(),
                skip_tls_verify: self.skip_tls_verify,
                timeout: std::time::Duration::from_secs(30),
                // `custom_headers` was already moved into the
                // `ConformanceConfig` above; re-derive from `self` so
                // we don't borrow it twice.
                extra_headers: self
                    .conformance_headers
                    .iter()
                    .filter_map(|h| {
                        let (n, v) = h.split_once(':')?;
                        Some((n.trim().to_string(), v.trim().to_string()))
                    })
                    .collect(),
                delay_between_requests: std::time::Duration::from_millis(self.conformance_delay_ms),
                // Round 18.1 — honour `--base-path` (or the spec's
                // own first server prefix) so a deployment served
                // under a path-prefix doesn't 404 every positive.
                base_path: resolved_base_path.clone(),
                // Round 18.5 — GEODB multi-source-IP. Parse CLI IP
                // lists (malformed entries log a warning and are
                // dropped). Empty lists keep pre-18.5 behaviour.
                source_ips: parse_ip_list(&self.source_ips, "source-ip"),
                geo_source_ips: parse_ip_list(&self.geo_source_ips, "geo-source-ip"),
                geo_source_headers: if self.geo_source_headers.is_empty() {
                    crate::conformance::self_test::default_geo_source_headers()
                } else {
                    self.geo_source_headers.clone()
                },
                // Round 23 (c-iii) — opt-in request/response capture.
                // Constructed here so the sink Arc outlives the run and
                // we can drain it for the JSONL write below.
                capture: if self.conformance_self_test_capture
                    || self.validate_response_schemas
                    || self.validate_requests
                {
                    // Schema validation reads the captured response
                    // body, so opt the user into capture implicitly
                    // when they ask for validation. The on-disk
                    // JSONL/HTML files only get written if the user
                    // also passed `--conformance-self-test-capture`.
                    // Round 56 (#79) — `--validate-requests` reads the
                    // captured *request* the same way, so enable capture
                    // for it too. Without this, `--validate-requests` on
                    // a self-test run had no in-memory requests to walk
                    // and silently wrote no violations file.
                    Some(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
                } else {
                    None
                },
                validate_response_schemas: self.validate_response_schemas,
                // Round 33 (#823) — basename of the spec, stamped on
                // every capture entry so the per-endpoint summary can
                // attribute rows back to the right spec on multi-spec
                // runs. Falls back to the full path string if the
                // basename can't be derived.
                spec_label: self.spec.first().map(|p| {
                    p.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned())
                }),
                // Round 47 (#79) — always allocate the network-events
                // sink for self-test so the file is always written
                // (empty array when nothing failed — the cleanest
                // possible signal that connectivity stayed up). Caller
                // pays one Arc clone per probe, which is in the noise
                // next to the HTTP round-trip.
                network_events: Some(std::sync::Arc::new(std::sync::Mutex::new(Vec::new()))),
                current_iteration: 1,
            };
            let capture_sink = cfg.capture.clone();
            let network_events_sink = cfg.network_events.clone();
            TerminalReporter::print_progress(&format!(
                "Self-test mode: driving {} operations with positive + per-category negative cases",
                ops.len()
            ));
            // Round 47 (#79) — repeat the matrix per --conformance-
            // self-test-iterations / --conformance-self-test-duration.
            // Duration wins when both are set; iterations becomes the
            // floor so the matrix always runs at least the configured
            // number of times. Reports from each iteration are merged
            // by the per-category counter sum on the report itself.
            let target_iterations = self.conformance_self_test_iterations.max(1);
            let duration_budget = self
                .conformance_self_test_duration
                .as_ref()
                .map(|s| Self::parse_duration(s))
                .transpose()?
                .map(std::time::Duration::from_secs);
            let start = std::time::Instant::now();
            // Round 49 (#79) — Srikanth on 0.3.193: a 5m budget ran
            // 5:46 because the loop only checked the deadline AFTER a
            // full iteration completed. Pass the absolute deadline
            // into `run_self_test_with_deadline` so the runner can
            // break out mid-iteration the moment the budget elapses.
            // Iterations bound stays inclusive (so a duration-only run
            // doesn't loop forever on a fast spec) but stops EARLY when
            // the deadline hits first.
            let deadline = duration_budget.map(|d| start + d);
            // Round 49 — stamp `current_iteration` on cfg before each
            // pass so CaseCapture's `iteration` field carries the
            // loop counter (1-indexed).
            let mut cfg = cfg;
            cfg.current_iteration = 1;
            let mut report =
                crate::conformance::self_test::run_self_test_with_deadline(&ops, &cfg, deadline)
                    .await
                    .map_err(|e| BenchError::Other(format!("self-test client error: {e}")))?;
            let mut iter_done: u32 = 1;
            loop {
                let by_iter = iter_done >= target_iterations;
                let by_dur = duration_budget.map(|d| start.elapsed() >= d).unwrap_or(true);
                if by_iter && by_dur {
                    break;
                }
                cfg.current_iteration = iter_done.saturating_add(1);
                let next = crate::conformance::self_test::run_self_test_with_deadline(
                    &ops, &cfg, deadline,
                )
                .await
                .map_err(|e| BenchError::Other(format!("self-test client error: {e}")))?;
                report.merge_iteration(next);
                iter_done = iter_done.saturating_add(1);
            }
            if iter_done > 1 {
                TerminalReporter::print_progress(&format!(
                    "Self-test repeated {} iteration(s) ({:.1?} elapsed)",
                    iter_done,
                    start.elapsed(),
                ));
            }
            // Round 23 (c-iii) — drain the capture sink into a JSONL
            // file next to the JSON/HTML report. One CaseCapture per
            // line so the file is grep-able / streamable. Round 24
            // (d) — also emit a self-contained HTML viewer at
            // `conformance-self-test-requests.html` for users who
            // want to browse the capture without piping through `jq`.
            // Round 32 (#79 / Srikanth) — derive the per-endpoint
            // traffic summary from the same in-memory capture sink so
            // we don't re-parse the JSONL from disk later.
            let per_endpoint_summary: Vec<
                crate::conformance::per_endpoint_summary::PerEndpointSummary,
            >;
            if let Some(sink) = capture_sink {
                if let Ok(guard) = sink.lock() {
                    let jsonl_path = self.output.join("conformance-self-test-requests.jsonl");
                    let mut lines = String::with_capacity(guard.len() * 256);
                    for entry in guard.iter() {
                        if let Ok(line) = serde_json::to_string(entry) {
                            lines.push_str(&line);
                            lines.push('\n');
                        }
                    }
                    let _ = std::fs::write(&jsonl_path, lines);
                    let html_path = self.output.join("conformance-self-test-requests.html");
                    let html =
                        crate::conformance::capture_html::render_capture_html(guard.as_slice());
                    let _ = std::fs::write(&html_path, html);

                    // Round 32 — per-endpoint summary derived once from
                    // the same slice. Written as a JSON sidecar for
                    // automation and spliced into the HTML report below.
                    per_endpoint_summary =
                        crate::conformance::per_endpoint_summary::build_summary(guard.as_slice());
                    let summary_path = self.output.join("conformance-per-endpoint.json");
                    if let Ok(json) = serde_json::to_string_pretty(&per_endpoint_summary) {
                        let _ = std::fs::write(&summary_path, json);
                        TerminalReporter::print_progress(&format!(
                            "Self-test request/response capture written to {} ({} entries) + {} + {}",
                            jsonl_path.display(),
                            guard.len(),
                            html_path.display(),
                            summary_path.display(),
                        ));
                    } else {
                        TerminalReporter::print_progress(&format!(
                            "Self-test request/response capture written to {} ({} entries) + {}",
                            jsonl_path.display(),
                            guard.len(),
                            html_path.display(),
                        ));
                    }
                } else {
                    per_endpoint_summary = Vec::new();
                }
            } else {
                per_endpoint_summary = Vec::new();
            }
            TerminalReporter::print_progress(&report.render_summary());
            // Round 47 (#79) — drain the self-test wire-level
            // network-events sink into `conformance-network-events.json`
            // so the user has the same grep-able file the native
            // executor's r46 path produces. Empty array when nothing
            // failed (the cleanest signal that connectivity stayed up
            // throughout the run).
            if let Some(sink) = network_events_sink {
                if let Ok(guard) = sink.lock() {
                    let path = self.output.join("conformance-network-events.json");
                    if let Ok(json) = serde_json::to_string_pretty(&*guard) {
                        let _ = std::fs::write(&path, json);
                        if guard.is_empty() {
                            TerminalReporter::print_progress(
                                "No wire-level network failures during self-test (file written empty)",
                            );
                        } else {
                            TerminalReporter::print_warning(&format!(
                                "Recorded {} wire-level network event(s) to {}",
                                guard.len(),
                                path.display()
                            ));
                        }
                    }
                }
            }
            // Persist the JSON report alongside the regular conformance
            // report so it's grep-able next to the buffer dump from the
            // admin endpoint.
            let json_path = self.output.join("conformance-self-test.json");
            if let Ok(json) = serde_json::to_string_pretty(&report.to_json_value()) {
                let _ = std::fs::write(&json_path, json);
                TerminalReporter::print_progress(&format!(
                    "Self-test report written to {}",
                    json_path.display()
                ));
            }
            // Round 58 (#79) — write the "definite issues" sidecar so the
            // unambiguous problems are grep-able / automatable without eyeballing
            // the caught/missed rollup.
            let issues = report.definite_issues();
            let issues_path = self.output.join("conformance-definite-issues.json");
            if let Ok(json) = serde_json::to_string_pretty(&issues) {
                if std::fs::write(&issues_path, json).is_ok() && !issues.is_empty() {
                    TerminalReporter::print_warning(&format!(
                        "{} definite issue(s) — see {}",
                        issues.len(),
                        issues_path.display()
                    ));
                }
            }
            // Round 59 (#79) — owasp injection payloads the target accepted, so
            // a WAF tester can grep which URLs let which payloads through.
            let owasp_accepted = report.owasp_accepted_probes();
            if !owasp_accepted.is_empty() {
                let owasp_path = self.output.join("conformance-owasp-accepted.json");
                if let Ok(json) = serde_json::to_string_pretty(&owasp_accepted) {
                    if std::fs::write(&owasp_path, json).is_ok() {
                        TerminalReporter::print_warning(&format!(
                            "{} owasp injection probe(s) accepted by the target — see {}",
                            owasp_accepted.len(),
                            owasp_path.display()
                        ));
                    }
                }
            }
            // Round 18.1 — surface the "every positive failed with
            // the same status" case loudly. Without this, a user
            // who forgot `--base-path /api` saw 404 for every
            // request, but the per-category negative rollup looked
            // all-green (because 404 is in the 4xx range the
            // negatives expect). Now the run is correctly called
            // out as misconfigured before showing the (meaningless)
            // negative results.
            if let Some(status) = report.detect_target_misconfiguration() {
                let hint = match status {
                    404 => " Likely cause: spec paths don't match deployed routes — check --base-path and the spec's `servers` block.",
                    401 | 403 => " Likely cause: authentication header is missing or invalid — check --conformance-header.",
                    _ => "",
                };
                TerminalReporter::print_warning(&format!(
                    "Self-test misconfiguration: every positive case returned {status}.{hint} Negative results below are meaningless under this condition."
                ));
            } else if !report.all_passed() {
                TerminalReporter::print_warning(
                    "Self-test detected gaps — server let through at least one request that should have been a 4xx",
                );
            } else {
                TerminalReporter::print_success(
                    "Self-test passed — all positive cases accepted and all negative cases rejected",
                );
            }
            // Round 17.6 — emit a self-contained HTML report alongside
            // the JSON. Groups by category and surfaces the missed-
            // negative list directly so a user doesn't need to grep
            // through the JSON to find which routes failed which
            // checks. Optionally folds in a round-17.4 spec audit
            // report if one exists in the same output directory.
            let html_path = self.output.join("conformance-report.html");
            let audit_path = self.output.join("conformance-spec-audit.json");
            let audit_value = std::fs::read_to_string(&audit_path)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
            // Round 21.1 — `--report-missed-cap N` lets the user
            // override the default 200-row HTML drill-down cap.
            // `--report-missed-cap 0` maps to `None` (no cap; show
            // everything). The JSON report always has the full set.
            let render_opts = crate::conformance::report_html::RenderOptions {
                missed_cap: match self.report_missed_cap {
                    Some(0) => None,
                    Some(n) => Some(n as usize),
                    None => Some(200),
                },
            };
            let mut html = crate::conformance::report_html::render_html_with_options(
                &report,
                audit_value.as_ref(),
                &render_opts,
            );
            // Round 32 (#79 / Srikanth) — splice the per-endpoint
            // summary just before the closing `</body>` so it lands at
            // the bottom of the report. Empty summary renders as an
            // empty string so we don't even introduce an extra newline
            // when there were no captures.
            let summary_section = crate::conformance::per_endpoint_summary::render_html_section(
                &per_endpoint_summary,
            );
            if !summary_section.is_empty() {
                if let Some(idx) = html.rfind("</body>") {
                    html.insert_str(idx, &summary_section);
                } else {
                    html.push_str(&summary_section);
                }
            }
            if std::fs::write(&html_path, html).is_ok() {
                TerminalReporter::print_progress(&format!(
                    "HTML report written to {}",
                    html_path.display()
                ));
            }

            // Round 56 (#79) — Srikanth on 0.3.203: "parameter violations
            // are still absent from the logs." Root cause: the SINGLE-target
            // self-test returned here without ever walking the emitted
            // requests. Only the r49 multi-target self-test path (the
            // `--targets-file` workflow) called the validator. Mirror that
            // wiring here so a plain single-target self-test also writes
            // `conformance-request-violations.json`. The validator reads the
            // capture we just drained to the JSONL; my r56 change to
            // `request_validator.rs` records each `parameters:*` negative as
            // a `parameter_negative_probe` even when the emitted request is
            // spec-valid (so the three parameter probes stop being silent).
            if self.validate_requests && !self.spec.is_empty() {
                let n = crate::conformance::request_validator::validate_emitted_requests_with_base_path(
                    &self.spec,
                    &self.output,
                    self.base_path.as_deref(),
                )
                .await?;
                if n > 0 {
                    TerminalReporter::print_warning(&format!(
                        "{} emitted request(s) recorded against the spec — see conformance-request-violations.json",
                        n
                    ));
                }
            }
            // `--conformance-fail-on`: the report is on disk, so now decide
            // whether this run may pass.
            if let Some(reason) = self.conformance_fail_on.failure(&report) {
                return Err(BenchError::ConformanceGateFailed(reason));
            }
            return Ok(());
        }

        // Request validation against OpenAPI spec (if --validate-requests is set)
        if self.validate_requests && !self.spec.is_empty() {
            TerminalReporter::print_progress("Validating requests against OpenAPI spec...");
            let violation_count = crate::conformance::request_validator::run_request_validation(
                &self.spec,
                self.conformance_custom.as_deref(),
                self.base_path.as_deref(),
                &self.output,
            )
            .await?;
            if violation_count > 0 {
                TerminalReporter::print_warning(&format!(
                    "{} request validation violation(s) found — see conformance-request-violations.json",
                    violation_count
                ));
            } else {
                TerminalReporter::print_success("All requests conform to the OpenAPI spec");
            }
        }

        // If generate-only OR --use-k6, use the k6 script generation path
        if self.generate_only || self.use_k6 {
            let script = if let Some(annotated) = &annotated_ops {
                let gen = crate::conformance::spec_driven::SpecDrivenConformanceGenerator::new(
                    config,
                    annotated.clone(),
                );
                let op_count = gen.operation_count();
                let (script, check_count) = gen.generate()?;
                TerminalReporter::print_success(&format!(
                    "Conformance: {} operations analyzed, {} unique checks generated",
                    op_count, check_count
                ));
                script
            } else {
                let generator = ConformanceGenerator::new(config).with_load(load_plan.clone());
                generator.generate()?
            };

            let script_path = self.output.join("k6-conformance.js");
            std::fs::write(&script_path, &script).map_err(|e| {
                BenchError::Other(format!("Failed to write conformance script: {}", e))
            })?;
            TerminalReporter::print_success(&format!(
                "Conformance script generated: {}",
                script_path.display()
            ));

            if self.generate_only {
                println!("\nScript generated. Run with:");
                println!("  k6 run {}", script_path.display());
                return Ok(());
            }

            // --use-k6: execute via k6
            if !K6Executor::is_k6_installed() {
                TerminalReporter::print_error("k6 is not installed");
                TerminalReporter::print_warning(
                    "Install k6 from: https://k6.io/docs/get-started/installation/",
                );
                return Err(BenchError::K6NotFound);
            }

            K6Executor::warn_if_pre_v1().await;
            TerminalReporter::print_progress("Running conformance tests via k6...");
            let executor = K6Executor::new()?
                .with_local_ips(self.source_ips.join(","))
                .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
                .with_capture_logs(!self.no_k6_logs);
            executor.execute(&script_path, Some(&self.output), self.verbose).await?;

            let report_path = self.output.join("conformance-report.json");
            if report_path.exists() {
                if self.crs.is_some() || self.baseline.is_some() {
                    let mut report_value = crate::conformance::crs::read_json(&report_path)?;
                    self.apply_waf_comparisons(&mut report_value)?;
                    std::fs::write(&report_path, serde_json::to_string_pretty(&report_value)?)?;
                }
                let report = ConformanceReport::from_file(&report_path)?;
                report.print_report_with_options(self.conformance_all_operations);
                self.save_conformance_report(&report, &report_path)?;
            } else {
                TerminalReporter::print_warning(
                    "Conformance report not generated (k6 handleSummary may not have run)",
                );
            }

            // Round 44 (#79) — Srikanth on 0.3.188: "Any reason why
            // validate-requests in mockforge client are not catching
            // all this query param or body params or path params
            // violation issues and record in conformance-request-
            // failure logs?" The custom-YAML validator only checks
            // the YAML shape at config time. Now, when both
            // `--validate-requests` and `--export-requests` are set,
            // also walk the emitted `conformance-requests.json` and
            // validate each actual wire-level request against the
            // spec. Violations are appended to
            // `conformance-request-violations.json`.
            if self.validate_requests && self.export_requests && !self.spec.is_empty() {
                let n = crate::conformance::request_validator::validate_emitted_requests_with_base_path(
                    &self.spec,
                    &self.output,
                    self.base_path.as_deref(),
                )
                .await?;
                if n > 0 {
                    TerminalReporter::print_warning(&format!(
                        "{} emitted request(s) violated the spec — see conformance-request-violations.json",
                        n
                    ));
                }
            }

            return Ok(());
        }

        // Default: Native Rust executor (no k6 dependency)
        TerminalReporter::print_progress("Running conformance tests (native executor)...");

        let mut executor = crate::conformance::executor::NativeConformanceExecutor::new(config)?;

        // Round 39 (#79) — when the user passed `--conformance-custom`
        // WITHOUT `--spec` and without `--conformance-self-test`, fire
        // only the YAML's checks. The built-in 47 reference checks
        // (`param:path:string`, etc.) hit `/conformance/...` paths that
        // do not exist on a real target, so a custom-only run against
        // a remote API produced a flood of irrelevant 404s in the
        // request log. Srikanth on 0.3.183: "In the exported request I
        // see it is sending request to api/conformance/params/hello
        // and some other URLs".
        let custom_only = annotated_ops.is_none()
            && (self.conformance_custom.is_some() || self.param_matrix.is_some());
        executor = if let Some(annotated) = &annotated_ops {
            executor.with_spec_driven_checks(annotated)
        } else if custom_only {
            executor
        } else {
            executor.with_reference_checks()
        };
        executor = executor.with_custom_checks()?;
        if let Some(matrix) = &self.param_matrix {
            executor = executor.with_custom_checks_from_config(matrix.to_custom_config())?;
        }
        executor = executor.with_load(load_plan.clone());
        warn_if_wire_checks_under_load(&executor, load_plan.is_some());

        TerminalReporter::print_success(&format!(
            "Executing {} conformance checks...",
            executor.check_count()
        ));

        let report = executor.execute().await?;
        warn_if_below_rps(&report);
        report.print_report_with_options(self.conformance_all_operations);

        // Save failure details to a separate file for easy debugging
        let failure_details = report.failure_details();
        if !failure_details.is_empty() {
            let details_path = self.output.join("conformance-failure-details.json");
            if let Ok(json) = serde_json::to_string_pretty(&failure_details) {
                let _ = std::fs::write(&details_path, json);
                TerminalReporter::print_success(&format!(
                    "Failure details saved to: {}",
                    details_path.display()
                ));
            }
        }

        // Save report
        let report_path = self.output.join("conformance-report.json");
        let mut report_value = report.to_json();
        self.apply_waf_comparisons(&mut report_value)?;
        let report_json = serde_json::to_string_pretty(&report_value)
            .map_err(|e| BenchError::Other(format!("Failed to serialize report: {}", e)))?;
        std::fs::write(&report_path, &report_json)
            .map_err(|e| BenchError::Other(format!("Failed to write report: {}", e)))?;
        TerminalReporter::print_success(&format!("Report saved to: {}", report_path.display()));

        self.save_conformance_report(&report, &report_path)?;

        // Round 45 (#79) — Srikanth on 0.3.189: "I am still not seeing
        // any conformance failure logs or conformance-request logs are
        // also not capturing any failures info." His command does NOT
        // pass `--use-k6`, so the round-44 wiring (which only ran on
        // the k6 branch) never fired. Mirror the same retrospective
        // pass here: when both `--validate-requests` and
        // `--export-requests` are set, walk the native executor's
        // freshly-written `conformance-requests.json` and validate
        // each emitted request against the spec. Violations are
        // appended to `conformance-request-violations.json`.
        if self.validate_requests && self.export_requests && !self.spec.is_empty() {
            let n =
                crate::conformance::request_validator::validate_emitted_requests_with_base_path(
                    &self.spec,
                    &self.output,
                    self.base_path.as_deref(),
                )
                .await?;
            if n > 0 {
                TerminalReporter::print_warning(&format!(
                    "{} emitted request(s) violated the spec — see conformance-request-violations.json",
                    n
                ));
            }
        }

        Ok(())
    }

    /// Save conformance report in the requested format (SARIF or JSON copy)
    /// `--crs` / `--baseline` (#1950): compare a custom-conformance run of the
    /// WAF false-positive pack with a CRS reference column and/or an earlier
    /// report, print the result and add it to the JSON report.
    fn apply_waf_comparisons(&self, report_value: &mut serde_json::Value) -> Result<()> {
        use crate::conformance::crs;
        if self.crs.is_none() && self.baseline.is_none() {
            return Ok(());
        }
        let Some(checks) = self.conformance_custom.as_ref() else {
            return Err(BenchError::Other(
                "--crs and --baseline require --conformance-custom".into(),
            ));
        };
        let current = crs::custom_outcomes(report_value);
        if let Some(version) = &self.crs {
            let reference_path = self.crs_reference.clone().unwrap_or_else(|| {
                let checks_dir = if checks.is_dir() {
                    checks.as_path()
                } else {
                    checks.parent().unwrap_or(Path::new("."))
                };
                checks_dir.join("..").join("tools").join("crs-reference.json")
            });
            let reference = crs::read_json(&reference_path)?;
            let comparison = crs::compare_crs(&current, &reference, version)?;
            TerminalReporter::print_progress(&format!("CRS {version} reference comparison:"));
            for item in &comparison.cases {
                let line = format!(
                    "  {}: observed {}, reference {}",
                    item.case,
                    crs::outcome(item.observed_blocked),
                    crs::outcome(item.expected_blocked),
                );
                if item.matches {
                    TerminalReporter::print_progress(&line);
                } else {
                    TerminalReporter::print_warning(&format!("{line}  MISMATCH"));
                }
            }
            TerminalReporter::print_success(&format!(
                "CRS {version}: {} match, {} mismatch, {} without a reference entry",
                comparison.matches,
                comparison.mismatches,
                comparison.missing.len()
            ));
            report_value["crs_comparison"] = serde_json::to_value(comparison)?;
        }
        if let Some(path) = &self.baseline {
            let baseline = crs::read_json(path)?;
            let changed = crs::compare_baseline(&current, &baseline);
            TerminalReporter::print_success(&format!(
                "Baseline {}: {} case(s) changed",
                path.display(),
                changed.len()
            ));
            for (case, was, now) in &changed {
                TerminalReporter::print_warning(&format!(
                    "  {case}: {} -> {}",
                    crs::outcome(*was),
                    crs::outcome(*now)
                ));
            }
            report_value["baseline_diff"] = serde_json::json!({
                "changed": changed
                    .iter()
                    .map(|(case, was, now)| serde_json::json!({
                        "case": case, "was_blocked": was, "is_blocked": now
                    }))
                    .collect::<Vec<_>>()
            });
        }
        Ok(())
    }

    fn save_conformance_report(
        &self,
        report: &crate::conformance::report::ConformanceReport,
        report_path: &Path,
    ) -> Result<()> {
        if self.conformance_report_format == "sarif" {
            use crate::conformance::sarif::ConformanceSarifReport;
            ConformanceSarifReport::write(report, &self.target, &self.conformance_report)?;
            TerminalReporter::print_success(&format!(
                "SARIF report saved to: {}",
                self.conformance_report.display()
            ));
        } else if self.conformance_report != *report_path {
            std::fs::copy(report_path, &self.conformance_report)?;
            TerminalReporter::print_success(&format!(
                "Report saved to: {}",
                self.conformance_report.display()
            ));
        }
        Ok(())
    }

    /// Round 48 (#79) — Srikanth on 0.3.192: "I ran following commands
    /// to test conformance-sef-test duration, but the test ended
    /// immediately" with `--targets-file vs_list1.json`. The multi-
    /// target dispatch returned before reaching the round-47 self-test
    /// iteration loop. This helper runs the self-test driver against
    /// every target listed in `targets_file` honouring the same
    /// `--conformance-self-test-iterations` and `--conformance-self-
    /// test-duration` knobs the single-target path got. One self-test
    /// report file per target plus a `conformance-network-events.json`
    /// per target so a user can attribute wire failures back to the
    /// target they happened against.
    async fn execute_multi_target_self_test(&self, targets_file: &Path) -> Result<()> {
        use crate::conformance::self_test::SelfTestConfig;

        TerminalReporter::print_progress("Multi-target conformance self-test mode");
        let targets = parse_targets_file(targets_file)?;
        if targets.is_empty() {
            return Err(BenchError::Other("No targets found in file".to_string()));
        }
        TerminalReporter::print_success(&format!("Loaded {} target(s)", targets.len()));

        // Spec is shared across targets — load once.
        let annotated_ops = if !self.spec.is_empty() {
            let parser = SpecParser::from_file(&self.spec[0]).await?;
            let operations = parser.get_operations();
            Some(
                crate::conformance::spec_driven::SpecDrivenConformanceGenerator::annotate_operations(
                    &operations,
                    parser.spec(),
                ),
            )
        } else {
            return Err(BenchError::Other("--conformance-self-test requires --spec".to_string()));
        };
        let Some(ops) = annotated_ops else {
            unreachable!()
        };

        std::fs::create_dir_all(&self.output)?;
        let resolved_base_path = self.base_path.clone();
        let target_iterations = self.conformance_self_test_iterations.max(1);
        let duration_budget = self
            .conformance_self_test_duration
            .as_ref()
            .map(|s| Self::parse_duration(s))
            .transpose()?
            .map(std::time::Duration::from_secs);

        // Failures of `--conformance-fail-on`, one per target, reported after
        // every target has been tested.
        let mut gate_failures: Vec<String> = Vec::new();

        for (idx, target) in targets.iter().enumerate() {
            let target_dir = self.output.join(format!("target_{}", idx));
            std::fs::create_dir_all(&target_dir)?;
            TerminalReporter::print_progress(&format!(
                "[target {}/{}] {}",
                idx + 1,
                targets.len(),
                target.url
            ));

            let merged_headers: Vec<(String, String)> = self
                .conformance_headers
                .iter()
                .filter_map(|h| {
                    let (n, v) = h.split_once(':')?;
                    Some((n.trim().to_string(), v.trim().to_string()))
                })
                .collect();

            let cfg = SelfTestConfig {
                target_url: target.url.clone(),
                skip_tls_verify: self.skip_tls_verify,
                timeout: std::time::Duration::from_secs(30),
                extra_headers: merged_headers,
                delay_between_requests: std::time::Duration::from_millis(self.conformance_delay_ms),
                base_path: resolved_base_path.clone(),
                source_ips: parse_ip_list(&self.source_ips, "source-ip"),
                geo_source_ips: parse_ip_list(&self.geo_source_ips, "geo-source-ip"),
                geo_source_headers: if self.geo_source_headers.is_empty() {
                    crate::conformance::self_test::default_geo_source_headers()
                } else {
                    self.geo_source_headers.clone()
                },
                capture: if self.conformance_self_test_capture
                    || self.validate_response_schemas
                    || self.validate_requests
                {
                    // Round 56 (#79) — mirror the single-target path: the
                    // per-target request validator needs the captured
                    // requests, so `--validate-requests` implies capture.
                    Some(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
                } else {
                    None
                },
                validate_response_schemas: self.validate_response_schemas,
                spec_label: self.spec.first().map(|p| {
                    p.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned())
                }),
                network_events: Some(std::sync::Arc::new(std::sync::Mutex::new(Vec::new()))),
                current_iteration: 1,
            };
            let capture_sink = cfg.capture.clone();
            let network_events_sink = cfg.network_events.clone();

            let start = std::time::Instant::now();
            // Round 49 — pass an absolute deadline down so the loop
            // can break out mid-iteration once the budget elapses
            // instead of overshooting by a full pass.
            let deadline = duration_budget.map(|d| start + d);
            // Round 49 — stamp `current_iteration` on cfg before each
            // pass so CaseCapture's `iteration` field carries the
            // loop counter (1-indexed).
            let mut cfg = cfg;
            cfg.current_iteration = 1;
            let mut report =
                crate::conformance::self_test::run_self_test_with_deadline(&ops, &cfg, deadline)
                    .await
                    .map_err(|e| BenchError::Other(format!("self-test client error: {e}")))?;
            let mut iter_done: u32 = 1;
            loop {
                let by_iter = iter_done >= target_iterations;
                let by_dur = duration_budget.map(|d| start.elapsed() >= d).unwrap_or(true);
                if by_iter && by_dur {
                    break;
                }
                cfg.current_iteration = iter_done.saturating_add(1);
                let next = crate::conformance::self_test::run_self_test_with_deadline(
                    &ops, &cfg, deadline,
                )
                .await
                .map_err(|e| BenchError::Other(format!("self-test client error: {e}")))?;
                report.merge_iteration(next);
                iter_done = iter_done.saturating_add(1);
            }
            if iter_done > 1 {
                TerminalReporter::print_progress(&format!(
                    "  ran {} iteration(s) in {:.1?}",
                    iter_done,
                    start.elapsed(),
                ));
            }

            // Drain the per-target sinks.
            if let Some(sink) = capture_sink {
                if let Ok(guard) = sink.lock() {
                    let jsonl = target_dir.join("conformance-self-test-requests.jsonl");
                    let mut lines = String::with_capacity(guard.len() * 256);
                    for entry in guard.iter() {
                        if let Ok(line) = serde_json::to_string(entry) {
                            lines.push_str(&line);
                            lines.push('\n');
                        }
                    }
                    let _ = std::fs::write(&jsonl, lines);
                }
            }
            if let Some(sink) = network_events_sink {
                if let Ok(guard) = sink.lock() {
                    let path = target_dir.join("conformance-network-events.json");
                    if let Ok(json) = serde_json::to_string_pretty(&*guard) {
                        let _ = std::fs::write(&path, json);
                        if !guard.is_empty() {
                            TerminalReporter::print_warning(&format!(
                                "  recorded {} wire-level network event(s)",
                                guard.len()
                            ));
                        }
                    }
                }
            }

            let json_path = target_dir.join("conformance-self-test.json");
            if let Ok(json) = serde_json::to_string_pretty(&report.to_json_value()) {
                let _ = std::fs::write(&json_path, json);
            }
            // Round 58 (#79) — per-target "definite issues" sidecar (mirror of
            // the single-target path).
            let issues = report.definite_issues();
            if let Ok(json) = serde_json::to_string_pretty(&issues) {
                let issues_path = target_dir.join("conformance-definite-issues.json");
                if std::fs::write(&issues_path, json).is_ok() && !issues.is_empty() {
                    TerminalReporter::print_warning(&format!(
                        "  {} definite issue(s) — see {}",
                        issues.len(),
                        issues_path.display()
                    ));
                }
            }
            // Round 59 (#79) — per-target owasp-accepted sidecar (mirror).
            let owasp_accepted = report.owasp_accepted_probes();
            if !owasp_accepted.is_empty() {
                if let Ok(json) = serde_json::to_string_pretty(&owasp_accepted) {
                    let owasp_path = target_dir.join("conformance-owasp-accepted.json");
                    if std::fs::write(&owasp_path, json).is_ok() {
                        TerminalReporter::print_warning(&format!(
                            "  {} owasp injection probe(s) accepted by the target — see {}",
                            owasp_accepted.len(),
                            owasp_path.display()
                        ));
                    }
                }
            }
            TerminalReporter::print_progress(&report.render_summary());

            if let Some(reason) = self.conformance_fail_on.failure(&report) {
                gate_failures.push(format!("{}: {reason}", target.url));
            }

            // Round 49 (#79) — Srikanth on 0.3.193: "I am not seeing
            // any violation requests logs when running [self-test
            // + --targets-file]". `validate_emitted_requests` was
            // only wired into the bench-export path; self-test
            // writes its captures to `conformance-self-test-
            // requests.jsonl` instead. The validator now reads that
            // file too (see the JSONL branch in request_validator.rs),
            // so we just need to invoke it here per-target.
            if self.validate_requests {
                let n = crate::conformance::request_validator::validate_emitted_requests_with_base_path(
                    &self.spec,
                    &target_dir,
                    self.base_path.as_deref(),
                )
                .await?;
                if n > 0 {
                    TerminalReporter::print_warning(&format!(
                        "  {} emitted request(s) violated the spec — see {}/conformance-request-violations.json",
                        n,
                        target_dir.display(),
                    ));
                }
            }
        }

        if !gate_failures.is_empty() {
            return Err(BenchError::ConformanceGateFailed(gate_failures.join("; ")));
        }

        Ok(())
    }

    /// Execute conformance tests against multiple targets from a targets file.
    ///
    /// Uses the native `NativeConformanceExecutor` (no k6 dependency). Targets are
    /// tested sequentially to avoid overwhelming them, and per-target headers from
    /// the targets file are merged with the base `--conformance-header` headers.
    async fn execute_multi_target_conformance(&self, targets_file: &Path) -> Result<()> {
        use crate::conformance::generator::{ConformanceConfig, ConformanceGenerator};
        use crate::conformance::report::ConformanceReport;
        use crate::conformance::spec::ConformanceFeature;

        TerminalReporter::print_progress("Multi-target OpenAPI 3.0.0 Conformance Testing Mode");

        // Parse targets file
        TerminalReporter::print_progress("Parsing targets file...");
        let targets = parse_targets_file(targets_file)?;
        let num_targets = targets.len();
        TerminalReporter::print_success(&format!("Loaded {} targets", num_targets));

        if targets.is_empty() {
            return Err(BenchError::Other("No targets found in file".to_string()));
        }

        let load_plan = self.conformance_load_plan()?;
        match &load_plan {
            Some(plan) => TerminalReporter::print_progress(&conformance_load_banner(
                plan,
                if self.use_k6 { "k6" } else { "native" },
                !self.conformance_load.vus_explicit
                    && (plan.rps.is_some() || plan.iterations_per_sec.is_some()),
            )),
            None => TerminalReporter::print_progress(CONFORMANCE_REPLACES_LOAD_ADVISORY),
        }

        // Parse category filter (shared across all targets)
        let categories = self.conformance_categories.as_ref().map(|cats_str| {
            cats_str
                .split(',')
                .filter_map(|s| {
                    let trimmed = s.trim();
                    if let Some(canonical) = ConformanceFeature::category_from_cli_name(trimmed) {
                        Some(canonical.to_string())
                    } else {
                        TerminalReporter::print_warning(&format!(
                            "Unknown conformance category: '{}'. Valid categories: {}",
                            trimmed,
                            ConformanceFeature::cli_category_names()
                                .iter()
                                .map(|(cli, _)| *cli)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                        None
                    }
                })
                .collect::<Vec<String>>()
        });

        // Parse base custom headers from --conformance-header flags
        let base_custom_headers: Vec<(String, String)> = self
            .conformance_headers
            .iter()
            .filter_map(|h| {
                let (name, value) = h.split_once(':')?;
                Some((name.trim().to_string(), value.trim().to_string()))
            })
            .collect();

        if !base_custom_headers.is_empty() {
            TerminalReporter::print_progress(&format!(
                "Using {} base custom header(s) for authentication",
                base_custom_headers.len()
            ));
        }

        // Load spec once if provided (shared across all targets)
        let annotated_ops = if !self.spec.is_empty() {
            TerminalReporter::print_progress("Spec-driven conformance mode: analyzing spec...");
            let parser = SpecParser::from_file(&self.spec[0]).await?;
            let operations = parser.get_operations();
            let annotated =
                crate::conformance::spec_driven::SpecDrivenConformanceGenerator::annotate_operations(
                    &operations,
                    parser.spec(),
                );
            TerminalReporter::print_success(&format!(
                "Analyzed {} operations, found {} feature annotations",
                operations.len(),
                annotated.iter().map(|a| a.features.len()).sum::<usize>()
            ));
            Some(annotated)
        } else {
            None
        };

        // Ensure output dir exists
        std::fs::create_dir_all(&self.output)?;

        // Collect per-target results for the summary
        struct TargetResult {
            url: String,
            passed: usize,
            failed: usize,
            elapsed: std::time::Duration,
            report_json: serde_json::Value,
            owasp_coverage: Vec<crate::conformance::report::OwaspCoverageEntry>,
        }

        let mut target_results: Vec<TargetResult> = Vec::with_capacity(num_targets);
        let total_start = std::time::Instant::now();

        for (idx, target) in targets.iter().enumerate() {
            tracing::info!(
                "Running conformance tests against target {}/{}: {}",
                idx + 1,
                num_targets,
                target.url
            );
            TerminalReporter::print_progress(&format!(
                "\n--- Target {}/{}: {} ---",
                idx + 1,
                num_targets,
                target.url
            ));

            // Merge base headers with per-target headers
            let mut merged_headers = base_custom_headers.clone();
            if let Some(ref target_headers) = target.headers {
                for (name, value) in target_headers {
                    // Per-target headers override base headers with the same name
                    if let Some(existing) = merged_headers.iter_mut().find(|(n, _)| n == name) {
                        existing.1 = value.clone();
                    } else {
                        merged_headers.push((name.clone(), value.clone()));
                    }
                }
            }
            // Add auth header if present on target
            if let Some(ref auth) = target.auth {
                if let Some(existing) =
                    merged_headers.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case("Authorization"))
                {
                    existing.1 = auth.clone();
                } else {
                    merged_headers.push(("Authorization".to_string(), auth.clone()));
                }
            }

            // Per-target output dir (used by both native and k6 paths).
            // Created before the config so we can point the k6 script's
            // handleSummary at the per-target directory rather than the shared
            // parent output dir (otherwise every target would overwrite the
            // same conformance-report.json).
            let target_dir = self.output.join(format!("target_{}", idx));
            std::fs::create_dir_all(&target_dir)?;

            let config = ConformanceConfig {
                target_url: target.url.clone(),
                api_key: self.conformance_api_key.clone(),
                basic_auth: self.conformance_basic_auth.clone(),
                skip_tls_verify: self.skip_tls_verify,
                categories: categories.clone(),
                base_path: self.base_path.clone(),
                custom_headers: merged_headers,
                output_dir: Some(target_dir.clone()),
                all_operations: self.conformance_all_operations,
                custom_checks_file: self.conformance_custom.clone(),
                request_delay_ms: self.conformance_delay_ms,
                custom_filter: self.conformance_custom_filter.clone(),
                export_requests: self.export_requests,
                validate_requests: self.validate_requests,
            };

            let target_start = std::time::Instant::now();
            let report = if self.use_k6 {
                if !K6Executor::is_k6_installed() {
                    TerminalReporter::print_error("k6 is not installed");
                    TerminalReporter::print_warning(
                        "Install k6 from: https://k6.io/docs/get-started/installation/",
                    );
                    return Err(BenchError::K6NotFound);
                }
                K6Executor::warn_if_pre_v1().await;

                let script = if let Some(ref annotated) = annotated_ops {
                    let gen = crate::conformance::spec_driven::SpecDrivenConformanceGenerator::new(
                        config.clone(),
                        annotated.clone(),
                    );
                    let (script, _check_count) = gen.generate()?;
                    script
                } else {
                    let generator =
                        ConformanceGenerator::new(config.clone()).with_load(load_plan.clone());
                    generator.generate()?
                };

                let script_path = target_dir.join("k6-conformance.js");
                std::fs::write(&script_path, &script).map_err(|e| {
                    BenchError::Other(format!("Failed to write conformance script: {}", e))
                })?;
                TerminalReporter::print_success(&format!(
                    "Conformance script generated: {}",
                    script_path.display()
                ));

                TerminalReporter::print_progress(&format!(
                    "Running conformance tests via k6 against {}...",
                    target.url
                ));
                let k6 = K6Executor::new()?
                    .with_local_ips(self.source_ips.join(","))
                    .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
                    .with_capture_logs(!self.no_k6_logs);
                // Unique k6 API port per target to avoid collisions.
                let api_port = 6565u16.saturating_add(idx as u16);
                k6.execute_with_port(&script_path, Some(&target_dir), self.verbose, Some(api_port))
                    .await?;

                let report_path = target_dir.join("conformance-report.json");
                if report_path.exists() {
                    ConformanceReport::from_file(&report_path)?
                } else {
                    TerminalReporter::print_warning(&format!(
                        "Conformance report not generated for target {} (k6 handleSummary may not have run)",
                        target.url
                    ));
                    continue;
                }
            } else {
                let mut executor =
                    crate::conformance::executor::NativeConformanceExecutor::new(config)?;

                // Round 39 (#79) — see custom_only comment above; same
                // logic applied to the multi-target branch.
                let custom_only = annotated_ops.is_none() && self.conformance_custom.is_some();
                executor = if let Some(ref annotated) = annotated_ops {
                    executor.with_spec_driven_checks(annotated)
                } else if custom_only {
                    executor
                } else {
                    executor.with_reference_checks()
                };
                executor = executor.with_custom_checks()?.with_load(load_plan.clone());
                warn_if_wire_checks_under_load(&executor, load_plan.is_some());

                TerminalReporter::print_success(&format!(
                    "Executing {} conformance checks against {}...",
                    executor.check_count(),
                    target.url
                ));

                let report = executor.execute().await?;
                warn_if_below_rps(&report);
                report
            };
            let target_elapsed = target_start.elapsed();

            let report_json = report.to_json();

            // Extract pass/fail from the summary in the JSON
            let passed = report_json["summary"]["passed"].as_u64().unwrap_or(0) as usize;
            let failed = report_json["summary"]["failed"].as_u64().unwrap_or(0) as usize;
            let total_checks = passed + failed;
            let rate = if total_checks == 0 {
                0.0
            } else {
                (passed as f64 / total_checks as f64) * 100.0
            };

            TerminalReporter::print_success(&format!(
                "Target {}: {}/{} passed ({:.1}%) in {:.1}s",
                target.url,
                passed,
                total_checks,
                rate,
                target_elapsed.as_secs_f64()
            ));

            // Save per-target report (target_dir created above)
            let target_report_path = target_dir.join("conformance-report.json");
            let report_str = serde_json::to_string_pretty(&report_json)
                .map_err(|e| BenchError::Other(format!("Failed to serialize report: {}", e)))?;
            std::fs::write(&target_report_path, &report_str)
                .map_err(|e| BenchError::Other(format!("Failed to write report: {}", e)))?;

            // Save failure details if any
            let failure_details = report.failure_details();
            if !failure_details.is_empty() {
                let details_path = target_dir.join("conformance-failure-details.json");
                if let Ok(json) = serde_json::to_string_pretty(&failure_details) {
                    let _ = std::fs::write(&details_path, json);
                }
            }

            // Round 45 (#79) — Srikanth on 0.3.189: `conformance-request-
            // violations.json` was never being written in his
            // multi-target self-test run. The round-44 wiring sat on
            // the single-target branch only. Mirror it here, per
            // target_dir, so the multi-target case (his typical
            // workflow) actually surfaces wire-level violations.
            if self.validate_requests && self.export_requests && !self.spec.is_empty() {
                let n = crate::conformance::request_validator::validate_emitted_requests_with_base_path(
                    &self.spec,
                    &target_dir,
                    self.base_path.as_deref(),
                )
                .await?;
                if n > 0 {
                    TerminalReporter::print_warning(&format!(
                        "Target {}: {} emitted request(s) violated the spec — see {}/conformance-request-violations.json",
                        target.url,
                        n,
                        target_dir.display()
                    ));
                }
            }

            // Compute OWASP coverage for this target
            let owasp_coverage = report.owasp_coverage_data();

            target_results.push(TargetResult {
                url: target.url.clone(),
                passed,
                failed,
                elapsed: target_elapsed,
                report_json,
                owasp_coverage,
            });
        }

        let total_elapsed = total_start.elapsed();

        // Print summary table
        println!("\n{}", "=".repeat(80));
        println!("  Multi-Target Conformance Summary");
        println!("{}", "=".repeat(80));
        println!(
            "  {:<40} {:>8} {:>8} {:>8} {:>8}",
            "Target URL", "Passed", "Failed", "Rate", "Time"
        );
        println!("  {}", "-".repeat(76));

        let mut total_passed = 0usize;
        let mut total_failed = 0usize;

        for result in &target_results {
            let total_checks = result.passed + result.failed;
            let rate = if total_checks == 0 {
                0.0
            } else {
                (result.passed as f64 / total_checks as f64) * 100.0
            };

            // Truncate long URLs for display
            let display_url = if result.url.len() > 38 {
                format!("{}...", &result.url[..35])
            } else {
                result.url.clone()
            };

            println!(
                "  {:<40} {:>8} {:>8} {:>7.1}% {:>6.1}s",
                display_url,
                result.passed,
                result.failed,
                rate,
                result.elapsed.as_secs_f64()
            );

            total_passed += result.passed;
            total_failed += result.failed;
        }

        let grand_total = total_passed + total_failed;
        let overall_rate = if grand_total == 0 {
            0.0
        } else {
            (total_passed as f64 / grand_total as f64) * 100.0
        };

        println!("  {}", "-".repeat(76));
        println!(
            "  {:<40} {:>8} {:>8} {:>7.1}% {:>6.1}s",
            format!("TOTAL ({} targets)", num_targets),
            total_passed,
            total_failed,
            overall_rate,
            total_elapsed.as_secs_f64()
        );
        println!("{}", "=".repeat(80));

        // Print per-target OWASP coverage
        for result in &target_results {
            println!("\n  OWASP API Security Top 10 Coverage for {}:", result.url);
            for entry in &result.owasp_coverage {
                let status = if !entry.tested {
                    "-"
                } else if entry.all_passed {
                    "pass"
                } else {
                    "FAIL"
                };
                let via = if entry.via_categories.is_empty() {
                    String::new()
                } else {
                    format!(" (via {})", entry.via_categories.join(", "))
                };
                println!("    {:<12} {:<40} {}{}", entry.id, entry.name, status, via);
            }
        }

        // Save combined summary
        let per_target_summaries: Vec<serde_json::Value> = target_results
            .iter()
            .enumerate()
            .map(|(idx, r)| {
                let total_checks = r.passed + r.failed;
                let rate = if total_checks == 0 {
                    0.0
                } else {
                    (r.passed as f64 / total_checks as f64) * 100.0
                };
                let owasp_json: Vec<serde_json::Value> = r
                    .owasp_coverage
                    .iter()
                    .map(|e| {
                        serde_json::json!({
                            "id": e.id,
                            "name": e.name,
                            "tested": e.tested,
                            "all_passed": e.all_passed,
                            "via_categories": e.via_categories,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "target_url": r.url,
                    "target_index": idx,
                    "checks_passed": r.passed,
                    "checks_failed": r.failed,
                    "total_checks": total_checks,
                    "pass_rate": rate,
                    "elapsed_seconds": r.elapsed.as_secs_f64(),
                    "report": r.report_json,
                    "owasp_coverage": owasp_json,
                })
            })
            .collect();

        let combined_summary = serde_json::json!({
            "total_targets": num_targets,
            "total_checks_passed": total_passed,
            "total_checks_failed": total_failed,
            "overall_pass_rate": overall_rate,
            "total_elapsed_seconds": total_elapsed.as_secs_f64(),
            "targets": per_target_summaries,
        });

        let summary_path = self.output.join("multi-target-conformance-summary.json");
        let summary_str = serde_json::to_string_pretty(&combined_summary)
            .map_err(|e| BenchError::Other(format!("Failed to serialize summary: {}", e)))?;
        std::fs::write(&summary_path, &summary_str)
            .map_err(|e| BenchError::Other(format!("Failed to write summary: {}", e)))?;
        TerminalReporter::print_success(&format!(
            "Combined summary saved to: {}",
            summary_path.display()
        ));

        Ok(())
    }

    /// Execute OWASP API Security Top 10 testing mode
    async fn execute_owasp_test(&self, parser: &SpecParser) -> Result<()> {
        TerminalReporter::print_progress("OWASP API Security Top 10 Testing Mode");

        // Parse custom headers from CLI
        let custom_headers = self.parse_headers()?;

        // Build OWASP configuration from CLI options
        let mut config = OwaspApiConfig::new()
            .with_auth_header(&self.owasp_auth_header)
            .with_verbose(self.verbose)
            .with_insecure(self.skip_tls_verify)
            .with_concurrency(self.vus as usize)
            .with_iterations(self.owasp_iterations as usize)
            .with_base_path(self.base_path.clone())
            .with_custom_headers(custom_headers);

        // Set valid auth token if provided
        if let Some(ref token) = self.owasp_auth_token {
            config = config.with_valid_auth_token(token);
        }

        // Parse categories if provided
        if let Some(ref cats_str) = self.owasp_categories {
            let categories: Vec<OwaspCategory> = cats_str
                .split(',')
                .filter_map(|s| {
                    let trimmed = s.trim();
                    match trimmed.parse::<OwaspCategory>() {
                        Ok(cat) => Some(cat),
                        Err(e) => {
                            TerminalReporter::print_warning(&e);
                            None
                        }
                    }
                })
                .collect();

            if !categories.is_empty() {
                config = config.with_categories(categories);
            }
        }

        // Load admin paths from file if provided
        if let Some(ref admin_paths_file) = self.owasp_admin_paths {
            config.admin_paths_file = Some(admin_paths_file.clone());
            if let Err(e) = config.load_admin_paths() {
                TerminalReporter::print_warning(&format!("Failed to load admin paths file: {}", e));
            }
        }

        // Set ID fields if provided
        if let Some(ref id_fields_str) = self.owasp_id_fields {
            let id_fields: Vec<String> = id_fields_str
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !id_fields.is_empty() {
                config = config.with_id_fields(id_fields);
            }
        }

        // Set report path and format
        if let Some(ref report_path) = self.owasp_report {
            config = config.with_report_path(report_path);
        }
        if let Ok(format) = self.owasp_report_format.parse::<ReportFormat>() {
            config = config.with_report_format(format);
        }

        // Print configuration summary
        let categories = config.categories_to_test();
        TerminalReporter::print_success(&format!(
            "Testing {} OWASP categories: {}",
            categories.len(),
            categories.iter().map(|c| c.cli_name()).collect::<Vec<_>>().join(", ")
        ));

        if config.valid_auth_token.is_some() {
            TerminalReporter::print_progress("Using provided auth token for baseline requests");
        }

        // Create the OWASP generator
        TerminalReporter::print_progress("Generating OWASP security test script...");
        let generator = OwaspApiGenerator::new(config, self.target.clone(), parser);

        // Generate the script
        let script = generator.generate()?;
        TerminalReporter::print_success("OWASP security test script generated");

        // Write script to file
        let script_path = if let Some(output) = &self.script_output {
            output.clone()
        } else {
            self.output.join("k6-owasp-security-test.js")
        };

        if let Some(parent) = script_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&script_path, &script)?;
        TerminalReporter::print_success(&format!("Script written to: {}", script_path.display()));

        // If generate-only mode, exit here
        if self.generate_only {
            println!("\nOWASP security test script generated. Run it with:");
            println!("  k6 run {}", script_path.display());
            return Ok(());
        }

        // Execute k6
        TerminalReporter::print_progress("Executing OWASP security tests...");
        let executor = K6Executor::new()?
            .with_local_ips(self.source_ips.join(","))
            .with_dns_policy(self.dns_policy.clone().unwrap_or_default())
            .with_capture_logs(!self.no_k6_logs);
        std::fs::create_dir_all(&self.output)?;

        let results = executor.execute(&script_path, Some(&self.output), self.verbose).await?;

        let duration_secs = Self::parse_duration(&self.duration)?;
        TerminalReporter::print_summary_with_mode(&results, duration_secs, self.no_keep_alive);

        println!("\nOWASP security test results saved to: {}", self.output.display());

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_parse_duration() {
        assert_eq!(BenchCommand::parse_duration("30s").unwrap(), 30);
        assert_eq!(BenchCommand::parse_duration("5m").unwrap(), 300);
        assert_eq!(BenchCommand::parse_duration("1h").unwrap(), 3600);
        assert_eq!(BenchCommand::parse_duration("60").unwrap(), 60);
    }

    /// Round 22.4 — `start-end` IPv4 range syntax for non-power-of-2
    /// ranges. Srikanth (h): `--source-ip 10.0.0.5-10.0.0.27` for 23
    /// hosts without finding a clean prefix.
    #[test]
    fn parse_ip_list_ipv4_range_inclusive() {
        let v = parse_ip_list(&["10.0.0.5-10.0.0.27".into()], "source-ip");
        assert_eq!(v.len(), 23);
        assert_eq!(v.first().unwrap().to_string(), "10.0.0.5");
        assert_eq!(v.last().unwrap().to_string(), "10.0.0.27");
    }

    /// Round 22.4 — range with start > end is rejected with a warning
    /// (returns nothing for that entry rather than wrapping around).
    #[test]
    fn parse_ip_list_range_rejects_backwards() {
        let v = parse_ip_list(&["10.0.0.10-10.0.0.5".into()], "source-ip");
        assert!(v.is_empty(), "backwards range should produce no IPs; got {v:?}");
    }

    /// Round 22.4 — IPv6 ranges are intentionally rejected because
    /// `2001:db8::1-2001:db8::5` would ambiguously parse against the
    /// address literal's `:` separators. Users use CIDR for IPv6.
    #[test]
    fn parse_ip_list_rejects_ipv6_range_syntax() {
        let v = parse_ip_list(&["2001:db8::1-2001:db8::5".into()], "geo-source-ip");
        assert!(v.is_empty(), "IPv6 range should be rejected; got {v:?}");
    }

    /// Round 22.4 — range cap is the same 256 host limit as CIDR.
    #[test]
    fn parse_ip_list_range_capped_at_256() {
        let v = parse_ip_list(&["10.0.0.0-10.0.5.0".into()], "source-ip");
        assert_eq!(v.len(), 256);
        assert_eq!(v.first().unwrap().to_string(), "10.0.0.0");
    }

    /// Round 19 — single IPs and comma-separated lists already
    /// worked in 18.5; this regression-locks the parse paths.
    #[test]
    fn parse_ip_list_plain_and_comma() {
        let v = parse_ip_list(&["10.0.0.5".into(), "10.0.0.6,10.0.0.7".into()], "source-ip");
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].to_string(), "10.0.0.5");
        assert_eq!(v[2].to_string(), "10.0.0.7");
    }

    /// Round 19 — IPv4 CIDR expands to host count up to the cap.
    /// `/29` = 8 hosts (well under cap), all 8 enumerated.
    #[test]
    fn parse_ip_list_ipv4_cidr_29_expands_to_8() {
        let v = parse_ip_list(&["10.0.0.0/29".into()], "source-ip");
        assert_eq!(v.len(), 8);
        assert_eq!(v[0].to_string(), "10.0.0.0");
        assert_eq!(v[7].to_string(), "10.0.0.7");
    }

    /// Round 19 — IPv4 CIDR larger than the cap is truncated, not
    /// rejected. Cap is 256; `/8` would be 16M without the guard.
    #[test]
    fn parse_ip_list_ipv4_cidr_8_capped_at_256() {
        let v = parse_ip_list(&["10.0.0.0/8".into()], "source-ip");
        assert_eq!(v.len(), 256);
        assert_eq!(v[0].to_string(), "10.0.0.0");
        assert_eq!(v[255].to_string(), "10.0.0.255");
    }

    /// Round 19 — IPv6 CIDR also expands. `/126` = 4 hosts.
    #[test]
    fn parse_ip_list_ipv6_cidr_126_expands_to_4() {
        let v = parse_ip_list(&["2001:db8::/126".into()], "geo-source-ip");
        assert_eq!(v.len(), 4);
        assert!(v[0].is_ipv6());
        assert_eq!(v[0].to_string(), "2001:db8::");
        assert_eq!(v[3].to_string(), "2001:db8::3");
    }

    /// Round 19 — mixed IPv4 + IPv6 + CIDR in one call works.
    #[test]
    fn parse_ip_list_mixed_v4_v6_cidr() {
        let v = parse_ip_list(&["10.0.0.0/30,2001:db8::1,203.0.113.42".into()], "geo-source-ip");
        assert_eq!(v.len(), 6); // 4 from /30 + 1 + 1
        assert!(v.iter().any(|ip| ip.to_string() == "2001:db8::1"));
        assert!(v.iter().any(|ip| ip.to_string() == "203.0.113.42"));
    }

    /// Round 19 — malformed entries log and skip; the run continues
    /// with whatever resolved.
    #[test]
    fn parse_ip_list_skips_malformed() {
        let v = parse_ip_list(
            &[
                "10.0.0.5".into(),
                "not-an-ip".into(),
                "10.0.0.6".into(),
                "/24".into(),
                "1.2.3.4/200".into(),
            ],
            "source-ip",
        );
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].to_string(), "10.0.0.5");
        assert_eq!(v[1].to_string(), "10.0.0.6");
    }

    #[test]
    fn test_parse_duration_invalid() {
        assert!(BenchCommand::parse_duration("invalid").is_err());
        assert!(BenchCommand::parse_duration("30x").is_err());
    }

    #[test]
    fn test_parse_headers() {
        let cmd = BenchCommand {
            spec: vec![PathBuf::from("test.yaml")],
            spec_dir: None,
            merge_conflicts: "error".to_string(),
            spec_mode: "merge".to_string(),
            dependency_config: None,
            target: "http://localhost".to_string(),
            base_path: None,
            duration: "1m".to_string(),
            vus: 10,
            scenario: "ramp-up".to_string(),
            operations: None,
            exclude_operations: None,
            auth: None,
            headers: vec![
                "X-API-Key:test123".to_string(),
                "X-Client-ID:client456".to_string(),
            ],
            output: PathBuf::from("output"),
            generate_only: false,
            script_output: None,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            abort_on_error: true,
            abort_on_error_rate: 0.95,
            per_op_metrics: None,
            verbose: false,
            skip_tls_verify: false,
            chunked_request_bodies: false,
            target_rps: None,
            target_ips: None,
            no_keep_alive: false,
            targets_file: None,
            max_concurrency: None,
            repeat_until: None,
            rounds: None,
            results_format: "both".to_string(),
            params_file: None,
            crud_flow: false,
            flow_config: None,
            extract_fields: None,
            parallel_create: None,
            data_file: None,
            data_distribution: "unique-per-vu".to_string(),
            data_mappings: None,
            per_uri_control: false,
            error_rate: None,
            error_types: None,
            security_test: false,
            security_payloads: None,
            security_categories: None,
            security_target_fields: None,
            wafbench_dir: None,
            wafbench_cycle_all: false,
            wafbench_verbatim: false,
            owasp_api_top10: false,
            owasp_categories: None,
            owasp_auth_header: "Authorization".to_string(),
            owasp_auth_token: None,
            owasp_admin_paths: None,
            owasp_id_fields: None,
            owasp_report: None,
            owasp_report_format: "json".to_string(),
            owasp_iterations: 1,
            conformance: false,
            conformance_api_key: None,
            conformance_basic_auth: None,
            conformance_report: PathBuf::from("conformance-report.json"),
            conformance_categories: None,
            conformance_report_format: "json".to_string(),
            conformance_headers: vec![],
            conformance_all_operations: false,
            conformance_custom: None,
            param_matrix: None,
            conformance_delay_ms: 0,
            use_k6: false,
            conformance_custom_filter: None,
            crs: None,
            crs_reference: None,
            baseline: None,
            export_requests: false,
            conformance_load: ConformanceLoadFlags::default(),
            validate_requests: false,
            conformance_self_test: false,
            conformance_self_test_capture: false,
            conformance_self_test_iterations: 1,
            conformance_self_test_duration: None,
            validate_response_schemas: false,
            source_ips: Vec::new(),
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
            report_missed_cap: None,
            conformance_fail_on: crate::conformance::self_test::SelfTestGate::Off,
            discard_response_bodies: false,
            dns_policy: None,
            no_k6_logs: false,
            keep_rounds: None,
        };

        let headers = cmd.parse_headers().unwrap();
        assert_eq!(headers.get("X-API-Key"), Some(&"test123".to_string()));
        assert_eq!(headers.get("X-Client-ID"), Some(&"client456".to_string()));
    }

    #[test]
    fn test_parse_header_string_preserves_comma_in_value() {
        // #761: with one header per --headers flag, a comma in the value (e.g. a
        // Cookie expiry date) is preserved instead of being split into junk pairs.
        let inputs = vec![
            "Cookie:session=abc; expires=Thu, 01 Jan 2099 00:00:00 GMT".to_string(),
            "X-Trace:1".to_string(),
        ];
        let headers = parse_header_string(&inputs).unwrap();
        assert_eq!(
            headers.get("Cookie"),
            Some(&"session=abc; expires=Thu, 01 Jan 2099 00:00:00 GMT".to_string())
        );
        assert_eq!(headers.get("X-Trace"), Some(&"1".to_string()));
    }

    /// #980. The advisory that fires under `--conformance` must name every
    /// load-shaping flag it discards AND say the load run is replaced.
    ///
    /// The previous wording named only `--vus` and `-d`. It omitted `--rps`,
    /// and it never said the load run does not happen at all — so a command
    /// carrying a full set of load flags looked like it would do both. That
    /// gap is what produced the wrong advice on #79 round 64.
    #[test]
    fn conformance_advisory_names_every_discarded_flag() {
        let msg = CONFORMANCE_REPLACES_LOAD_ADVISORY;
        for flag in ["--vus", "--rps", "-d"] {
            assert!(
                msg.contains(flag),
                "conformance advisory must name `{flag}` as ignored; it is discarded on that \
                 path and silently dropping it is how users end up tuning a knob that does \
                 nothing (#980). Message was: {msg}"
            );
        }
        assert!(
            msg.contains("REPLACES"),
            "conformance advisory must say the load run is REPLACED, not merely that some \
             flags are ignored — `--conformance` returns before the load path runs, so no \
             load traffic is generated at all (#980). Message was: {msg}"
        );
    }

    /// Round 64 (#79). `execute_multi_target` hand-copies `BenchCommand` field
    /// by field into the command it hands `ParallelExecutor`. It nulled the
    /// conformance auth shortcuts, so `parse_headers()` — which has folded them
    /// into the shared header map since round 47 — had nothing left to fold.
    /// Single-target sent `Authorization`; multi-target silently sent nothing,
    /// which is what Srikanth saw on 0.3.210: credentials absent from both his
    /// PCAP and his proxy.
    ///
    /// A behavioural test cannot reach that clone (`execute_multi_target` is
    /// async, parses a targets file and shells out to k6), so this guards the
    /// source: every field `parse_headers()` reads must survive the clone.
    /// Field-by-field struct literals silently drop things; this makes the drop
    /// a test failure instead of an empty Authorization header.
    #[test]
    fn multi_target_clone_preserves_fields_parse_headers_reads() {
        let src = include_str!("command.rs");

        let fn_start = src
            .find("async fn execute_multi_target(")
            .expect("execute_multi_target should exist");
        let block_start = src[fn_start..]
            .find("ParallelExecutor::new(")
            .map(|i| i + fn_start)
            .expect("multi-target path should build a ParallelExecutor");
        // The BenchCommand literal ends at the executor call's closing paren.
        let block_end = src[block_start..]
            .find("\n        );")
            .map(|i| i + block_start)
            .expect("ParallelExecutor::new(..) should be closed");
        let block = &src[block_start..block_end];

        // Read straight out of parse_headers' doc/body contract: these are the
        // auth-bearing inputs it folds. Keep in sync if that fold grows.
        for field in ["conformance_basic_auth", "conformance_headers"] {
            for zeroed in [format!("{field}: None"), format!("{field}: vec![]")] {
                assert!(
                    !block.contains(&zeroed),
                    "execute_multi_target zeroes `{zeroed}`. parse_headers() folds `{field}` \
                     into the header map, so zeroing it here strips auth from every \
                     multi-target run while single-target keeps working (#79 round 64)."
                );
            }
            let passthrough = format!("{field}: self.{field}.clone()");
            assert!(
                block.contains(&passthrough),
                "execute_multi_target must carry `{field}` through as `{passthrough}` so \
                 parse_headers() can fold it (#79 round 64)."
            );
        }
    }

    #[test]
    fn test_get_spec_display_name() {
        let cmd = BenchCommand {
            spec: vec![PathBuf::from("test.yaml")],
            spec_dir: None,
            merge_conflicts: "error".to_string(),
            spec_mode: "merge".to_string(),
            dependency_config: None,
            target: "http://localhost".to_string(),
            base_path: None,
            duration: "1m".to_string(),
            vus: 10,
            scenario: "ramp-up".to_string(),
            operations: None,
            exclude_operations: None,
            auth: None,
            headers: Vec::new(),
            output: PathBuf::from("output"),
            generate_only: false,
            script_output: None,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            abort_on_error: true,
            abort_on_error_rate: 0.95,
            per_op_metrics: None,
            verbose: false,
            skip_tls_verify: false,
            chunked_request_bodies: false,
            target_rps: None,
            target_ips: None,
            no_keep_alive: false,
            targets_file: None,
            max_concurrency: None,
            repeat_until: None,
            rounds: None,
            results_format: "both".to_string(),
            params_file: None,
            crud_flow: false,
            flow_config: None,
            extract_fields: None,
            parallel_create: None,
            data_file: None,
            data_distribution: "unique-per-vu".to_string(),
            data_mappings: None,
            per_uri_control: false,
            error_rate: None,
            error_types: None,
            security_test: false,
            security_payloads: None,
            security_categories: None,
            security_target_fields: None,
            wafbench_dir: None,
            wafbench_cycle_all: false,
            wafbench_verbatim: false,
            owasp_api_top10: false,
            owasp_categories: None,
            owasp_auth_header: "Authorization".to_string(),
            owasp_auth_token: None,
            owasp_admin_paths: None,
            owasp_id_fields: None,
            owasp_report: None,
            owasp_report_format: "json".to_string(),
            owasp_iterations: 1,
            conformance: false,
            conformance_api_key: None,
            conformance_basic_auth: None,
            conformance_report: PathBuf::from("conformance-report.json"),
            conformance_categories: None,
            conformance_report_format: "json".to_string(),
            conformance_headers: vec![],
            conformance_all_operations: false,
            conformance_custom: None,
            param_matrix: None,
            conformance_delay_ms: 0,
            use_k6: false,
            conformance_custom_filter: None,
            crs: None,
            crs_reference: None,
            baseline: None,
            export_requests: false,
            conformance_load: ConformanceLoadFlags::default(),
            validate_requests: false,
            conformance_self_test: false,
            conformance_self_test_capture: false,
            conformance_self_test_iterations: 1,
            conformance_self_test_duration: None,
            validate_response_schemas: false,
            source_ips: Vec::new(),
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
            report_missed_cap: None,
            conformance_fail_on: crate::conformance::self_test::SelfTestGate::Off,
            discard_response_bodies: false,
            dns_policy: None,
            no_k6_logs: false,
            keep_rounds: None,
        };

        assert_eq!(cmd.get_spec_display_name(), "test.yaml");

        // Test multiple specs
        let cmd_multi = BenchCommand {
            spec: vec![PathBuf::from("a.yaml"), PathBuf::from("b.yaml")],
            spec_dir: None,
            merge_conflicts: "error".to_string(),
            spec_mode: "merge".to_string(),
            dependency_config: None,
            target: "http://localhost".to_string(),
            base_path: None,
            duration: "1m".to_string(),
            vus: 10,
            scenario: "ramp-up".to_string(),
            operations: None,
            exclude_operations: None,
            auth: None,
            headers: Vec::new(),
            output: PathBuf::from("output"),
            generate_only: false,
            script_output: None,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            abort_on_error: true,
            abort_on_error_rate: 0.95,
            per_op_metrics: None,
            verbose: false,
            skip_tls_verify: false,
            chunked_request_bodies: false,
            target_rps: None,
            target_ips: None,
            no_keep_alive: false,
            targets_file: None,
            max_concurrency: None,
            repeat_until: None,
            rounds: None,
            results_format: "both".to_string(),
            params_file: None,
            crud_flow: false,
            flow_config: None,
            extract_fields: None,
            parallel_create: None,
            data_file: None,
            data_distribution: "unique-per-vu".to_string(),
            data_mappings: None,
            per_uri_control: false,
            error_rate: None,
            error_types: None,
            security_test: false,
            security_payloads: None,
            security_categories: None,
            security_target_fields: None,
            wafbench_dir: None,
            wafbench_cycle_all: false,
            wafbench_verbatim: false,
            owasp_api_top10: false,
            owasp_categories: None,
            owasp_auth_header: "Authorization".to_string(),
            owasp_auth_token: None,
            owasp_admin_paths: None,
            owasp_id_fields: None,
            owasp_report: None,
            owasp_report_format: "json".to_string(),
            owasp_iterations: 1,
            conformance: false,
            conformance_api_key: None,
            conformance_basic_auth: None,
            conformance_report: PathBuf::from("conformance-report.json"),
            conformance_categories: None,
            conformance_report_format: "json".to_string(),
            conformance_headers: vec![],
            conformance_all_operations: false,
            conformance_custom: None,
            param_matrix: None,
            conformance_delay_ms: 0,
            use_k6: false,
            conformance_custom_filter: None,
            crs: None,
            crs_reference: None,
            baseline: None,
            export_requests: false,
            conformance_load: ConformanceLoadFlags::default(),
            validate_requests: false,
            conformance_self_test: false,
            conformance_self_test_capture: false,
            conformance_self_test_iterations: 1,
            conformance_self_test_duration: None,
            validate_response_schemas: false,
            source_ips: Vec::new(),
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
            report_missed_cap: None,
            conformance_fail_on: crate::conformance::self_test::SelfTestGate::Off,
            discard_response_bodies: false,
            dns_policy: None,
            no_k6_logs: false,
            keep_rounds: None,
        };

        assert_eq!(cmd_multi.get_spec_display_name(), "2 spec files");
    }

    #[test]
    fn test_parse_extracted_values_from_output_dir() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("extracted_values.json");
        std::fs::write(
            &path,
            r#"{
  "pool_id": "abc123",
  "count": 0,
  "enabled": false,
  "metadata": { "owner": "team-a" }
}"#,
        )
        .unwrap();

        let extracted = BenchCommand::parse_extracted_values(dir.path()).unwrap();
        assert_eq!(extracted.get("pool_id"), Some(&serde_json::json!("abc123")));
        assert_eq!(extracted.get("count"), Some(&serde_json::json!(0)));
        assert_eq!(extracted.get("enabled"), Some(&serde_json::json!(false)));
        assert_eq!(extracted.get("metadata"), Some(&serde_json::json!({"owner": "team-a"})));
    }

    #[test]
    fn test_parse_extracted_values_missing_file() {
        let dir = tempdir().unwrap();
        let extracted = BenchCommand::parse_extracted_values(dir.path()).unwrap();
        assert!(extracted.values.is_empty());
    }

    /// Full `BenchCommand` literal for tests. Extracted from the existing
    /// header-parsing test so new tests do not have to restate 80+ fields.
    fn sample_bench_command() -> BenchCommand {
        BenchCommand {
            spec: vec![PathBuf::from("test.yaml")],
            spec_dir: None,
            merge_conflicts: "error".to_string(),
            spec_mode: "merge".to_string(),
            dependency_config: None,
            target: "http://localhost".to_string(),
            base_path: None,
            duration: "1m".to_string(),
            vus: 10,
            scenario: "ramp-up".to_string(),
            operations: None,
            exclude_operations: None,
            auth: None,
            headers: vec![
                "X-API-Key:test123".to_string(),
                "X-Client-ID:client456".to_string(),
            ],
            output: PathBuf::from("output"),
            generate_only: false,
            script_output: None,
            threshold_percentile: "p(95)".to_string(),
            threshold_ms: 500,
            max_error_rate: 0.05,
            abort_on_error: true,
            abort_on_error_rate: 0.95,
            per_op_metrics: None,
            verbose: false,
            skip_tls_verify: false,
            chunked_request_bodies: false,
            target_rps: None,
            target_ips: None,
            no_keep_alive: false,
            targets_file: None,
            max_concurrency: None,
            repeat_until: None,
            rounds: None,
            results_format: "both".to_string(),
            params_file: None,
            crud_flow: false,
            flow_config: None,
            extract_fields: None,
            parallel_create: None,
            data_file: None,
            data_distribution: "unique-per-vu".to_string(),
            data_mappings: None,
            per_uri_control: false,
            error_rate: None,
            error_types: None,
            security_test: false,
            security_payloads: None,
            security_categories: None,
            security_target_fields: None,
            wafbench_dir: None,
            wafbench_cycle_all: false,
            wafbench_verbatim: false,
            owasp_api_top10: false,
            owasp_categories: None,
            owasp_auth_header: "Authorization".to_string(),
            owasp_auth_token: None,
            owasp_admin_paths: None,
            owasp_id_fields: None,
            owasp_report: None,
            owasp_report_format: "json".to_string(),
            owasp_iterations: 1,
            conformance: false,
            conformance_api_key: None,
            conformance_basic_auth: None,
            conformance_report: PathBuf::from("conformance-report.json"),
            conformance_categories: None,
            conformance_report_format: "json".to_string(),
            conformance_headers: vec![],
            conformance_all_operations: false,
            conformance_custom: None,
            param_matrix: None,
            conformance_delay_ms: 0,
            use_k6: false,
            conformance_custom_filter: None,
            crs: None,
            crs_reference: None,
            baseline: None,
            export_requests: false,
            conformance_load: ConformanceLoadFlags::default(),
            validate_requests: false,
            conformance_self_test: false,
            conformance_self_test_capture: false,
            conformance_self_test_iterations: 1,
            conformance_self_test_duration: None,
            validate_response_schemas: false,
            source_ips: Vec::new(),
            geo_source_ips: Vec::new(),
            geo_source_headers: Vec::new(),
            report_missed_cap: None,
            conformance_fail_on: crate::conformance::self_test::SelfTestGate::Off,
            discard_response_bodies: false,
            dns_policy: None,
            no_k6_logs: false,
            keep_rounds: None,
        }
    }

    /// #997 regression. `--wafbench-dir` in verbatim mode supplies the REQUESTS,
    /// not a payload pool. If the payload-injection layer stays on, the k6
    /// script appends `&test=<payload>` to every request, which (a) mutates the
    /// cases the user asked to be sent exactly as written and (b) attaches an
    /// attack payload to `expected: 200` cases, so a correct WAF blocks them and
    /// the run reports a failure the user never wrote. Verified on the wire
    /// against a logging listener before this test was written.
    #[test]
    fn verbatim_disables_security_payload_injection() {
        let mut cmd = sample_bench_command();
        cmd.wafbench_dir = Some("traffic.yaml".to_string());

        assert!(
            cmd.security_testing_enabled(),
            "--wafbench-dir alone must still enable payload injection"
        );

        cmd.wafbench_verbatim = true;
        assert!(
            !cmd.security_testing_enabled(),
            "verbatim mode must not inject payloads into requests sent as written"
        );

        // Explicitly asking for both is contradictory; verbatim wins and the
        // command warns rather than silently mutating the traffic.
        cmd.security_test = true;
        assert!(
            !cmd.security_testing_enabled(),
            "--security-test must not re-enable injection under --wafbench-verbatim"
        );
    }

    /// The template gates `{{#if security_testing_enabled}}` on this flag, and
    /// it was previously recomputed inline at four render sites. Any site that
    /// disagreed produced dead code or a call to an undefined function -- the
    /// #79 drift shape. Keep exactly one definition.
    #[test]
    fn security_testing_enabled_has_a_single_definition() {
        let src = include_str!("command.rs");
        let parallel = include_str!("parallel_executor.rs");
        // Assembled at runtime: a literal needle would match itself in this file.
        let a = format!("self.{} || self.{}.is_some()", "security_test", "wafbench_dir");
        let b = format!("self.{}.is_some() || self.{}", "wafbench_dir", "security_test");
        let inline = src.matches(a.as_str()).count() + src.matches(b.as_str()).count();
        assert_eq!(
            inline, 1,
            "expected the security_testing_enabled() method to be the only place this is \
             computed, found {inline} inline copies -- collapse them or the render paths drift"
        );

        // ParallelExecutor used to recompute this as
        // `security_test || wafbench_dir.is_some()`, which ignored
        // --wafbench-verbatim and re-enabled payload injection on
        // --targets-file runs (#79).
        let parallel_inline = format!(
            "{}.{} || {}.{}.is_some()",
            "base_command", "security_test", "self.base_command", "wafbench_dir"
        );
        assert!(
            !parallel.contains(&parallel_inline),
            "ParallelExecutor must not recompute the security flag inline"
        );
        assert!(
            parallel.contains("security_testing_enabled()"),
            "ParallelExecutor must call security_testing_enabled() so --wafbench-verbatim \
             turns injection off on --targets-file runs too"
        );
    }

    /// #79 (b): swallowing `load_from_pattern` errors produced Srikanth's
    /// k6 TypeError. The `?` on the call site is what makes a missing
    /// file fail the command instead of generating a broken script.
    #[test]
    fn missing_wafbench_dir_is_not_swallowed() {
        let src = include_str!("command.rs");
        // Assembled at runtime so this test file does not match itself.
        let swallowed = format!("Failed to {} WAFBench tests", "load");
        let impl_line = src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .any(|l| l.contains(&swallowed));
        assert!(!impl_line, "missing --wafbench-dir must not be downgraded to a warning");
        assert!(
            src.contains("self.load_wafbench_payloads(requests_per_iteration)?"),
            "payload load errors must reach generate_enhanced_script"
        );
    }

    /// #79: --targets-file dispatched into ParallelExecutor before the
    /// single-target verbatim path ran, so the flag required a spec and
    /// still sent spec-derived (fuzzed) URLs. A behavioural test cannot
    /// reach that executor without k6, so this guards the source.
    #[test]
    fn multi_target_path_honors_verbatim_templates() {
        let src = include_str!("parallel_executor.rs");
        assert!(
            src.contains("load_verbatim_templates"),
            "ParallelExecutor must load traffic-file requests under --wafbench-verbatim. \
             Requiring a spec and generating templates from its operations is how \
             --targets-file ignored the flag and fuzzed spec URLs (#79)."
        );
    }

    #[test]
    fn single_target_k6_spawn_sets_force_http1() {
        let src = include_str!("command.rs");
        assert!(
            src.contains("with_force_http1(force_http1)"),
            "single-target k6 spawn must set GODEBUG=http2client=0 for Connection-header WAF cases"
        );
        assert!(
            src.contains("print_k6_run_hint"),
            "generate-only must print GODEBUG=http2client=0 when HTTP/1.1 is required"
        );
        assert!(
            src.contains("with_per_op_metrics(per_op_metrics)"),
            "single-target k6 generation must apply Round-65 per-op metrics collapse (#79)"
        );
        assert!(
            src.contains("resolve_per_op_metrics"),
            "single-target path must resolve auto/forced per-op metrics (#79)"
        );
    }

    /// #79 (d)(e): unique vs projected (unique * iterations/s) plus a JSON
    /// sidecar. One request per iteration, so --rps 50 is 50 iterations/s.
    #[test]
    fn traffic_breakdown_json_multiplies_unique_by_rps() {
        let dir = std::env::temp_dir().join(format!(
            "mf-traffic-breakdown-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut cmd = sample_bench_command();
        cmd.output = dir.clone();
        cmd.target_rps = Some(50);
        cmd.duration = "1200s".to_string();
        let stats = crate::wafbench::WafBenchStats {
            per_file: vec![crate::wafbench::TrafficFileSummary {
                file: "apisix_cve-2026-44087.yaml".into(),
                sent: 5,
                attack: 3,
                normal: 2,
                omitted: 1,
                other: 0,
            }],
            ..Default::default()
        };
        cmd.emit_traffic_file_breakdown(&stats, "what to expect in proxy logs", 1);
        let raw = std::fs::read_to_string(dir.join("traffic-breakdown.json"))
            .expect("traffic-breakdown.json");
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["rps"], 50);
        assert_eq!(v["duration_secs"], 1200);
        assert_eq!(v["files"][0]["sent"]["unique_cases"], 5);
        assert_eq!(v["files"][0]["sent"]["projected_per_second"], 250);
        assert_eq!(v["files"][0]["sent"]["projected_over_run"], 300000);
        assert_eq!(v["files"][0]["attack"]["projected_per_second"], 150);
        assert_eq!(v["files"][0]["normal"]["projected_per_second"], 100);
        for gone in [
            "unique",
            "total",
            "expected_requests",
            "expected_requests_unit",
        ] {
            assert!(
                v["files"][0]["sent"].get(gone).is_none(),
                "{gone} alias must not appear in traffic-breakdown.json"
            );
        }
        assert!(v["note"].as_str().unwrap().contains("Plan, not k6 counters"));
        assert!(v["note"].as_str().unwrap().contains("not traffic on the wire"));
        assert_eq!(v["rate_flag"], "rps");
        assert_eq!(v["requests_per_iteration"], 1);
        assert_eq!(v["effective_iterations_per_second"], 50);
        assert!(v["iterations_per_sec"].is_null());
        let rate = cmd.traffic_projection_rate(1);
        assert_eq!(
            BenchCommand::format_unique_total(5, rate.as_ref()),
            "unique_cases=5 projected_per_second=250 (5 * 50 iterations/s from --rps 50 / 1 requests per iteration)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #79 (e): without --rps, do not invent rps=1. unique*1*60 looked
    /// like a duration (300) on a 60s run.
    #[test]
    fn traffic_breakdown_json_omits_projected_without_rps() {
        let dir = std::env::temp_dir().join(format!(
            "mf-traffic-breakdown-norps-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut cmd = sample_bench_command();
        cmd.output = dir.clone();
        cmd.target_rps = None;
        cmd.duration = "60s".to_string();
        let stats = crate::wafbench::WafBenchStats {
            per_file: vec![crate::wafbench::TrafficFileSummary {
                file: "apisix_cve-2026-44087.yaml".into(),
                sent: 5,
                attack: 3,
                normal: 2,
                omitted: 1,
                other: 0,
            }],
            ..Default::default()
        };
        cmd.emit_traffic_file_breakdown(&stats, "what to expect in proxy logs", 1);
        let raw = std::fs::read_to_string(dir.join("traffic-breakdown.json"))
            .expect("traffic-breakdown.json");
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert!(v["rps"].is_null());
        assert!(v["iterations_per_sec"].is_null());
        assert!(v["rate_flag"].is_null());
        assert!(v["effective_iterations_per_second"].is_null());
        assert_eq!(v["duration_secs"], 60);
        assert_eq!(v["files"][0]["sent"]["unique_cases"], 5);
        assert!(v["files"][0]["sent"]["projected_per_second"].is_null());
        assert!(v["files"][0]["sent"]["projected_over_run"].is_null());
        for gone in ["unique", "total", "expected_requests"] {
            assert!(
                v["files"][0]["sent"].get(gone).is_none(),
                "{gone} alias must not appear when --rps is unset"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write the breakdown for one file (5 sent: 3 attack, 2 normal) and
    /// return the sidecar.
    fn traffic_breakdown_for(
        rps: Option<u32>,
        ips: Option<u32>,
        requests_per_iteration: u64,
        duration: &str,
    ) -> serde_json::Value {
        let dir = tempdir().unwrap();
        let mut cmd = sample_bench_command();
        cmd.output = dir.path().to_path_buf();
        cmd.target_rps = rps;
        cmd.target_ips = ips;
        cmd.duration = duration.to_string();
        let stats = crate::wafbench::WafBenchStats {
            per_file: vec![crate::wafbench::TrafficFileSummary {
                file: "apisix_cve-2026-44087.yaml".into(),
                sent: 5,
                attack: 3,
                normal: 2,
                omitted: 1,
                other: 0,
            }],
            ..Default::default()
        };
        cmd.emit_traffic_file_breakdown(
            &stats,
            "what to expect in proxy logs",
            requests_per_iteration,
        );
        let raw = std::fs::read_to_string(dir.path().join("traffic-breakdown.json")).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    /// #1986: --rps is requests/s since #1948, so the breakdown projects from
    /// --rps / requests per iteration: 950 / 19 = 50 iterations/s, and 5
    /// unique cases give 250 per second, not 5 * 950.
    #[test]
    fn traffic_breakdown_rps_divides_by_requests_per_iteration() {
        let v = traffic_breakdown_for(Some(950), None, 19, "1200s");
        assert_eq!(v["rate_flag"], "rps");
        assert_eq!(v["rps"], 950);
        assert_eq!(v["requests_per_iteration"], 19);
        assert_eq!(v["effective_iterations_per_second"], 50);
        assert_eq!(v["basis"], "50 iterations/s from --rps 950 / 19 requests per iteration");
        assert_eq!(v["files"][0]["sent"]["projected_per_second"], 250);
        assert_eq!(v["files"][0]["sent"]["projected_over_run"], 300_000);
        assert_eq!(v["files"][0]["attack"]["projected_per_second"], 150);
        assert_eq!(v["files"][0]["normal"]["projected_per_second"], 100);
        assert!(v["note"].as_str().unwrap().contains("--rps divided by requests_per_iteration"));
    }

    /// #1986: --iterations-per-sec N is N iterations/s whatever the request
    /// count of an iteration.
    #[test]
    fn traffic_breakdown_ips_uses_the_iteration_rate() {
        let v = traffic_breakdown_for(None, Some(50), 19, "60s");
        assert_eq!(v["rate_flag"], "iterations_per_sec");
        assert!(v["rps"].is_null());
        assert_eq!(v["iterations_per_sec"], 50);
        assert_eq!(v["effective_iterations_per_second"], 50);
        assert_eq!(v["basis"], "50 iterations/s from --iterations-per-sec 50");
        assert_eq!(v["files"][0]["sent"]["projected_per_second"], 250);
        assert_eq!(v["files"][0]["sent"]["projected_over_run"], 15_000);
    }

    /// Not a whole number: rounded to 2 decimal places, as the note says.
    #[test]
    fn traffic_breakdown_rounds_inexact_projections() {
        // 100 / 19 = 5.263 iterations/s; 5 * 100 / 19 = 26.315...; * 60 = 1578.947...
        let v = traffic_breakdown_for(Some(100), None, 19, "60s");
        assert_eq!(v["effective_iterations_per_second"], 5.26);
        assert_eq!(v["files"][0]["sent"]["projected_per_second"], 26.32);
        assert_eq!(v["files"][0]["sent"]["projected_over_run"], 1578.95);
        assert!(v["note"].as_str().unwrap().contains("rounded to 2 decimal places"));
        let rate = TrafficProjectionRate {
            rate: crate::k6_gen::ArrivalRate::RequestsPerSecond(100),
            requests_per_iteration: 19,
        };
        assert_eq!(
            BenchCommand::format_unique_total(5, Some(&rate)),
            "unique_cases=5 projected_per_second=26.32 (5 * 5.26 iterations/s from --rps 100 / 19 requests per iteration)"
        );
    }

    /// #79 (e) wording: plan, not k6 counters, and no "sent" in projected names.
    #[test]
    fn traffic_breakdown_note_keeps_plan_wording() {
        let v = traffic_breakdown_for(Some(950), None, 19, "60s");
        let note = v["note"].as_str().unwrap();
        assert!(note.contains("Plan, not k6 counters"));
        assert!(note.contains("not traffic on the wire"));
        for key in v["files"][0]["sent"].as_object().unwrap().keys() {
            assert!(!key.contains("sent"), "projected names must not say sent: {key}");
        }
    }

    /// #1986: under --iterations-per-sec the capacity advisory's RPS-total is
    /// the implied request rate (iterations/s × requests per iteration ×
    /// targets), not 0.
    #[tokio::test]
    async fn capacity_advisory_shows_implied_request_rate_for_ips() {
        let dir = tempdir().unwrap();
        let mut cmd = rate_command(dir.path(), IterationsPerSecond(7));
        cmd.vus = 150;
        let msg = cmd.capacity_advisory().await.unwrap();
        // 7 iterations/s × 5 operations × 1 target.
        assert!(msg.contains("RPS-total≈35."), "{msg}");

        cmd.operations = Some("POST".to_string());
        let msg = cmd.capacity_advisory().await.unwrap();
        assert!(msg.contains("RPS-total≈7."), "operation filter counts: {msg}");

        let mut cmd = rate_command(dir.path(), RequestsPerSecond(40));
        cmd.vus = 150;
        assert!(cmd.capacity_advisory().await.unwrap().contains("RPS-total≈40."));
        cmd.vus = 10;
        assert_eq!(cmd.capacity_advisory().await, None);
    }

    // #1986: the chosen rate reaches every k6 render path (#79 template rule).
    // Each test runs `execute()` with `--generate-only` (no k6 needed, #1954)
    // and reads the script the path wrote.

    const RATE_SPEC: &str = r#"{
      "openapi": "3.0.0",
      "info": {"title": "users", "version": "1"},
      "paths": {
        "/users": {
          "get": {"operationId": "listUsers", "responses": {"200": {"description": "ok"}}},
          "post": {"operationId": "createUser", "responses": {"201": {"description": "ok"}}}
        },
        "/users/{id}": {
          "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
          "get": {"operationId": "getUser", "responses": {"200": {"description": "ok"}}},
          "put": {"operationId": "updateUser", "responses": {"200": {"description": "ok"}}},
          "delete": {"operationId": "deleteUser", "responses": {"204": {"description": "ok"}}}
        }
      }
    }"#;
    const RATE_SPEC_OPS: u64 = 5;

    /// A generate-only command over `RATE_SPEC` against a closed local port
    /// (the pre-flight probe fails fast and falls back to its heuristic).
    fn rate_command(dir: &std::path::Path, rate: crate::k6_gen::ArrivalRate) -> BenchCommand {
        let spec = dir.join("users.json");
        std::fs::write(&spec, RATE_SPEC).unwrap();
        let mut cmd = sample_bench_command();
        cmd.spec = vec![spec];
        cmd.target = "http://127.0.0.1:9".to_string();
        cmd.output = dir.join("out");
        cmd.generate_only = true;
        cmd.duration = "10s".to_string();
        match rate {
            crate::k6_gen::ArrivalRate::RequestsPerSecond(r) => cmd.target_rps = Some(r),
            crate::k6_gen::ArrivalRate::IterationsPerSecond(i) => cmd.target_ips = Some(i),
        }
        cmd
    }

    fn assert_arrival_rate(script: &str, rate: u32, time_unit_secs: u64) {
        assert!(script.contains("executor: 'constant-arrival-rate'"), "{script}");
        assert!(script.contains(&format!("rate: {rate},")), "{script}");
        assert!(script.contains(&format!("timeUnit: '{time_unit_secs}s',")), "{script}");
    }

    async fn crud_requests_per_iteration(spec: &std::path::Path) -> u64 {
        let parser = SpecParser::from_file(spec).await.unwrap();
        let flows = CrudFlowDetector::detect_flows(&parser.get_operations());
        let steps: u64 = flows.iter().map(|f| f.steps.len() as u64).sum();
        assert!(steps > 1, "fixture must detect a multi-step CRUD flow");
        steps
    }

    use crate::k6_gen::ArrivalRate::{IterationsPerSecond, RequestsPerSecond};

    #[tokio::test]
    async fn rate_reaches_single_target_spec_script() {
        for (rate, k6_rate, unit) in [
            (IterationsPerSecond(7), 7, 1),
            (RequestsPerSecond(100), 100, RATE_SPEC_OPS),
        ] {
            let dir = tempdir().unwrap();
            let cmd = rate_command(dir.path(), rate);
            cmd.execute().await.unwrap();
            let script = std::fs::read_to_string(dir.path().join("out/k6-script.js")).unwrap();
            assert_arrival_rate(&script, k6_rate, unit);
        }
    }

    #[tokio::test]
    async fn rate_reaches_sequential_spec_script() {
        for (rate, k6_rate, unit) in [
            (IterationsPerSecond(7), 7, 1),
            (RequestsPerSecond(100), 100, RATE_SPEC_OPS),
        ] {
            let dir = tempdir().unwrap();
            let mut cmd = rate_command(dir.path(), rate);
            cmd.spec_mode = "sequential".to_string();
            let second = dir.path().join("orders.json");
            std::fs::write(&second, RATE_SPEC.replace("/users", "/orders")).unwrap();
            cmd.spec.push(second);
            cmd.execute().await.unwrap();
            for name in ["k6-users_json.js", "k6-orders_json.js"] {
                let script = std::fs::read_to_string(dir.path().join("out").join(name)).unwrap();
                assert_arrival_rate(&script, k6_rate, unit);
            }
        }
    }

    #[tokio::test]
    async fn rate_reaches_crud_flow_script() {
        for rate in [IterationsPerSecond(7), RequestsPerSecond(100)] {
            let dir = tempdir().unwrap();
            let mut cmd = rate_command(dir.path(), rate);
            cmd.crud_flow = true;
            let steps = crud_requests_per_iteration(&cmd.spec[0]).await;
            cmd.execute().await.unwrap();
            let script =
                std::fs::read_to_string(dir.path().join("out/k6-crud-flow-script.js")).unwrap();
            let (k6_rate, unit) = rate.k6_rate(steps);
            assert_arrival_rate(&script, k6_rate, unit);
            assert!(script.contains("duration: '10s',"), "{script}");
            assert!(!script.contains("ramping-vus"), "{script}");
            assert!(!script.contains("sleep(1);"), "{script}");
        }
    }

    #[tokio::test]
    async fn crud_flow_script_without_rate_keeps_ramping_vus() {
        let dir = tempdir().unwrap();
        let mut cmd = rate_command(dir.path(), IterationsPerSecond(1));
        cmd.target_ips = None;
        cmd.crud_flow = true;
        cmd.execute().await.unwrap();
        let script =
            std::fs::read_to_string(dir.path().join("out/k6-crud-flow-script.js")).unwrap();
        assert!(script.contains("executor: 'ramping-vus'"), "{script}");
        assert!(!script.contains("executor: 'constant-arrival-rate'"), "{script}");
        assert!(script.contains("sleep(1);"), "{script}");
    }

    #[tokio::test]
    async fn rate_reaches_sequential_crud_flow_script() {
        for rate in [IterationsPerSecond(7), RequestsPerSecond(100)] {
            let dir = tempdir().unwrap();
            let mut cmd = rate_command(dir.path(), rate);
            cmd.crud_flow = true;
            cmd.spec_mode = "sequential".to_string();
            let second = dir.path().join("orders.json");
            std::fs::write(&second, RATE_SPEC.replace("/users", "/orders")).unwrap();
            cmd.spec.push(second);
            let steps = crud_requests_per_iteration(&cmd.spec[0]).await;
            cmd.execute().await.unwrap();
            let script =
                std::fs::read_to_string(dir.path().join("out/k6-users_json-crud-flow.js")).unwrap();
            let (k6_rate, unit) = rate.k6_rate(steps);
            assert_arrival_rate(&script, k6_rate, unit);
        }
    }

    #[tokio::test]
    async fn rate_reaches_conformance_load_script() {
        let checks = "custom_checks:\n  - name: \"custom:a\"\n    path: /a\n    method: GET\n    expected_status: 200\n  - name: \"custom:b\"\n    path: /b\n    method: GET\n    expected_status: 200\n";
        for (rate, k6_rate, unit, vus) in [
            (IterationsPerSecond(7), 7, 1, 14),
            (RequestsPerSecond(20), 20, 2, 20),
        ] {
            let dir = tempdir().unwrap();
            let mut cmd = rate_command(dir.path(), rate);
            cmd.spec = Vec::new();
            cmd.conformance = true;
            let checks_path = dir.path().join("checks.yaml");
            std::fs::write(&checks_path, checks).unwrap();
            cmd.conformance_custom = Some(checks_path);
            std::fs::create_dir_all(&cmd.output).unwrap();
            cmd.execute().await.unwrap();
            let script = std::fs::read_to_string(dir.path().join("out/k6-conformance.js")).unwrap();
            assert_arrival_rate(&script, k6_rate, unit);
            // Without --vus the pool is sized from the request rate:
            // 7 passes/s x 2 requests = 14 requests/s (clamped to 10..=200).
            let vus = vus.max(10);
            assert!(script.contains(&format!("preAllocatedVUs: {vus},")), "{script}");
        }
    }

    #[test]
    fn rps_and_ips_together_are_refused() {
        let mut cmd = sample_bench_command();
        cmd.target_rps = Some(10);
        cmd.target_ips = Some(10);
        let err = cmd.arrival_rate().unwrap_err().to_string();
        assert!(err.contains("mutually exclusive"), "{err}");
    }

    /// #1986: the VU sufficiency warning works for both flags, and gives the
    /// same verdict for the same load expressed either way.
    #[test]
    fn vu_sufficiency_warning_covers_both_rate_flags() {
        let probe = crate::preflight::ProbeResult {
            avg_latency: std::time::Duration::from_millis(10),
            samples: 3,
        };
        let mut cmd = sample_bench_command();
        cmd.vus = 5;
        // 19 ops, 632 iterations/s ~ 12000 requests/s, 10ms => ~121 VUs.
        for rate in [IterationsPerSecond(632), RequestsPerSecond(12_000)] {
            let (warn, msg) = cmd.vu_sufficiency_message(rate, 19, Some(&probe)).unwrap();
            assert!(warn, "{msg}");
            assert!(msg.contains(&format!("{} {}", rate.flag(), rate.value())), "{msg}");
            assert!(msg.contains("Bump --vus to ~"), "{msg}");
        }
        let ips = cmd.vu_sufficiency_message(IterationsPerSecond(632), 19, Some(&probe)).unwrap();
        assert!(ips.1.contains("12008 requests/s"), "{}", ips.1);

        cmd.vus = 500;
        for rate in [IterationsPerSecond(632), RequestsPerSecond(12_000)] {
            let (warn, msg) = cmd.vu_sufficiency_message(rate, 19, Some(&probe)).unwrap();
            assert!(!warn, "{msg}");
            assert!(msg.contains("is sufficient for"), "{msg}");
        }
        assert_eq!(cmd.vu_sufficiency_message(IterationsPerSecond(1), 19, None), None);

        // Past the 1000-VU cap the advice names the flag that was passed.
        cmd.vus = 5;
        let (_, msg) = cmd
            .vu_sufficiency_message(IterationsPerSecond(10_000), 19, Some(&probe))
            .unwrap();
        assert!(msg.contains("Drop `--iterations-per-sec`"), "{msg}");
    }
}
