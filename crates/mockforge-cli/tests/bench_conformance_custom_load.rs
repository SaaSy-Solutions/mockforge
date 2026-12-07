//! `mockforge bench --conformance --conformance-custom` load options (#1788).
//!
//! Every test drives the real `mockforge` binary against a local origin that
//! counts the requests that reach it, so the numbers are wire-level.
//!
//! `MOCKFORGE_BIN` points the tests at another binary (used to run them against
//! `main` as a negative control). The k6 tests need a real k6: they use
//! `MOCKFORGE_TEST_K6` or `K6_BIN` (path to the binary) or the first `k6` on PATH, and fail (not skip)
//! when `MOCKFORGE_REQUIRE_K6=1` (CI sets it) and none is found.

use assert_cmd::cargo::cargo_bin;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const CHECKS: usize = 4;

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    in_flight: AtomicU64,
    peak: AtomicU64,
    by_path: Mutex<BTreeMap<String, u64>>,
}

struct Origin {
    addr: std::net::SocketAddr,
    c: Arc<Counters>,
}

impl Origin {
    fn hits(&self) -> u64 {
        self.c.hits.load(Ordering::SeqCst)
    }
    fn peak(&self) -> u64 {
        self.c.peak.load(Ordering::SeqCst)
    }
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// Raw HTTP/1.1 keep-alive origin: 200 "ok" after 20ms, counting every request.
async fn origin() -> Origin {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let c = Arc::new(Counters::default());
    let cc = c.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let c = cc.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let head = String::from_utf8_lossy(&buf[..end]).to_string();
                    buf.drain(..end);
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    c.hits.fetch_add(1, Ordering::SeqCst);
                    *c.by_path.lock().unwrap().entry(path).or_insert(0) += 1;
                    let now = c.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    c.peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    c.in_flight.fetch_sub(1, Ordering::SeqCst);
                    let resp = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\ncontent-type: text/plain\r\n\r\nok";
                    if sock.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Origin { addr, c }
}

fn checks_yaml(prefix: &str) -> String {
    let mut y = String::from(prefix);
    y.push_str("custom_checks:\n");
    for i in 1..=CHECKS {
        y.push_str(&format!(
            "  - name: 'custom:c{i}'\n    method: GET\n    path: '/t/{i}'\n    expected_status: 200\n"
        ));
    }
    y
}

fn write_yaml(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

fn mockforge() -> Command {
    let bin = std::env::var_os("MOCKFORGE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| cargo_bin("mockforge"));
    Command::new(bin)
}

fn k6_dir() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MOCKFORGE_TEST_K6").or_else(|| std::env::var_os("K6_BIN")) {
        return PathBuf::from(p).parent().map(|d| d.to_path_buf());
    }
    std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).find(|d| d.join("k6").is_file()))
}

/// Run bench and return the parsed conformance-report.json.
fn run_bench(url: &str, yaml: &Path, out: &Path, extra: &[&str], k6: bool) -> serde_json::Value {
    let mut cmd = mockforge();
    cmd.args(["bench", "--conformance", "--conformance-custom"])
        .arg(yaml)
        .args(["--target", url, "--output"])
        .arg(out)
        .args(extra);
    if k6 {
        let dir = k6_dir().expect("k6 not found");
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.arg("--use-k6").env("PATH", format!("{}:{}", dir.display(), path));
    }
    let o = cmd.output().unwrap();
    let text =
        format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let report = out.join("conformance-report.json");
    let body = std::fs::read_to_string(&report)
        .unwrap_or_else(|e| panic!("no report ({e}); exit={:?}\n{text}", o.status));
    serde_json::from_str(&body).unwrap()
}

fn have_k6() -> bool {
    if k6_dir().is_some() {
        return true;
    }
    assert!(
        std::env::var("MOCKFORGE_REQUIRE_K6").map_or(true, |v| v != "1")
            && std::env::var("REQUIRE_K6").is_err(),
        "MOCKFORGE_REQUIRE_K6 is set but k6 was not found on PATH or in K6_BIN"
    );
    eprintln!("k6 not found, skipping");
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_is_exactly_one_pass_native() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    let r = tokio::task::spawn_blocking(move || run_bench(&url, &y, &out, &[], false))
        .await
        .unwrap();
    assert_eq!(o.hits(), CHECKS as u64);
    assert!(r.get("load").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chain_iterations_still_multiplies_a_default_run() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml("chain_iterations: 3\n\n"));
    let url = o.url();
    let out = dir.path().join("out");
    tokio::task::spawn_blocking(move || run_bench(&url, &y, &out, &[], false))
        .await
        .unwrap();
    assert_eq!(o.hits(), (CHECKS * 3) as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn load_flags_do_not_touch_builtin_conformance() {
    // No --conformance-custom: built-in reference checks. Flags are ignored, so
    // the request count equals a run without them.
    let base = origin().await;
    let loaded = origin().await;
    let dir = tempfile::tempdir().unwrap();
    for (o, extra) in [
        (&base, vec![]),
        (&loaded, vec!["--vus", "4", "-d", "2s", "--rps", "50"]),
    ] {
        let url = o.url();
        let out = dir.path().join(format!("o{}", extra.len()));
        let o2 = tokio::task::spawn_blocking(move || {
            let mut cmd = mockforge();
            cmd.args(["bench", "--conformance", "--target", &url, "--output"])
                .arg(&out)
                .args(&extra);
            cmd.output().unwrap()
        })
        .await
        .unwrap();
        assert!(!o2.stdout.is_empty());
    }
    assert!(base.hits() > 10);
    assert_eq!(base.hits(), loaded.hits());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vus_and_duration_native() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    let out2 = out.clone();
    let r = tokio::task::spawn_blocking(move || {
        run_bench(&url, &y, &out2, &["--vus", "4", "-d", "3s"], false)
    })
    .await
    .unwrap();
    let hits = o.hits();
    eprintln!("native --vus 4 -d 3s: hits={hits} peak={}", o.peak());
    assert!(hits > 20 * CHECKS as u64, "hits={hits}");
    assert!(o.peak() >= 2 && o.peak() <= 4, "peak={}", o.peak());
    // report counts match the wire, per check
    assert_eq!(r["load"]["total_requests"].as_u64().unwrap(), hits);
    let by_path = o.c.by_path.lock().unwrap().clone();
    for i in 1..=CHECKS {
        let c = &r["load"]["checks"][format!("custom:c{i}")];
        assert_eq!(c["requests"].as_u64().unwrap(), by_path[&format!("/t/{i}")]);
        assert_eq!(c["status"]["200"].as_u64().unwrap(), c["requests"].as_u64().unwrap());
        assert_eq!(c["fails"], 0);
        assert!(c["latency_ms"]["p50"].as_f64().unwrap() >= 15.0);
    }
    assert_eq!(r["load"]["vus"], 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rps_native() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    tokio::task::spawn_blocking(move || {
        run_bench(&url, &y, &out, &["--rps", "20", "-d", "3s"], false)
    })
    .await
    .unwrap();
    let hits = o.hits();
    eprintln!("native --rps 20 -d 3s: hits={hits}");
    assert!((50..=68).contains(&hits), "hits={hits}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn export_requests_is_capped_under_load() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    let out2 = out.clone();
    let r = tokio::task::spawn_blocking(move || {
        run_bench(
            &url,
            &y,
            &out2,
            &[
                "--vus",
                "4",
                "-d",
                "2s",
                "--export-requests",
                "--export-requests-cap",
                "25",
            ],
            false,
        )
    })
    .await
    .unwrap();
    let exported: Vec<serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(out.join("conformance-requests.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(exported.len(), 25);
    assert_eq!(r["load"]["export"]["exported"], 25);
    assert!(r["load"]["export"]["dropped"].as_u64().unwrap() > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_is_exactly_one_pass_k6() {
    if !have_k6() {
        return;
    }
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    tokio::task::spawn_blocking(move || run_bench(&url, &y, &out, &[], true))
        .await
        .unwrap();
    assert_eq!(o.hits(), CHECKS as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vus_and_duration_k6() {
    if !have_k6() {
        return;
    }
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    let r = tokio::task::spawn_blocking(move || {
        run_bench(&url, &y, &out, &["--vus", "4", "-d", "3s"], true)
    })
    .await
    .unwrap();
    let hits = o.hits();
    eprintln!("k6 --vus 4 -d 3s: hits={hits} peak={}", o.peak());
    assert!(hits > 20 * CHECKS as u64, "hits={hits}");
    assert!(o.peak() >= 2 && o.peak() <= 4, "peak={}", o.peak());
    let passes: u64 = r["checks"]
        .as_object()
        .unwrap()
        .values()
        .map(|c| c["passes"].as_u64().unwrap())
        .sum();
    assert_eq!(passes, hits);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rps_k6() {
    if !have_k6() {
        return;
    }
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    tokio::task::spawn_blocking(move || {
        run_bench(&url, &y, &out, &["--rps", "20", "-d", "3s"], true)
    })
    .await
    .unwrap();
    let hits = o.hits();
    eprintln!("k6 --rps 20 -d 3s: hits={hits}");
    assert!((50..=70).contains(&hits), "hits={hits}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ctrl_c_writes_the_partial_report_and_export() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let out = dir.path().join("out");
    let mut child = mockforge()
        .args(["bench", "--conformance", "--conformance-custom"])
        .arg(&y)
        .args([
            "--target",
            &o.url(),
            "--vus",
            "4",
            "-d",
            "60s",
            "--export-requests",
            "--output",
        ])
        .arg(&out)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while o.hits() < 40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let t = std::time::Instant::now();
    let status = Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    assert!(status.success());
    let exit = tokio::task::spawn_blocking(move || child.wait().unwrap()).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(10), "took {:?} to stop", t.elapsed());
    let _ = exit;
    let r: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(out.join("conformance-report.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(r["load"]["interrupted"], true);
    assert_eq!(r["load"]["total_requests"].as_u64().unwrap(), o.hits());
    let exported: Vec<serde_json::Value> = serde_json::from_str(
        &std::fs::read_to_string(out.join("conformance-requests.json")).unwrap(),
    )
    .unwrap();
    assert!(!exported.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_delay_does_not_run_past_the_duration() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    let t = std::time::Instant::now();
    let r = tokio::task::spawn_blocking(move || {
        run_bench(
            &url,
            &y,
            &out,
            &["--vus", "1", "-d", "2s", "--conformance-delay", "5000"],
            false,
        )
    })
    .await
    .unwrap();
    // each 5s delay used to outlast the 2s run; now the run ends with it
    assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
    // the rate is over the window requests were sent in, not the whole run
    assert!(
        r["load"]["send_window_secs"].as_f64().unwrap()
            <= r["load"]["elapsed_secs"].as_f64().unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn out_of_range_vus_is_a_clear_error() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = tokio::task::spawn_blocking(move || {
        mockforge()
            .args(["bench", "--conformance", "--conformance-custom"])
            .arg(&y)
            .args(["--target", &url, "--vus", "5000", "--output"])
            .arg(dir.path().join("out"))
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("--vus must be between 1 and 1000"), "{text}");
    assert_eq!(o.hits(), 0);
}

/// Run bench and return (exit success, combined output); no report needed.
fn run_bench_raw(url: &str, yaml: &Path, out: &Path, extra: &[&str]) -> (bool, String) {
    let o = mockforge()
        .args(["bench", "--conformance", "--conformance-custom"])
        .arg(yaml)
        .args(["--target", url, "--output"])
        .arg(out)
        .args(extra)
        .output()
        .unwrap();
    let text =
        format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    (o.status.success(), text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_filter_runs_one_check_under_load_native() {
    // #79: run one check of a file, here at a rate for a duration.
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    tokio::task::spawn_blocking(move || {
        run_bench(
            &url,
            &y,
            &out,
            &[
                "--conformance-custom-filter",
                "^custom:c2$",
                "--rps",
                "20",
                "-d",
                "2s",
            ],
            false,
        )
    })
    .await
    .unwrap();
    let by_path = o.c.by_path.lock().unwrap().clone();
    assert_eq!(by_path.keys().collect::<Vec<_>>(), vec!["/t/2"], "{by_path:?}");
    assert!((35..=41).contains(&o.hits()), "hits={}", o.hits());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_filter_runs_one_check_k6() {
    if !have_k6() {
        return;
    }
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    tokio::task::spawn_blocking(move || {
        run_bench(&url, &y, &out, &["--conformance-custom-filter", "^custom:c3$"], true)
    })
    .await
    .unwrap();
    let by_path = o.c.by_path.lock().unwrap().clone();
    assert_eq!(by_path.into_iter().collect::<Vec<_>>(), vec![("/t/3".to_string(), 1)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_filter_matching_nothing_fails_and_sends_nothing() {
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(dir.path(), "c.yaml", &checks_yaml(""));
    let url = o.url();
    let out = dir.path().join("out");
    let (ok, text) = tokio::task::spawn_blocking(move || {
        run_bench_raw(&url, &y, &out, &["--conformance-custom-filter", "^custom:c9$"])
    })
    .await
    .unwrap();
    assert!(!ok, "{text}");
    assert!(text.contains("matches none of the 4 custom checks"), "{text}");
    assert_eq!(o.hits(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_upload_fails_and_sends_nothing() {
    // #79: the request used to go out with no body and pass.
    let o = origin().await;
    let dir = tempfile::tempdir().unwrap();
    let y = write_yaml(
        dir.path(),
        "c.yaml",
        "custom_checks:\n  - name: 'custom:up'\n    method: PUT\n    path: '/t/up'\n    expected_status: 200\n    uploads:\n      - path: 'missing.json'\n        content_type: 'application/json'\n        field_name: 'doc'\n",
    );
    let url = o.url();
    let out = dir.path().join("out");
    let (ok, text) = tokio::task::spawn_blocking(move || run_bench_raw(&url, &y, &out, &[]))
        .await
        .unwrap();
    assert!(!ok, "{text}");
    assert!(text.contains("cannot read upload"), "{text}");
    assert_eq!(o.hits(), 0);
}
