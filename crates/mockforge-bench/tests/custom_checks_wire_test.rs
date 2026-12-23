//! Wire-level tests for custom-check bodies, headers and request targets
//! (#1766, #1767).
//!
//! Every test sends real requests to a local raw-socket listener that records
//! the exact bytes it receives, and asserts on those bytes: request line,
//! header order and repeats, body bytes. The k6 tests run a real k6 binary
//! (`MOCKFORGE_TEST_K6=/path/to/k6`, or `k6` on PATH); without one they print
//! a notice and return, and with `MOCKFORGE_REQUIRE_K6=1` they fail instead.

use mockforge_bench::conformance::{
    ConformanceConfig, ConformanceGenerator, CustomConformanceConfig, NativeConformanceExecutor,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ---------------------------------------------------------------- listener

#[derive(Clone, Debug)]
struct Captured {
    raw: Vec<u8>,
}

impl Captured {
    fn head_end(&self) -> usize {
        find(&self.raw, b"\r\n\r\n").expect("complete request head")
    }
    /// The request line without CRLF.
    fn request_line(&self) -> &[u8] {
        let end = find(&self.raw, b"\r\n").unwrap();
        &self.raw[..end]
    }
    /// Header lines in wire order, as written.
    fn header_lines(&self) -> Vec<Vec<u8>> {
        let head = &self.raw[..self.head_end()];
        head.split(|b| *b == b'\n')
            .skip(1)
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l).to_vec())
            .collect()
    }
    /// Values of every header with this name (case-insensitive), in order.
    fn header_values(&self, name: &str) -> Vec<String> {
        self.header_lines()
            .iter()
            .filter_map(|l| {
                let s = String::from_utf8_lossy(l).into_owned();
                let (k, v) = s.split_once(':')?;
                k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
            .collect()
    }
    fn body(&self) -> &[u8] {
        &self.raw[self.head_end() + 4..]
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Where a chunked body ends (the offset just past its final blank line).
/// `None` while bytes are still missing.
fn chunked_end(mut rest: &[u8]) -> Option<usize> {
    let mut used = 0;
    loop {
        let eol = find(rest, b"\r\n")? + 2;
        let size = usize::from_str_radix(
            String::from_utf8_lossy(&rest[..eol - 2]).split(';').next()?.trim(),
            16,
        )
        .ok()?;
        rest = &rest[eol..];
        used += eol;
        if size == 0 {
            // Trailer fields, one per line, then a blank line (which is the
            // whole trailer section when there are none).
            loop {
                let eol = find(rest, b"\r\n")? + 2;
                rest = &rest[eol..];
                used += eol;
                if eol == 2 {
                    return Some(used);
                }
            }
        }
        if rest.len() < size + 2 {
            return None;
        }
        rest = &rest[size + 2..];
        used += size + 2;
    }
}

struct Listener {
    port: u16,
    seen: Arc<Mutex<Vec<Captured>>>,
}

impl Listener {
    async fn start() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else {
                    return;
                };
                let seen = seen2.clone();
                tokio::spawn(async move {
                    let mut buf: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 8192];
                    // Read the head, then Content-Length more bytes (or, for
                    // a chunked body, up to the blank line that ends it).
                    let (head_end, want, chunked) = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(p) = find(&buf, b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..p]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            let chunked = head.lines().any(|l| {
                                l.strip_prefix("transfer-encoding:")
                                    .is_some_and(|v| v.contains("chunked"))
                            });
                            break (p + 4, len, chunked);
                        }
                    };
                    while buf.len() < head_end + want
                        || (chunked && chunked_end(&buf[head_end..]).is_none())
                    {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    seen.lock().unwrap().push(Captured { raw: buf });
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Mixed: A\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        Listener { port, seen }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The captured request carrying `X-Case: <case>`.
    fn request_for(&self, case: &str) -> Captured {
        let all = self.seen.lock().unwrap().clone();
        let hits: Vec<Captured> = all
            .into_iter()
            .filter(|c| c.header_values("x-case").iter().any(|v| v == case))
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "expected exactly one request for case {case}, got {}",
            hits.len()
        );
        hits.into_iter().next().unwrap()
    }
}

// ---------------------------------------------------------------- helpers

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new(yaml: &str, files: &[(&str, &[u8])]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in files {
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        std::fs::write(dir.path().join("checks.yaml"), yaml).unwrap();
        Fixture { dir }
    }
    fn yaml(&self) -> PathBuf {
        self.dir.path().join("checks.yaml")
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn config(target: &str, yaml: &Path) -> ConformanceConfig {
    ConformanceConfig {
        target_url: target.to_string(),
        // No built-in categories: only the custom checks run.
        categories: Some(vec![]),
        export_requests: true,
        custom_checks_file: Some(yaml.to_path_buf()),
        ..Default::default()
    }
}

/// Run the checks with the native executor; every check expects 200.
async fn run_native(l: &Listener, fx: &Fixture) {
    let exec = NativeConformanceExecutor::new(config(&l.url(), &fx.yaml()))
        .unwrap()
        .with_custom_checks()
        .expect("custom checks load");
    let report = exec.execute().await.expect("execute");
    let failed: Vec<_> = report
        .failure_details()
        .iter()
        .map(|d| (d.check.clone(), d.response.body.clone()))
        .collect();
    assert!(failed.is_empty(), "checks failed: {failed:?}");
    assert!(!report.raw_check_results().is_empty(), "no custom checks ran");
}

fn k6_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MOCKFORGE_TEST_K6") {
        return Some(PathBuf::from(p));
    }
    which::which("k6").ok()
}

/// Run the checks with real k6. Returns false when no k6 is available.
async fn run_k6(l: &Listener, fx: &Fixture) -> bool {
    run_k6_output(l, fx).await.is_some()
}

/// Like [`run_k6`], returning k6's stdout and stderr.
async fn run_k6_output(l: &Listener, fx: &Fixture) -> Option<String> {
    let Some(k6) = k6_binary() else {
        assert!(
            std::env::var("MOCKFORGE_REQUIRE_K6").is_err(),
            "MOCKFORGE_REQUIRE_K6 is set but no k6 binary was found"
        );
        eprintln!("NOTICE: k6 not found; skipping the k6 half of this test");
        return None;
    };
    let script = ConformanceGenerator::new(config(&l.url(), &fx.yaml()))
        .generate()
        .expect("k6 script generates");
    let script_path = fx.path().join("script.js");
    std::fs::write(&script_path, script).unwrap();
    let out = tokio::process::Command::new(k6)
        .args(["run", "--quiet", "--no-usage-report"])
        .arg(&script_path)
        .current_dir(fx.path())
        .output()
        .await
        .expect("k6 runs");
    assert!(
        out.status.success(),
        "k6 failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

const XML: &str = r#"<note id="1"><![CDATA[<script>x</script>]]></note>"#;

fn body_cases_yaml() -> String {
    let mut y = String::from("custom_checks:\n");
    // Non-JSON body, every method that can carry one.
    for m in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD", "GET"] {
        y.push_str(&format!(
            "  - name: 'custom:xml-{l}'\n    method: {m}\n    path: '/xml/{l}'\n    expected_status: 200\n    headers:\n      Content-Type: application/xml\n      X-Case: xml-{l}\n    body: '{XML}'\n",
            l = m.to_lowercase()
        ));
    }
    // Headers on a body-less DELETE/OPTIONS (k6 put them in the body slot).
    for m in ["DELETE", "OPTIONS"] {
        y.push_str(&format!(
            "  - name: 'custom:hdr-{l}'\n    method: {m}\n    path: '/hdr/{l}'\n    expected_status: 200\n    headers:\n      X-Case: hdr-{l}\n      X-Probe: kept\n",
            l = m.to_lowercase()
        ));
    }
    // CRLF inside an inline body (a JS template literal turns CR into LF).
    y.push_str("  - name: 'custom:crlf-inline'\n    method: POST\n    path: '/crlf'\n    expected_status: 200\n    headers:\n      Content-Type: text/plain\n      X-Case: crlf-inline\n    body: \"a\\r\\nb\\r\\n\"\n");
    // JSON body: must go out as written, not re-serialized.
    y.push_str("  - name: 'custom:json-as-written'\n    method: POST\n    path: '/json'\n    expected_status: 200\n    headers:\n      X-Case: json-as-written\n    body: '{\"z\":1,  \"a\":{ }}'\n");
    y
}

fn assert_extra_cases(l: &Listener) {
    for m in ["DELETE", "OPTIONS"] {
        let lower = m.to_lowercase();
        let r = l.request_for(&format!("hdr-{lower}"));
        assert_eq!(String::from_utf8_lossy(r.request_line()), format!("{m} /hdr/{lower} HTTP/1.1"));
        assert_eq!(r.header_values("x-probe"), vec!["kept"], "{m}: headers must be sent");
        assert!(r.body().is_empty(), "{m}: no body expected, got {:?}", r.body());
    }
    assert_eq!(l.request_for("crlf-inline").body(), b"a\r\nb\r\n");
}

fn assert_body_case(l: &Listener, m: &str) {
    let lower = m.to_lowercase();
    let r = l.request_for(&format!("xml-{lower}"));
    let line = String::from_utf8_lossy(r.request_line()).into_owned();
    assert_eq!(line, format!("{m} /xml/{lower} HTTP/1.1"));
    assert_eq!(r.header_values("content-type"), vec!["application/xml"], "{m}");
    assert_eq!(r.body(), XML.as_bytes(), "{m}: body bytes");
}

// ------------------------------------------------------------ native: bodies

#[tokio::test]
async fn native_sends_non_json_and_json_bodies_verbatim_on_every_method() {
    let l = Listener::start().await;
    let fx = Fixture::new(&body_cases_yaml(), &[]);
    run_native(&l, &fx).await;
    for m in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD", "GET"] {
        assert_body_case(&l, m);
    }
    let j = l.request_for("json-as-written");
    assert_eq!(j.body(), br#"{"z":1,  "a":{ }}"#);
    assert_eq!(j.header_values("content-type"), vec!["application/json"]);
    assert_extra_cases(&l);
}

// --------------------------------------------------------------- k6: bodies

#[tokio::test]
async fn k6_sends_bodies_and_headers_verbatim_on_every_method() {
    let l = Listener::start().await;
    let fx = Fixture::new(&body_cases_yaml(), &[]);
    if !run_k6(&l, &fx).await {
        return;
    }
    for m in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD", "GET"] {
        assert_body_case(&l, m);
    }
    let j = l.request_for("json-as-written");
    assert_eq!(j.body(), br#"{"z":1,  "a":{ }}"#);
    assert_extra_cases(&l);
}

// ------------------------------------------------------------------ body_file

/// CRLF line endings and bytes that are not UTF-8: only a byte-exact path
/// keeps these intact.
const MP_BYTES: &[u8] =
    b"--fp\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\nv\xff\xfe\x00\r\n--fp--\r\n";

fn body_file_yaml() -> &'static str {
    "custom_checks:\n  - name: 'custom:body-file'\n    method: POST\n    path: '/file'\n    expected_status: 200\n    headers:\n      Content-Type: 'foo/test.abc.xyz; boundary=fp'\n      X-Case: body-file\n    body_file: payload.bin\n"
}

fn assert_body_file(l: &Listener) {
    let r = l.request_for("body-file");
    assert_eq!(r.body(), MP_BYTES, "body_file bytes");
    assert_eq!(r.header_values("content-type"), vec!["foo/test.abc.xyz; boundary=fp"]);
    assert_eq!(r.header_values("content-length"), vec![MP_BYTES.len().to_string()]);
}

#[tokio::test]
async fn native_body_file_sends_exact_bytes_relative_to_the_yaml() {
    let l = Listener::start().await;
    let fx = Fixture::new(body_file_yaml(), &[("payload.bin", MP_BYTES)]);
    // Run from an unrelated cwd: the path must resolve against the YAML.
    run_native(&l, &fx).await;
    assert_body_file(&l);
}

#[tokio::test]
async fn k6_body_file_sends_exact_bytes_relative_to_the_yaml() {
    let l = Listener::start().await;
    let fx = Fixture::new(body_file_yaml(), &[("payload.bin", MP_BYTES)]);
    if !run_k6(&l, &fx).await {
        return;
    }
    assert_body_file(&l);
}

#[test]
fn body_file_missing_fails_at_load_with_a_clear_error() {
    let fx = Fixture::new(body_file_yaml(), &[]);
    let err = CustomConformanceConfig::from_file(&fx.yaml()).unwrap_err().to_string();
    assert!(err.contains("body_file") && err.contains("payload.bin"), "{err}");
}

#[test]
fn body_and_body_file_together_fail_at_load() {
    let y = "custom_checks:\n  - name: 'custom:x'\n    method: POST\n    path: '/'\n    expected_status: 200\n    body: 'a'\n    body_file: payload.bin\n";
    let fx = Fixture::new(y, &[("payload.bin", b"x")]);
    let err = CustomConformanceConfig::from_file(&fx.yaml()).unwrap_err().to_string();
    assert!(err.contains("mutually exclusive"), "{err}");
}

// --------------------------------------------------------- ordered headers

fn ordered_headers_yaml() -> &'static str {
    "custom_checks:\n  - name: 'custom:ordered'\n    method: POST\n    path: '/ordered'\n    expected_status: 200\n    headers:\n      - ['X-Case', 'ordered']\n      - ['Content-Type', 'application/json']\n      - ['X-Dup', 'one']\n      - ['content-type', 'application/xml']\n      - ['x-dup', 'two']\n      - ['X-Last', 'z']\n    body: '<a/>'\n"
}

#[tokio::test]
async fn native_sends_headers_in_order_with_repeats_and_case_preserved() {
    let l = Listener::start().await;
    let fx = Fixture::new(ordered_headers_yaml(), &[]);
    run_native(&l, &fx).await;
    let r = l.request_for("ordered");
    let lines: Vec<String> = r
        .header_lines()
        .iter()
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect();
    // Exactly what was written, in that order; Host and Content-Length are
    // added after, nothing else.
    assert_eq!(
        lines,
        vec![
            "X-Case: ordered",
            "Content-Type: application/json",
            "X-Dup: one",
            "content-type: application/xml",
            "x-dup: two",
            "X-Last: z",
            &format!("Host: 127.0.0.1:{}", l.port),
            "Content-Length: 4",
        ]
    );
    assert_eq!(r.body(), b"<a/>");
}

#[test]
fn k6_refuses_repeated_headers_at_load_time() {
    let fx = Fixture::new(ordered_headers_yaml(), &[]);
    let cfg = CustomConformanceConfig::from_file(&fx.yaml()).unwrap();
    let err = cfg.validate_for_k6().unwrap_err().to_string();
    assert!(err.contains("more than once") && err.contains("k6"), "{err}");
    // And through the generator the CLI uses.
    let err = ConformanceGenerator::new(config("http://127.0.0.1:1", &fx.yaml()))
        .generate()
        .unwrap_err()
        .to_string();
    assert!(err.contains("more than once"), "{err}");
}

#[tokio::test]
async fn k6_accepts_a_header_list_without_repeats() {
    let l = Listener::start().await;
    let y = "custom_checks:\n  - name: 'custom:list'\n    method: GET\n    path: '/list'\n    expected_status: 200\n    headers:\n      - ['X-Case', 'list']\n      - ['X-A', '1']\n";
    let fx = Fixture::new(y, &[]);
    if !run_k6(&l, &fx).await {
        return;
    }
    let r = l.request_for("list");
    assert_eq!(r.header_values("x-a"), vec!["1"]);
}

// ----------------------------------------------------------- raw request target

fn raw_path_yaml() -> &'static str {
    "custom_checks:\n  - name: 'custom:raw-latin1'\n    method: GET\n    path: '/enc'\n    raw_path: '/enc?city=Montr\\xE9al&sep=\\xC0\\xAF&q={\"a\":1}'\n    expected_status: 200\n    headers:\n      X-Case: raw-latin1\n"
}

#[tokio::test]
async fn native_sends_raw_non_utf8_bytes_in_the_request_target() {
    let l = Listener::start().await;
    let fx = Fixture::new(raw_path_yaml(), &[]);
    run_native(&l, &fx).await;
    let r = l.request_for("raw-latin1");
    assert_eq!(
        r.request_line(),
        b"GET /enc?city=Montr\xE9al&sep=\xC0\xAF&q={\"a\":1} HTTP/1.1".as_slice()
    );
}

#[test]
fn k6_refuses_raw_non_ascii_request_target_at_load_time() {
    let fx = Fixture::new(raw_path_yaml(), &[]);
    let cfg = CustomConformanceConfig::from_file(&fx.yaml()).unwrap();
    let err = cfg.validate_for_k6().unwrap_err().to_string();
    assert!(err.contains("raw_path") && err.contains("0xE9"), "{err}");
    let err = ConformanceGenerator::new(config("http://127.0.0.1:1", &fx.yaml()))
        .generate()
        .unwrap_err()
        .to_string();
    assert!(err.contains("raw_path"), "{err}");
}

#[test]
fn bad_raw_path_escape_fails_at_load() {
    let y = "custom_checks:\n  - name: 'custom:x'\n    method: GET\n    path: '/'\n    raw_path: '/a\\xZZ'\n    expected_status: 200\n";
    let fx = Fixture::new(y, &[]);
    let err = CustomConformanceConfig::from_file(&fx.yaml()).unwrap_err().to_string();
    assert!(err.contains("raw_path") && err.contains("hex"), "{err}");
}

// ------------------------------------------------- literal space in the URL

fn space_yaml() -> &'static str {
    "custom_checks:\n  - name: 'custom:space'\n    method: GET\n    path: '/sp?parameter={\"type1\":\"select\", \"type2\":\"alert()\"}'\n    expected_status: 200\n    headers:\n      X-Case: space\n"
}

#[tokio::test]
async fn native_and_k6_send_the_same_target_for_a_literal_space() {
    let want: &[u8] =
        b"GET /sp?parameter={%22type1%22:%22select%22,%20%22type2%22:%22alert()%22} HTTP/1.1";
    let l = Listener::start().await;
    let fx = Fixture::new(space_yaml(), &[]);
    run_native(&l, &fx).await;
    assert_eq!(l.request_for("space").request_line(), want);

    let l2 = Listener::start().await;
    if !run_k6(&l2, &fx).await {
        return;
    }
    assert_eq!(l2.request_for("space").request_line(), want);
}

// ---------------------------------------------------------- uploads honour method

fn upload_yaml(file: &Path) -> String {
    format!(
        "custom_checks:\n  - name: 'custom:upload-put'\n    method: PUT\n    path: '/up'\n    expected_status: 200\n    headers:\n      X-Case: upload-put\n    upload:\n      path: '{}'\n      content_type: text/plain\n      field_name: f\n",
        file.display()
    )
}

#[tokio::test]
async fn native_and_k6_upload_with_the_declared_method() {
    let l = Listener::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, b"hello upload").unwrap();
    let fx = Fixture::new(&upload_yaml(&file), &[]);
    run_native(&l, &fx).await;
    let r = l.request_for("upload-put");
    assert!(r.request_line().starts_with(b"PUT /up "), "native");
    assert!(find(r.body(), b"hello upload").is_some());

    let l2 = Listener::start().await;
    if !run_k6(&l2, &fx).await {
        return;
    }
    let r = l2.request_for("upload-put");
    assert!(
        r.request_line().starts_with(b"PUT /up "),
        "k6 request line: {}",
        String::from_utf8_lossy(r.request_line())
    );
    assert!(find(r.body(), b"hello upload").is_some());
}

// ------------------------------------------------------- verbatim traffic mode

fn verbatim_template(
    method: &str,
    path: &str,
    ct: &str,
    case: &str,
    body: &str,
) -> mockforge_bench::request_gen::RequestTemplate {
    use std::collections::HashMap;
    mockforge_bench::request_gen::RequestTemplate {
        operation: mockforge_bench::spec_parser::ApiOperation {
            method: method.to_string(),
            path: path.to_string(),
            operation: Default::default(),
            operation_id: Some(case.to_string()),
        },
        path_params: HashMap::new(),
        query_params: HashMap::new(),
        headers: HashMap::from([
            ("Content-Type".to_string(), ct.to_string()),
            ("X-Case".to_string(), case.to_string()),
        ]),
        // What `traffic_cases_to_templates` produces for a non-JSON body.
        body: Some(serde_json::Value::String(body.to_string())),
    }
}

#[tokio::test]
async fn k6_verbatim_mode_sends_string_bodies_unquoted_and_head_with_a_body() {
    use mockforge_bench::k6_gen::{K6Config, K6ScriptGenerator};
    use std::collections::HashMap;
    let Some(k6) = k6_binary() else {
        assert!(std::env::var("MOCKFORGE_REQUIRE_K6").is_err(), "k6 required but missing");
        eprintln!("NOTICE: k6 not found; skipping");
        return;
    };
    let l = Listener::start().await;
    let templates = vec![
        verbatim_template("post", "/api/notes", "application/xml", "v-post", XML),
        verbatim_template("head", "/api/head", "application/xml", "v-head", XML),
        verbatim_template("delete", "/api/del", "application/xml", "v-del", XML),
        verbatim_template("get", "/api/get", "application/xml", "v-get", XML),
    ];
    let cfg = K6Config {
        target_url: l.url(),
        base_path: None,
        scenario: mockforge_bench::LoadScenario::Constant,
        duration_secs: 5,
        max_vus: 1,
        threshold_percentile: "p(95)".to_string(),
        threshold_ms: 500,
        max_error_rate: 1.0,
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
    let script = K6ScriptGenerator::new(cfg, templates)
        .with_raw_string_bodies(true)
        .generate()
        .expect("script generates");
    let dir = tempfile::tempdir().unwrap();
    let sp = dir.path().join("verbatim.js");
    std::fs::write(&sp, script).unwrap();
    let out = tokio::process::Command::new(k6)
        .args(["run", "--quiet", "--no-usage-report", "-u", "1", "-i", "1"])
        .arg(&sp)
        .current_dir(dir.path())
        .output()
        .await
        .expect("k6 runs");
    assert!(
        out.status.success(),
        "k6 failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for (case, method, path) in [
        ("v-post", "POST", "/api/notes"),
        ("v-head", "HEAD", "/api/head"),
        ("v-del", "DELETE", "/api/del"),
        ("v-get", "GET", "/api/get"),
    ] {
        let r = l.request_for(case);
        assert_eq!(
            String::from_utf8_lossy(r.request_line()),
            format!("{method} {path} HTTP/1.1"),
            "{case}"
        );
        assert_eq!(
            String::from_utf8_lossy(r.body()),
            XML,
            "{case}: body must be sent as written, not as a JSON string literal"
        );
        assert_eq!(r.header_values("content-type"), vec!["application/xml"], "{case}");
    }
}

// ------------------------------------------------------- chunked request bodies (#79)

const CHUNKED_BODY: &str = "{\"note\":\"select a seat from the map\"}";

/// One POST with the JSON body above, `Content-Type: application/json` and
/// the given `chunked:` block (already indented by four spaces) appended.
fn chunked_yaml(chunked: &str) -> String {
    format!(
        "custom_checks:\n  - name: 'custom:chk'\n    method: POST\n    path: '/chunked'\n    expected_status: 200\n    headers:\n      Content-Type: application/json\n      X-Case: chk\n    body: '{CHUNKED_BODY}'\n{chunked}"
    )
}

#[tokio::test]
async fn native_sends_chunked_bodies_in_the_written_framing() {
    // 5-byte chunks, a chunk extension and one trailer field.
    let y = chunked_yaml("    chunked:\n      size: 5\n      extension: note=1\n      trailers:\n        X-Sum: '7'\n");
    let l = Listener::start().await;
    let fx = Fixture::new(&y, &[]);
    run_native(&l, &fx).await;
    let r = l.request_for("chk");
    assert_eq!(r.header_values("transfer-encoding"), vec!["chunked"]);
    assert!(
        r.header_values("content-length").is_empty(),
        "a chunked request must not carry Content-Length"
    );
    assert_eq!(r.header_values("trailer"), vec!["X-Sum"]);
    let mut want = String::new();
    for piece in CHUNKED_BODY.as_bytes().chunks(5) {
        want.push_str(&format!(
            "{:x};note=1\r\n{}\r\n",
            piece.len(),
            String::from_utf8_lossy(piece)
        ));
    }
    want.push_str("0;note=1\r\nX-Sum: 7\r\n\r\n");
    assert_eq!(String::from_utf8_lossy(r.body()), want);
}

#[tokio::test]
async fn paced_chunked_body_file_arrives_one_chunk_at_a_time() {
    let y = "custom_checks:\n  - name: 'custom:chk'\n    method: PUT\n    path: '/chunked'\n    expected_status: 200\n    headers:\n      X-Case: chk\n    body_file: b.bin\n    chunked:\n      size: 4\n      delay_ms: 80\n";
    let l = Listener::start().await;
    let fx = Fixture::new(y, &[("b.bin", b"abcdefghij")]);
    let started = std::time::Instant::now();
    run_native(&l, &fx).await;
    // Three chunks, so two pauses of 80 ms between them.
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(160),
        "the chunks were not paced: {:?}",
        started.elapsed()
    );
    assert_eq!(
        String::from_utf8_lossy(l.request_for("chk").body()),
        "4\r\nabcd\r\n4\r\nefgh\r\n2\r\nij\r\n0\r\n\r\n"
    );
}

#[tokio::test]
async fn k6_refuses_chunked_bodies_at_load_time() {
    let fx = Fixture::new(&chunked_yaml("    chunked:\n      size: 5\n"), &[]);
    let cfg = CustomConformanceConfig::from_file(&fx.yaml()).unwrap();
    let err = cfg.validate_for_k6().unwrap_err().to_string();
    assert!(err.contains("`chunked`") && err.contains("k6 executor"), "{err}");
    let err = ConformanceGenerator::new(config("http://127.0.0.1:1", &fx.yaml()))
        .generate()
        .unwrap_err()
        .to_string();
    assert!(err.contains("`chunked`"), "{err}");
}

#[test]
fn chunked_checks_with_a_smuggling_shape_or_bad_fields_fail_at_load() {
    let base = |headers: &str, chunked: &str| {
        format!(
            "custom_checks:\n  - name: 'custom:x'\n    method: POST\n    path: '/'\n    expected_status: 200\n{headers}    body: 'abc'\n{chunked}"
        )
    };
    let hdr = |h: &str| format!("    headers:\n      X-Case: x\n{h}");
    let cases = [
        // No body to send.
        (
            "custom_checks:\n  - name: 'custom:x'\n    method: POST\n    path: '/'\n    expected_status: 200\n    headers:\n      X-Case: x\n    chunked: {}\n".to_string(),
            "needs a `body` or `body_file`",
        ),
        // Content-Length and Transfer-Encoding together.
        (
            base(
                &hdr("      Content-Length: 3\n"),
                "    chunked:\n      size: 1\n",
            ),
            "request-smuggling shape",
        ),
        (
            base(
                &hdr("      Transfer-Encoding: gzip\n"),
                "    chunked:\n      size: 1\n",
            ),
            "set it to `chunked`",
        ),
        (base(&hdr(""), "    chunked:\n      size: 0\n"), "at least 1"),
        (
            base(&hdr(""), "    chunked:\n      extension: 'a;b'\n"),
            "`extension` must be one chunk extension",
        ),
        (
            base(
                &hdr(""),
                "    chunked:\n      trailers:\n        content-length: '3'\n",
            ),
            "framing or routing field",
        ),
        (
            base(
                &hdr(""),
                "    chunked:\n      trailers:\n        - ['X-A', '1']\n        - ['Host', 'h']\n",
            ),
            "framing or routing field",
        ),
        (
            "custom_checks:\n  - name: 'custom:x'\n    method: POST\n    path: '/'\n    expected_status: 200\n    headers:\n      X-Case: x\n    uploads:\n      - path: p.txt\n    chunked:\n      size: 1\n".to_string(),
            "cannot be combined with `upload`",
        ),
    ];
    for (y, want) in cases {
        let fx = Fixture::new(&y, &[("p.txt", b"x")]);
        let err = CustomConformanceConfig::from_file(&fx.yaml())
            .err()
            .unwrap_or_else(|| panic!("want {want:?}, but the check loaded:\n{y}"))
            .to_string();
        assert!(err.contains(want), "want {want:?} in: {err}\n{y}");
    }
}

#[test]
fn chunked_pacing_that_cannot_finish_in_the_timeout_fails_at_load() {
    let y = "custom_checks:\n  - name: 'custom:x'\n    method: POST\n    path: '/'\n    expected_status: 200\n    headers:\n      X-Case: x\n    body: '0123456789'\n    chunked:\n      size: 1\n      delay_ms: 3000\n";
    let fx = Fixture::new(y, &[]);
    let err = NativeConformanceExecutor::new(config("http://127.0.0.1:1", &fx.yaml()))
        .unwrap()
        .with_custom_checks()
        .err()
        .expect("pacing beyond the request timeout must fail at load")
        .to_string();
    assert!(err.contains("30 s request timeout"), "{err}");
}

// ------------------------------------------------------- the shipped example pack

/// Every file in examples/waf-false-positives/checks loads and sends one
/// request per check through the native executor, and the k6 executor sends
/// the same count for every file it can take (no uploads, no raw bytes, no
/// repeated headers). Guards the pack against drifting from the YAML format.
#[tokio::test]
async fn the_waf_false_positive_pack_loads_and_sends_on_both_executors() {
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/waf-false-positives/checks");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .collect();
    files.sort();
    assert!(files.len() >= 27, "pack files missing: {files:?}");
    let k6_available = k6_binary().is_some();
    let mut k6_files = 0;
    for f in &files {
        let cfg = CustomConformanceConfig::from_file(f).unwrap_or_else(|e| panic!("{f:?}: {e}"));
        // The response-side files need the pack's own origin (tools/origin.py)
        // behind the target; tools/crs_verify.py runs them against it. Here
        // they only have to load.
        if cfg.custom_checks.iter().any(|c| !c.expected_headers.is_empty()) {
            continue;
        }
        let n = cfg.custom_checks.len() * cfg.chain_iterations as usize;
        let l = Listener::start().await;
        let exec = NativeConformanceExecutor::new(config(&l.url(), f))
            .unwrap()
            .with_custom_checks()
            .unwrap_or_else(|e| panic!("{f:?}: {e}"));
        let report = exec.execute().await.unwrap();
        assert!(report.failure_details().is_empty(), "{f:?}: {:?}", report.failure_details());
        assert_eq!(l.seen.lock().unwrap().len(), n, "{f:?}: native request count");
        // #79: a multipart part with a filename is a file upload, and WAFs
        // running OWASP CRS do not inspect file contents. File parts belong
        // to the one file that exists to probe that; every other multipart
        // payload in the pack is a field.
        let file_parts_ok = f.file_name().is_some_and(|n| n.to_string_lossy().starts_with("27-"));
        for c in l.seen.lock().unwrap().iter() {
            let head = c.raw[..c.head_end()].to_ascii_lowercase();
            if find(&head, b"content-type: multipart/").is_none() {
                continue;
            }
            if file_parts_ok {
                continue;
            }
            let body = &c.raw[c.head_end()..];
            assert!(
                find(body, b"filename=").is_none(),
                "{f:?}: a request sends a multipart file part, which CRS does not inspect: {}",
                String::from_utf8_lossy(c.request_line())
            );
        }

        let has_uploads =
            cfg.custom_checks.iter().any(|c| c.upload.is_some() || !c.uploads.is_empty());
        if !k6_available || has_uploads || cfg.validate_for_k6().is_err() {
            continue;
        }
        k6_files += 1;
        let l2 = Listener::start().await;
        let fx = Fixture {
            dir: tempfile::tempdir().unwrap(),
        };
        let script = ConformanceGenerator::new(config(&l2.url(), f)).generate().unwrap();
        let sp = fx.path().join("s.js");
        std::fs::write(&sp, script).unwrap();
        let out = tokio::process::Command::new(k6_binary().unwrap())
            .args(["run", "--quiet", "--no-usage-report"])
            .arg(&sp)
            .current_dir(fx.path())
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{f:?}: k6: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(l2.seen.lock().unwrap().len(), n, "{f:?}: k6 request count");
    }
    if k6_available {
        assert!(
            k6_files >= 8,
            "expected the k6 executor to take most pack files, took {k6_files}"
        );
    }
}

// ------------------------------------------------ script injection and response headers

// The payloads print "BREAKOUT" only when executed: the source text spells it
// 'BREAK'+'OUT', so a k6 summary that echoes a check name never contains it.
const INJECTION_BODY: &str = "${x`); console.log('BREAK'+'OUT'); //}";

fn injection_yaml() -> String {
    format!(
        r#"custom_checks:
  - name: "custom:inj\nconsole.log('BREAK'+'OUT2');//"
    method: POST
    path: '/inj/${{a${{console.log(''BREAK''+''OUT1'')}}'
    expected_status: 200
    expected_headers: {{"X'); console.log('BREAK'+'OUT3'); //": '.*'}}
    headers:
      X-Case: inj
    body: {body:?}
  - name: "custom:inj-raw"
    method: GET
    path: /inj-raw
    raw_path: '/inj-raw/b${{a${{console.log(''BREAK''+''OUT7'')}}'
    expected_status: 200
    headers:
      X-Case: inj-raw
"#,
        body = INJECTION_BODY
    )
}

#[tokio::test]
async fn a_hostile_yaml_cannot_run_code_in_the_generated_k6_script() {
    let l = Listener::start().await;
    let fx = Fixture::new(&injection_yaml(), &[]);
    let script = ConformanceGenerator::new(config(&l.url(), &fx.yaml()))
        .generate()
        .expect("script generates");
    // Pure check, no k6 needed: no injected statement starts a line.
    assert!(
        !script.lines().any(|x| x.trim_start().starts_with("console.log('BREAK'+'OUT")),
        "an injected statement reached the script"
    );
    let Some(out) = run_k6_output(&l, &fx).await else {
        return;
    };
    for marker in [
        "BREAKOUT",
        "BREAKOUT1",
        "BREAKOUT2",
        "BREAKOUT3",
        "BREAKOUT7",
    ] {
        assert!(!out.contains(marker), "{marker} ran in k6:\n{out}");
    }
    // The body went out as the literal text it was written as.
    assert_eq!(l.request_for("inj").body(), INJECTION_BODY.as_bytes());
}

#[tokio::test]
async fn expected_headers_match_case_insensitively_on_the_raw_client() {
    let l = Listener::start().await;
    // A header list sends through the raw client. The server answers
    // `Content-Type: text/plain` and `X-Mixed: A`.
    let y = "custom_checks:\n  - name: 'custom:hdrs'\n    method: GET\n    path: '/h'\n    expected_status: 200\n    expected_headers:\n      content-type: 'text/plain'\n      'X-MIXED': '^A$'\n    headers:\n      - ['X-Case', 'hdrs']\n";
    let fx = Fixture::new(y, &[]);
    run_native(&l, &fx).await;
}

// ------------------------------------------- native and k6 agree on a hard target

fn target_yaml(path: &str) -> String {
    format!(
        "custom_checks:\n  - name: 'custom:tgt'\n    method: GET\n    path: \"{}\"\n    expected_status: 200\n    headers:\n      X-Case: tgt\n",
        path.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

#[tokio::test]
async fn native_and_k6_send_the_same_bytes_for_braces_pipes_backticks_and_quotes() {
    // `|` in the path part: the native URL parser leaves it, Go would send
    // %7C, so k6 refuses instead of differing.
    let hard = "/p/{a}|b`c'd?q={x}|'y'`z";
    let fx = Fixture::new(&target_yaml(hard), &[]);
    let l = Listener::start().await;
    run_native(&l, &fx).await;
    assert_eq!(
        l.request_for("tgt").request_line(),
        b"GET /p/%7Ba%7D|b%60c'd?q={x}|%27y%27`z HTTP/1.1".as_slice()
    );
    let cfg = CustomConformanceConfig::from_file(&fx.yaml()).unwrap();
    let err = cfg.validate_for_k6().unwrap_err().to_string();
    assert!(err.contains("'|'") && err.contains("k6 would re-encode"), "{err}");

    // With the pipe percent-encoded both executors send identical bytes.
    let ok = "/p/{a}%7Cb`c'd?q={x}|'y'`z";
    let want: &[u8] = b"GET /p/%7Ba%7D%7Cb%60c'd?q={x}|%27y%27`z HTTP/1.1";
    let fx = Fixture::new(&target_yaml(ok), &[]);
    let l = Listener::start().await;
    run_native(&l, &fx).await;
    assert_eq!(l.request_for("tgt").request_line(), want, "native");
    let l2 = Listener::start().await;
    if !run_k6(&l2, &fx).await {
        return;
    }
    assert_eq!(l2.request_for("tgt").request_line(), want, "k6");
}

#[tokio::test]
async fn native_and_k6_send_an_allowed_printable_raw_path_as_written() {
    let raw = "/rp/a-._~%41!$&'()*+,;=:@[]/b?x={a}|b\"c^d`e<f>g";
    let y = format!(
        "custom_checks:\n  - name: 'custom:rp'\n    method: GET\n    path: /rp\n    raw_path: \"{}\"\n    expected_status: 200\n    headers:\n      X-Case: rp\n",
        raw.replace('"', "\\\"")
    );
    let fx = Fixture::new(&y, &[]);
    let want = format!("GET {raw} HTTP/1.1");
    let l = Listener::start().await;
    run_native(&l, &fx).await;
    assert_eq!(l.request_for("rp").request_line(), want.as_bytes(), "native");
    let l2 = Listener::start().await;
    if !run_k6(&l2, &fx).await {
        return;
    }
    assert_eq!(l2.request_for("rp").request_line(), want.as_bytes(), "k6");
}
