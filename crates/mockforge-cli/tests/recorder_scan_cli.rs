//! `mockforge recorder scan` and `recorder convert` on a recording database: what
//! they say, what they write, and what they never print.

use std::process::Command;

use mockforge_recorder::{
    models::Protocol, RecordedRequest, RecordedResponse, RecorderDatabase, ScrubConfig,
};
use serde_json::{json, Value};

/// A recording of the clinic's API of the scan module's tests: one exchange
/// holding one of everything a scan can find, and two more with a parameter
/// each.
async fn clinic(path: &std::path::Path) {
    let patient = json!({
        "patient": {
            "name": "Ada Lovelace",
            "date_of_birth": "1985-04-12",
            "ssn": "545-12-3456",
            "mrn": "MRN-77120",
            "email": "ada@example.com"
        },
        "insurance": { "policy_number": "PLC-9", "iban": "GB29NWBK60161331926819" },
        "card": "4111 1111 1111 1111"
    });
    // (method, path, headers, body, query, answer)
    let exchanges: [(&str, &str, Value, String, Option<&str>, &str); 3] = [
        (
            "POST",
            "/patients",
            json!({ "Authorization": "Bearer sk_live_4f2a9c81e7b3d6a04f2a9c81" }),
            patient.to_string(),
            None,
            "{\"id\":7,\"client_ip\":\"203.0.113.7\"}",
        ),
        (
            "GET",
            "/search",
            json!({}),
            String::new(),
            Some("q=ada@example.com&password=hunter2"),
            "{}",
        ),
        (
            "POST",
            "/login",
            json!({}),
            "grant_type=client_credentials&client_secret=s3cr3t&password=hunter2".to_string(),
            None,
            "{}",
        ),
    ];
    let db = RecorderDatabase::new(path).await.unwrap();
    for (index, (method, path, headers, body, query, answer)) in exchanges.into_iter().enumerate() {
        let id = (index + 1).to_string();
        db.insert_request(&RecordedRequest {
            id: id.clone(),
            protocol: Protocol::Http,
            timestamp: chrono::Utc::now(),
            method: method.to_string(),
            path: path.to_string(),
            query_params: query.map(str::to_string),
            headers: headers.to_string(),
            body: Some(body),
            body_encoding: "utf8".to_string(),
            client_ip: None,
            trace_id: None,
            span_id: None,
            duration_ms: None,
            status_code: None,
            tags: None,
        })
        .await
        .unwrap();
        db.insert_response(&RecordedResponse {
            request_id: id,
            status_code: 200,
            headers: "{}".to_string(),
            body: Some(answer.to_string()),
            body_encoding: "utf8".to_string(),
            size_bytes: 0,
            timestamp: chrono::Utc::now(),
        })
        .await
        .unwrap();
    }
    db.close().await;
}

/// The binary run with `recorder scan` and `args`, and what came of it.
fn scan(args: &[&std::ffi::OsStr]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_mockforge"))
        .args(["recorder", "scan"])
        .args(args)
        .output()
        .expect("the binary runs");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// What no report may hold: the values as they are.
const VALUES: [&str; 11] = [
    "ada@example.com",
    "545-12-3456",
    "GB29NWBK",
    "4111",
    "203.0.113",
    "sk_live",
    "1985-04-12",
    "MRN-77120",
    "PLC-9",
    "hunter2",
    "s3cr3t",
];

#[tokio::test]
async fn a_recording_is_scanned_its_report_shows_nothing_as_it_is_and_its_rules_are_written() {
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("recordings.db");
    clinic(&db_path).await;
    let database = db_path.as_os_str();

    // The report as one document, and nothing else on the standard output.
    let (code, stdout, stderr) = scan(&[
        "--input".as_ref(),
        database,
        "--format".as_ref(),
        "json".as_ref(),
    ]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}\n{stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["kind"], "mockforge-recording-scan");
    assert_eq!(report["exchanges"], 3);
    let classes: Vec<&str> = report["by_shape"]
        .as_array()
        .unwrap()
        .iter()
        .map(|found| found["class"].as_str().unwrap())
        .collect();
    assert_eq!(
        classes,
        vec![
            "email",
            "credit-card",
            "ssn",
            "iban",
            "ip-address",
            "api-key"
        ]
    );
    assert_eq!(report["absent"], json!(["phone"]));
    let fields: Vec<&str> = report["by_name"]
        .as_array()
        .unwrap()
        .iter()
        .map(|found| found["field"].as_str().unwrap())
        .collect();
    assert_eq!(
        fields,
        vec![
            "password",
            "insurance.iban",
            "insurance.policy_number",
            "patient.date_of_birth",
            "patient.mrn",
            "patient.ssn",
            "client_secret",
            "Authorization"
        ]
    );
    let types: Vec<&str> = report["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| rule["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "email",
            "creditcard",
            "regex",
            "regex",
            "ipaddress",
            "key",
            "regex",
            "field",
            "field",
            "field",
            "field",
            "field",
            // The client secret's: a parameter, by its name before an `=`.
            "regex",
            "header"
        ]
    );
    for value in VALUES {
        assert!(!stdout.contains(value), "{value}: {stdout}");
    }

    // The same rules, written to a file as the recorder reads them.
    let rules_path = directory.path().join("scrub.json");
    let rules = rules_path.as_os_str();
    let (code, stdout, stderr) = scan(&["--input".as_ref(), database, "--output".as_ref(), rules]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}\n{stderr}");
    let written: Value = serde_json::from_slice(&std::fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(written["rules"], report["rules"]);
    let read: ScrubConfig = serde_json::from_value(written).unwrap();
    assert_eq!(read.rules.len(), 14);
}

#[tokio::test]
async fn the_text_report_names_the_classes_and_the_strict_flag_fails_on_a_finding() {
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("recordings.db");
    clinic(&db_path).await;
    let database = db_path.as_os_str();

    let (code, stdout, stderr) = scan(&["--input".as_ref(), database]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}\n{stderr}");
    assert!(stdout.contains(" · 3 exchange(s) read\n"), "{stdout}");
    assert!(stdout.contains("6 class(es) found by shape:\n"), "{stdout}");
    assert!(stdout.contains("e.g. a***@***.com\n"), "{stdout}");
    assert!(stdout.contains("Not found by shape: phone.\n"), "{stdout}");
    assert!(stdout.contains("8 field(s) found by name:\n"), "{stdout}");
    assert!(
        stdout.contains("14 rule(s) remove all of it: --output FILE writes them"),
        "{stdout}"
    );
    assert!(stdout.ends_with("Read a sample yourself.\n"), "{stdout}");
    for value in VALUES {
        assert!(!stdout.contains(value), "{value}: {stdout}");
    }

    // With --strict a finding is a failure, after the report.
    let (code, stdout, _) = scan(&["--input".as_ref(), database, "--strict".as_ref()]);
    assert_eq!(code, Some(1), "{stdout}");
    assert!(stdout.contains("6 class(es) found by shape"), "{stdout}");

    // A database that is not there is named, and nothing is scanned.
    let nowhere = directory.path().join("nowhere.db");
    let (code, stdout, stderr) = scan(&["--input".as_ref(), nowhere.as_os_str()]);
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
    assert!(stderr.contains("Recording database not found: "), "{stderr}");

    // A format that is not one is refused before anything is read.
    let (code, stdout, stderr) = scan(&[
        "--input".as_ref(),
        database,
        "--format".as_ref(),
        "yaml".as_ref(),
    ]);
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
    assert!(stderr.contains("Invalid format: yaml. Must be one of: text, json"), "{stderr}");
}

/// The binary run with `recorder convert` and `args`, and what came of it.
fn convert(args: &[&std::ffi::OsStr]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_mockforge"))
        .args(["recorder", "convert"])
        .args(args)
        .output()
        .expect("the binary runs");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[tokio::test]
async fn a_conversion_starts_no_service_so_its_output_holds_only_its_own_lines() {
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("recordings.db");
    clinic(&db_path).await;
    let stubs = directory.path().join("stubs");
    std::fs::create_dir(&stubs).unwrap();

    let (code, stdout, stderr) = convert(&[
        "--input".as_ref(),
        db_path.as_os_str(),
        "--output".as_ref(),
        stubs.as_os_str(),
    ]);

    // Before, the logging line of a starting server came first.
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(!stdout.contains("INFO"), "{stdout}");
    assert!(!stderr.contains("INFO"), "{stderr}");
    assert!(stdout.contains("Conversion complete!"), "{stdout}");
    assert!(stdout.contains("Output: "), "{stdout}");
}
