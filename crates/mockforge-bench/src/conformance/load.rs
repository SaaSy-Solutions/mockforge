//! Load mode for custom-check conformance runs (#1788).
//!
//! By default a conformance run is one pass over its check list (#980). When
//! the user passes `--vus`, `--rps` or `-d` explicitly together with
//! `--conformance-custom` (and no `--spec`), the run becomes a load run: the
//! check list is replayed by N workers until the duration ends, optionally
//! rate-capped, and results are aggregated per check name.
//!
//! This module holds the pieces that do not touch HTTP: the plan, the pacing
//! arithmetic, the per-check statistics and the k6 `options` rendering. The
//! executor wires them into the run loop.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Default cap on request/response pairs written by `--export-requests` in a
/// load run. Single-pass runs are never capped.
pub const DEFAULT_EXPORT_CAP: usize = 1000;

/// How many failure details are kept per check name in a load run.
pub const FAILURE_DETAILS_PER_CHECK: usize = 5;

/// How many wire-level network events are kept in a load run.
pub const NETWORK_EVENT_CAP: usize = 1000;

/// Most workers (native) or VUs (k6) a conformance load run accepts.
pub const MAX_VUS: u32 = 1000;

/// Longest load run accepted, in seconds (24h).
pub const MAX_DURATION_SECS: u64 = 24 * 60 * 60;

/// Worker pool for `--rps` without `--vus`: one worker per request per second,
/// between the clap default of 10 and 200. A worker waiting on a response holds
/// one request in flight, so this reaches the rate for responses up to about a
/// second; pass `--vus` for slower targets.
pub fn auto_vus(rps: u32) -> u32 {
    rps.clamp(10, 200)
}

/// Resolved load settings for a conformance run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadPlan {
    /// Concurrent workers (native) or VUs (k6).
    pub vus: u32,
    /// Wall-clock length of the run.
    pub duration: Duration,
    /// Cap on request starts per second across all workers. With
    /// `--iterations-per-sec` it is filled in from the pass size by
    /// [`LoadPlan::with_requests_per_iteration`].
    pub rps: Option<u32>,
    /// `--iterations-per-sec`: passes over the check list per second (#1986).
    pub iterations_per_sec: Option<u32>,
    /// Whether `--vus` was given; when not, the pool is sized from the rate.
    pub vus_explicit: bool,
    /// Max request/response pairs exported in a load run (0 = unlimited).
    pub export_cap: usize,
}

impl LoadPlan {
    /// Decide whether the run is a load run. Returns `Ok(None)` (single pass)
    /// unless at least one of `--vus`, `-d`, `--rps`, `--iterations-per-sec`
    /// was given explicitly, so
    /// the clap defaults (10 VUs, 1m) never switch a plain run into load mode.
    ///
    /// Values outside the supported range are errors, not silent clamps:
    /// `--vus` 1..=1000, `-d` 1s..=24h, `--rps` at least 1. With `--rps` and no
    /// `--vus`, the worker pool is sized from the rate (see [`auto_vus`]) so the
    /// clap default of 10 does not quietly cap the achievable rate.
    pub fn resolve(
        vus_explicit: bool,
        vus: u32,
        duration_explicit: bool,
        duration_secs: u64,
        rps: Option<u32>,
        iterations_per_sec: Option<u32>,
        export_cap: Option<usize>,
    ) -> Result<Option<LoadPlan>, String> {
        if !vus_explicit && !duration_explicit && rps.is_none() && iterations_per_sec.is_none() {
            return Ok(None);
        }
        if rps.is_some() && iterations_per_sec.is_some() {
            return Err("--rps and --iterations-per-sec are mutually exclusive".to_string());
        }
        if iterations_per_sec == Some(0) {
            return Err("--iterations-per-sec must be at least 1".to_string());
        }
        if vus_explicit && !(1..=MAX_VUS).contains(&vus) {
            return Err(format!("--vus must be between 1 and {MAX_VUS} (got {vus})"));
        }
        if duration_explicit && !(1..=MAX_DURATION_SECS).contains(&duration_secs) {
            return Err(format!("-d/--duration must be between 1s and 24h (got {duration_secs}s)"));
        }
        if rps == Some(0) {
            return Err("--rps must be at least 1".to_string());
        }
        let vus = if vus_explicit {
            vus
        } else {
            rps.or(iterations_per_sec).map(auto_vus).unwrap_or(vus).clamp(1, MAX_VUS)
        };
        Ok(Some(LoadPlan {
            vus,
            duration: Duration::from_secs(duration_secs.clamp(1, MAX_DURATION_SECS)),
            rps,
            iterations_per_sec,
            vus_explicit,
            export_cap: export_cap.unwrap_or(DEFAULT_EXPORT_CAP),
        }))
    }

    /// Fill in the request cap for `--iterations-per-sec` once the pass size
    /// is known (#1986): N passes per second of R requests each is N x R
    /// requests per second. Without `--vus` the pool is re-sized from that
    /// request rate, as it is for `--rps`. A `--rps` plan is returned as is.
    #[must_use]
    pub fn with_requests_per_iteration(mut self, requests_per_iteration: u64) -> Self {
        if let Some(ips) = self.iterations_per_sec {
            let rps = u64::from(ips)
                .saturating_mul(requests_per_iteration.max(1))
                .min(u64::from(u32::MAX)) as u32;
            self.rps = Some(rps);
            if !self.vus_explicit {
                self.vus = auto_vus(rps).clamp(1, MAX_VUS);
            }
        }
        self
    }

    /// Render the k6 `options` entries that replace `vus: 1, iterations: 1`.
    ///
    /// `requests_per_iteration` is how many requests one run of the default
    /// function sends (checks x repeat x chain_iterations). k6's arrival-rate
    /// executor counts iterations, so `--rps` is converted to iterations by
    /// stretching the time unit: `rate: R, timeUnit: '<reqs>s'` is R requests
    /// per second. `--iterations-per-sec N` is `rate: N, timeUnit: '1s'`
    /// (#1986).
    pub fn k6_options_js(&self, requests_per_iteration: u64) -> String {
        let plan = self.clone().with_requests_per_iteration(requests_per_iteration);
        let secs = plan.duration.as_secs();
        let rate = match (plan.iterations_per_sec, plan.rps) {
            (Some(ips), _) => Some((ips, 1)),
            (None, Some(rps)) => Some((rps, requests_per_iteration.max(1))),
            (None, None) => None,
        };
        match rate {
            None => format!("  vus: {},\n  duration: '{}s',\n", plan.vus, secs),
            Some((rate, time_unit)) => format!(
                "  scenarios: {{\n    conformance_load: {{\n      executor: 'constant-arrival-rate',\n      rate: {},\n      timeUnit: '{}s',\n      duration: '{}s',\n      preAllocatedVUs: {},\n      maxVUs: {},\n    }},\n  }},\n",
                rate,
                time_unit,
                secs,
                plan.vus,
                plan.vus
            ),
        }
    }
}

/// Shared request-start scheduler: every request takes the next free slot, so
/// the rate cap holds across all workers and across parallel `repeat` requests.
///
/// It is a leaky bucket: a slot is `max(next_free, now)`, so after a stall (a
/// slow target, a long `request_delay_ms`) the missed slots are not granted in
/// a burst; the rate resumes from `now`.
#[derive(Debug)]
pub struct Pacer {
    start: Instant,
    deadline: Instant,
    interval_ns: Option<u64>,
    /// Earliest start of the next request, in ns since `start`.
    next_free_ns: AtomicU64,
    aborted: AtomicBool,
}

impl Pacer {
    pub fn new(start: Instant, duration: Duration, rps: Option<u32>) -> Self {
        Self {
            start,
            deadline: start + duration,
            interval_ns: rps.map(|r| 1_000_000_000u64 / r.max(1) as u64),
            next_free_ns: AtomicU64::new(0),
            aborted: AtomicBool::new(false),
        }
    }

    /// Stop handing out slots (Ctrl-C): in-flight requests finish, nothing new
    /// is sent.
    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    /// Reserve the next slot, returning when it opens, or `None` when the run
    /// is over (deadline, abort, or the slot falls after the deadline).
    fn reserve(&self, now: Instant) -> Option<Instant> {
        if self.expired() {
            return None;
        }
        let Some(interval) = self.interval_ns else {
            return Some(now);
        };
        let now_ns =
            now.saturating_duration_since(self.start).as_nanos().min(u64::MAX as u128) as u64;
        let mut slot = 0;
        self.next_free_ns
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |free| {
                slot = free.max(now_ns);
                Some(slot.saturating_add(interval))
            })
            .ok();
        let at = self.start + Duration::from_nanos(slot);
        (at < self.deadline).then_some(at)
    }

    /// Wait for the next slot. Returns false when the run is over and the
    /// request must not be sent.
    pub async fn acquire(&self) -> bool {
        let now = Instant::now();
        let Some(at) = self.reserve(now) else {
            return false;
        };
        if at > now {
            tokio::time::sleep(at - now).await;
        }
        !self.aborted.load(Ordering::SeqCst)
    }

    /// Sleep `d`, but never past the end of the run, and wake early on abort.
    pub async fn sleep(&self, d: Duration) {
        let end = (Instant::now() + d).min(self.deadline);
        while Instant::now() < end && !self.aborted.load(Ordering::SeqCst) {
            let step = (end - Instant::now()).min(Duration::from_millis(100));
            tokio::time::sleep(step).await;
        }
    }

    pub fn expired(&self) -> bool {
        self.aborted.load(Ordering::SeqCst) || Instant::now() >= self.deadline
    }
}

const HIST_BUCKETS: usize = 160;

/// Log-scale latency histogram (quarter-octave buckets, about 19% wide) so a
/// multi-minute run keeps constant memory per check.
#[derive(Debug, Clone)]
pub struct LatencyHist {
    buckets: Vec<u64>,
    count: u64,
    sum_us: u128,
    min_us: u64,
    max_us: u64,
}

impl Default for LatencyHist {
    fn default() -> Self {
        Self {
            buckets: vec![0; HIST_BUCKETS],
            count: 0,
            sum_us: 0,
            min_us: u64::MAX,
            max_us: 0,
        }
    }
}

impl LatencyHist {
    fn bucket_of(us: u64) -> usize {
        if us <= 1 {
            return 0;
        }
        (((us as f64).log2() * 4.0).floor() as usize).min(HIST_BUCKETS - 1)
    }

    fn upper_us(bucket: usize) -> u64 {
        2f64.powf((bucket as f64 + 1.0) / 4.0).ceil() as u64
    }

    pub fn record(&mut self, d: Duration) {
        let us = d.as_micros().min(u64::MAX as u128) as u64;
        self.buckets[Self::bucket_of(us)] += 1;
        self.count += 1;
        self.sum_us += us as u128;
        self.min_us = self.min_us.min(us);
        self.max_us = self.max_us.max(us);
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    /// Value at percentile `p` (0.0..=1.0), clamped to the observed range.
    pub fn percentile_us(&self, p: f64) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let target = ((p * self.count as f64).ceil() as u64).clamp(1, self.count);
        let mut cum = 0u64;
        for (i, c) in self.buckets.iter().enumerate() {
            cum += c;
            if cum >= target {
                return Self::upper_us(i).clamp(self.min_us, self.max_us);
            }
        }
        self.max_us
    }

    fn to_json(&self) -> serde_json::Value {
        let ms = |us: u64| (us as f64) / 1000.0;
        if self.count == 0 {
            return serde_json::json!({});
        }
        serde_json::json!({
            "min": ms(self.min_us),
            "mean": (self.sum_us as f64 / self.count as f64) / 1000.0,
            "p50": ms(self.percentile_us(0.50)),
            "p95": ms(self.percentile_us(0.95)),
            "p99": ms(self.percentile_us(0.99)),
            "max": ms(self.max_us),
        })
    }
}

/// Whole-run figures that go in the `load` section next to the per-check stats.
#[derive(Debug, Clone, Copy)]
pub struct RunSummary {
    /// Wall-clock time of the run.
    pub elapsed: Duration,
    /// Start of the run to the last response: the window `achieved_rps` is over.
    pub send_window: Duration,
    /// Stopped by Ctrl-C before the duration ended.
    pub interrupted: bool,
    pub peak_in_flight: u64,
    pub exported: usize,
    pub export_dropped: u64,
}

/// Aggregated outcome of one check name across the whole load run.
#[derive(Debug, Clone, Default)]
pub struct CheckStats {
    pub passes: u64,
    pub fails: u64,
    /// HTTP status -> count. Key 0 is a wire-level error (no response).
    pub statuses: BTreeMap<u16, u64>,
    pub latency: LatencyHist,
}

/// Per-check aggregation for a load run.
#[derive(Debug, Default)]
pub struct LoadStats {
    pub checks: BTreeMap<String, CheckStats>,
}

impl LoadStats {
    pub fn record(&mut self, name: &str, passed: bool, status: Option<u16>, latency: Duration) {
        let e = self.checks.entry(name.to_string()).or_default();
        if passed {
            e.passes += 1;
        } else {
            e.fails += 1;
        }
        *e.statuses.entry(status.unwrap_or(0)).or_insert(0) += 1;
        e.latency.record(latency);
    }

    pub fn total_requests(&self) -> u64 {
        self.checks.values().map(|c| c.passes + c.fails).sum()
    }

    /// (passes, fails) per check name, in the shape `ConformanceReport` takes.
    pub fn pass_fail(&self) -> std::collections::HashMap<String, (u64, u64)> {
        self.checks.iter().map(|(k, v)| (k.clone(), (v.passes, v.fails))).collect()
    }

    /// The `load` section added to `conformance-report.json`.
    pub fn to_json(&self, plan: &LoadPlan, run: &RunSummary) -> serde_json::Value {
        let RunSummary {
            elapsed,
            send_window,
            interrupted,
            peak_in_flight,
            exported,
            export_dropped,
        } = *run;
        let total = self.total_requests();
        let secs = elapsed.as_secs_f64().max(0.001);
        let window = send_window.as_secs_f64().max(0.001);
        let mut checks = serde_json::Map::new();
        for (name, c) in &self.checks {
            let mut statuses = serde_json::Map::new();
            for (s, n) in &c.statuses {
                let key = if *s == 0 {
                    "error".to_string()
                } else {
                    s.to_string()
                };
                statuses.insert(key, serde_json::json!(n));
            }
            checks.insert(
                name.clone(),
                serde_json::json!({
                    "requests": c.passes + c.fails,
                    "passes": c.passes,
                    "fails": c.fails,
                    "status": statuses,
                    "latency_ms": c.latency.to_json(),
                }),
            );
        }
        serde_json::json!({
            "mode": "load",
            "vus": plan.vus,
            "duration_secs": plan.duration.as_secs(),
            "rps_cap": plan.rps,
            "elapsed_secs": secs,
            "send_window_secs": window,
            "interrupted": interrupted,
            "total_requests": total,
            "achieved_rps": total as f64 / window,
            "peak_in_flight": peak_in_flight,
            "export": {
                "cap": plan.export_cap,
                "exported": exported,
                "dropped": export_dropped,
            },
            "checks": checks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(
        vus_explicit: bool,
        vus: u32,
        dur_explicit: bool,
        dur: u64,
        rps: Option<u32>,
    ) -> LoadPlan {
        LoadPlan::resolve(vus_explicit, vus, dur_explicit, dur, rps, None, None)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn no_explicit_flag_means_single_pass() {
        assert_eq!(LoadPlan::resolve(false, 10, false, 60, None, None, None), Ok(None));
    }

    #[test]
    fn any_explicit_flag_switches_to_load() {
        let p = plan(true, 4, false, 60, None);
        assert_eq!((p.vus, p.duration, p.rps), (4, Duration::from_secs(60), None));
        let p = plan(false, 10, true, 3, None);
        assert_eq!(p.duration, Duration::from_secs(3));
        let p = LoadPlan::resolve(false, 10, false, 60, Some(20), None, Some(5))
            .unwrap()
            .unwrap();
        assert_eq!((p.rps, p.export_cap), (Some(20), 5));
    }

    #[test]
    fn out_of_range_values_are_errors() {
        let r = |ve, v, de, d, rps| LoadPlan::resolve(ve, v, de, d, rps, None, None);
        assert!(r(true, 0, false, 60, None).unwrap_err().contains("--vus"));
        assert!(r(true, 1001, false, 60, None).is_err());
        assert!(r(true, 1000, false, 60, None).is_ok());
        assert!(r(false, 10, true, 0, None).unwrap_err().contains("duration"));
        assert!(r(false, 10, true, 86_401, None).is_err());
        assert!(r(false, 10, true, 86_400, None).is_ok());
        assert!(r(false, 10, false, 60, Some(0)).unwrap_err().contains("--rps"));
    }

    #[test]
    fn rps_without_vus_sizes_the_pool_from_the_rate() {
        assert_eq!(plan(false, 10, true, 5, Some(5)).vus, 10);
        assert_eq!(plan(false, 10, true, 5, Some(50)).vus, 50);
        assert_eq!(plan(false, 10, true, 5, Some(5000)).vus, 200);
        assert_eq!(plan(true, 3, true, 5, Some(500)).vus, 3, "explicit --vus wins");
    }

    /// #1986: `--iterations-per-sec` is passes per second; the request cap is
    /// filled in from the pass size, and the pool is sized from it.
    #[test]
    fn iterations_per_sec_plan() {
        let ips = |ve, v, n| LoadPlan::resolve(ve, v, true, 3, None, Some(n), None);
        let p = ips(false, 10, 7).unwrap().unwrap();
        assert_eq!((p.rps, p.iterations_per_sec), (None, Some(7)));
        let p = p.with_requests_per_iteration(8);
        assert_eq!((p.rps, p.vus), (Some(56), 56));
        let p = ips(true, 3, 7).unwrap().unwrap().with_requests_per_iteration(8);
        assert_eq!((p.rps, p.vus), (Some(56), 3), "explicit --vus wins");
        assert!(ips(false, 10, 0).unwrap_err().contains("--iterations-per-sec"));
        let both = LoadPlan::resolve(false, 10, false, 60, Some(1), Some(1), None);
        assert!(both.unwrap_err().contains("mutually exclusive"));
        // A --rps plan is unchanged by the pass size.
        let p = plan(false, 10, true, 3, Some(20)).with_requests_per_iteration(8);
        assert_eq!((p.rps, p.vus), (Some(20), 20));
    }

    #[test]
    fn k6_options_ips_is_rate_per_second() {
        let p = LoadPlan::resolve(false, 10, true, 3, None, Some(7), None).unwrap().unwrap();
        let js = p.k6_options_js(8);
        assert!(js.contains("executor: 'constant-arrival-rate'"), "{js}");
        assert!(js.contains("rate: 7,"), "{js}");
        assert!(js.contains("timeUnit: '1s',"), "{js}");
        assert!(js.contains("preAllocatedVUs: 56,"), "{js}");
    }

    #[test]
    fn slots_are_evenly_spaced_when_no_stall() {
        let start = Instant::now();
        let p = Pacer::new(start, Duration::from_secs(3), Some(20));
        let slots: Vec<_> = (0..4).map(|_| p.reserve(start).unwrap() - start).collect();
        assert_eq!(slots[0], Duration::ZERO);
        assert_eq!(slots[1], Duration::from_millis(50));
        assert_eq!(slots[3], Duration::from_millis(150));
    }

    #[test]
    fn a_stall_does_not_bank_slots() {
        // Leaky bucket: after a 1s stall at 20 rps the next slots start at
        // "now" and are 50ms apart, not granted all at once.
        let start = Instant::now();
        let p = Pacer::new(start, Duration::from_secs(10), Some(20));
        p.reserve(start).unwrap();
        let later = start + Duration::from_secs(1);
        let a = p.reserve(later).unwrap();
        let b = p.reserve(later).unwrap();
        let c = p.reserve(later).unwrap();
        assert_eq!(a, later);
        assert_eq!(b - a, Duration::from_millis(50));
        assert_eq!(c - b, Duration::from_millis(50));
    }

    #[test]
    fn slots_past_the_deadline_are_refused() {
        let start = Instant::now();
        let p = Pacer::new(start, Duration::from_secs(1), Some(2));
        assert!(p.reserve(start).is_some());
        assert!(p.reserve(start).is_some());
        assert!(p.reserve(start).is_none());
    }

    #[tokio::test]
    async fn rate_holds_after_a_real_stall() {
        let p = Pacer::new(Instant::now(), Duration::from_secs(30), Some(100));
        for _ in 0..5 {
            assert!(p.acquire().await);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let t = Instant::now();
        for _ in 0..11 {
            assert!(p.acquire().await);
        }
        // 11 slots at 100 rps span 100ms. A banked burst would take about 0.
        assert!(t.elapsed() >= Duration::from_millis(90), "{:?}", t.elapsed());
    }

    #[tokio::test]
    async fn abort_stops_acquire_and_wakes_sleep() {
        let p = Pacer::new(Instant::now(), Duration::from_secs(30), None);
        assert!(p.acquire().await);
        p.abort();
        assert!(!p.acquire().await);
        let t = Instant::now();
        p.sleep(Duration::from_secs(10)).await;
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn sleep_never_outlasts_the_deadline() {
        let p = Pacer::new(Instant::now(), Duration::from_millis(150), None);
        let t = Instant::now();
        p.sleep(Duration::from_secs(10)).await;
        assert!(t.elapsed() < Duration::from_millis(600), "{:?}", t.elapsed());
    }

    #[tokio::test]
    async fn pacer_grants_rps_times_duration_slots() {
        let start = Instant::now();
        let p = Pacer::new(start, Duration::from_millis(500), Some(40));
        let mut granted = 0;
        while p.acquire().await {
            granted += 1;
        }
        assert_eq!(granted, 20);
        assert!(start.elapsed() < Duration::from_millis(900));
    }

    #[tokio::test]
    async fn pacer_without_rps_only_stops_at_deadline() {
        let p = Pacer::new(Instant::now(), Duration::from_millis(30), None);
        assert!(p.acquire().await);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!p.acquire().await);
        assert!(p.expired());
    }

    #[test]
    fn k6_options_vus_and_duration() {
        let p = plan(true, 4, true, 3, None);
        assert_eq!(p.k6_options_js(8), "  vus: 4,\n  duration: '3s',\n");
    }

    #[test]
    fn k6_options_rps_uses_arrival_rate_scaled_by_requests_per_iteration() {
        let p = plan(false, 10, true, 3, Some(20));
        let js = p.k6_options_js(8);
        assert!(js.contains("executor: 'constant-arrival-rate'"));
        assert!(js.contains("rate: 20,"));
        assert!(js.contains("timeUnit: '8s',"));
        assert!(js.contains("duration: '3s',"));
        assert!(js.contains("preAllocatedVUs: 20,"));
        assert!(!js.contains("iterations"));
    }

    #[test]
    fn histogram_percentiles_are_within_bucket_resolution() {
        let mut h = LatencyHist::default();
        for ms in 1..=100u64 {
            h.record(Duration::from_millis(ms));
        }
        let p50 = h.percentile_us(0.5) as f64 / 1000.0;
        let p99 = h.percentile_us(0.99) as f64 / 1000.0;
        assert!((40.0..=65.0).contains(&p50), "p50={p50}");
        assert!((95.0..=100.0).contains(&p99), "p99={p99}");
        assert_eq!(h.count(), 100);
        assert_eq!(h.percentile_us(1.0), 100_000);
    }

    #[test]
    fn stats_aggregate_per_check_with_status_distribution() {
        let mut s = LoadStats::default();
        s.record("a", true, Some(200), Duration::from_millis(5));
        s.record("a", false, Some(403), Duration::from_millis(7));
        s.record("a", false, None, Duration::from_millis(9));
        s.record("b", true, Some(200), Duration::from_millis(1));
        assert_eq!(s.total_requests(), 4);
        let pf = s.pass_fail();
        assert_eq!(pf["a"], (1, 2));
        assert_eq!(pf["b"], (1, 0));
        let pl = plan(true, 2, true, 1, None);
        let run = RunSummary {
            elapsed: Duration::from_secs(2),
            send_window: Duration::from_secs(1),
            interrupted: false,
            peak_in_flight: 2,
            exported: 0,
            export_dropped: 0,
        };
        let j = s.to_json(&pl, &run);
        assert_eq!(j["checks"]["a"]["status"]["403"], 1);
        assert_eq!(j["checks"]["a"]["status"]["error"], 1);
        assert_eq!(j["checks"]["a"]["requests"], 3);
        assert_eq!(j["total_requests"], 4);
        assert_eq!(j["achieved_rps"], 4.0, "rate is over the send window, not elapsed");
        assert_eq!(j["interrupted"], false);
    }
}
