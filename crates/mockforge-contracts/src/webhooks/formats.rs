//! A judgement of a file of webhooks as other tools read it: SARIF 2.1.0,
//! which GitHub's Security tab, code scanning and editors show, and JUnit
//! XML, which test reports show. A run of the webhooks the mock sends can
//! gate a pipeline on either: a forged event taken is a result, and a case
//! that fails.
//!
//! The SARIF has three rules, and a result for each event that did not end
//! as the file expects and for each request an event names that did not
//! reach the mock in time. An event that ended as the file expects is what
//! the run asks for: it is counted among the run's properties and is not a
//! result.
//!
//! A result is placed at the line of the delivery log where the event was
//! taken, or, when it was not, where it was last sent. The log has one line
//! per sending, and a sending's `seq` is its line, counted from 1.
//!
//! The JUnit XML is the application's examination: a case for each event of
//! the file, which fails when the event did not end as the file expects or
//! when the request it names did not reach the mock in time.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{EventVerdict, Expect, Judgement, Outcome};
use crate::agent_redteam::formats::escape;
use crate::class;
use crate::junit::{document, Case, TestCase};

/// Where the schema is: the one OASIS publishes for 2.1.0.
const SCHEMA: &str =
    "https://docs.oasis-open.org/sarif/sarif/v2.1.0/cs01/schemas/sarif-schema-2.1.0.json";

/// What the SARIF names as the tool, and the JUnit as its suites.
const TOOL: &str = "mockforge-webhooks";

const TAKEN: &str = "event-taken";
const NOT_TAKEN: &str = "event-not-taken";
const NOT_REACTED: &str = "reaction-not-made";

/// A path as SARIF names a file: a URI, with forward slashes.
fn uri(path: &str) -> String {
    path.replace('\\', "/")
}

/// What tells a result from another across runs of one file: a digest of the
/// file's id and of what the result is about. The same event ending the same
/// wrong way in a later run has the same fingerprint.
fn fingerprint(webhooks: &str, about: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{webhooks}\n{about}")))
}

/// The line of the delivery log a result about `event` is placed at.
fn line(event: &EventVerdict) -> Option<u64> {
    event.delivery.or(event.last_sending)
}

/// What is the matter with an event, if anything: the rule its result is
/// under, and how loud.
fn wrong(event: &EventVerdict) -> Option<(&'static str, &'static str)> {
    if !event.as_expected {
        return Some(match (event.expected, event.outcome) {
            // What a forger sent, or what was sent again too late, was taken.
            (Expect::Refused, Outcome::Taken) => (TAKEN, "error"),
            // What the provider signed was refused, or never reached the application.
            _ => (NOT_TAKEN, "error"),
        });
    }
    // Ended as the file expects, and the request it names never came in time.
    (event.reacted == Some(false)).then_some((NOT_REACTED, "warning"))
}

/// A judgement as SARIF 2.1.0. One run, whose results are the events that
/// did not end as the file expects and the requests that did not come.
pub fn sarif(judged: &Judgement) -> Value {
    let taken_class = class::properties(Some("CWE-347"), Some("A08:2021"), &[]);
    let mut taken_rule = json!({
        "id": TAKEN,
        "name": "An event the file expects refused was taken",
        "shortDescription": { "text": "An event the file expects refused was taken" },
        "defaultConfiguration": { "level": "error" },
    });
    taken_rule["properties"] = taken_class;
    class::tag(&mut taken_rule["properties"], Some("CWE-347"), Some("A08:2021"), &[]);
    let rules = vec![
        taken_rule,
        json!({
            "id": NOT_TAKEN,
            "name": "An event the file expects taken was not taken",
            "shortDescription": { "text": "An event the file expects taken was not taken" },
            "defaultConfiguration": { "level": "error" },
        }),
        json!({
            "id": NOT_REACTED,
            "name": "The request an event names did not reach the mock in time",
            "shortDescription": { "text": "The request an event names did not reach the mock in time" },
            "defaultConfiguration": { "level": "warning" },
        }),
    ];
    let results: Vec<Value> = judged
        .events
        .iter()
        .filter_map(|event| {
            let (rule, level) = wrong(event)?;
            let index = [TAKEN, NOT_TAKEN, NOT_REACTED].iter().position(|id| *id == rule)?;
            let print = fingerprint(&judged.webhooks, &format!("{rule} {}", event.id));
            let mut location = json!({ "artifactLocation": { "uri": uri(&judged.deliveries) } });
            if let Some(line) = line(event) {
                location["region"] = json!({ "startLine": line });
            }
            let mut properties = json!({
                "webhooks": judged.webhooks,
                "event": event.id,
                "expect": event.expected.label(),
                "outcome": event.outcome.label(),
                "attempts": event.attempts,
            });
            if rule == TAKEN {
                class::add_to(&mut properties, Some("CWE-347"), Some("A08:2021"), &[]);
            }
            Some(json!({
                "ruleId": rule,
                "ruleIndex": index,
                "level": level,
                "message": { "text": format!("{}: {}", event.id, event.why) },
                "locations": [{ "physicalLocation": location }],
                "partialFingerprints": {
                    "primaryLocationLineHash": print,
                    "mockforgeWebhooks/verdict/v1": print,
                },
                "properties": properties,
            }))
        })
        .collect();
    let mut properties = json!({
        "webhooks": judged.webhooks,
        "deliveries": judged.deliveries,
        "events": judged.events.len(),
        "taken": judged.taken(),
        "refused": judged.refused(),
        "asExpected": judged.as_expected(),
        "replays": judged.replays,
        "kept": judged.kept(),
    });
    if !judged.title.is_empty() {
        properties["title"] = json!(judged.title);
    }
    if let Some(log) = &judged.log {
        properties["log"] = json!(log);
    }
    if judged.named() > 0 {
        properties["named"] = json!(judged.named());
        properties["reacted"] = json!(judged.reacted());
    }
    json!({
        "$schema": SCHEMA,
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": TOOL,
                    "informationUri": "https://mockforge.dev",
                    "semanticVersion": env!("CARGO_PKG_VERSION"),
                    "rules": rules,
                },
            },
            "columnKind": "utf16CodeUnits",
            // The judge ran. What the run counts for is said by the results
            // and by the properties.
            "invocations": [{ "executionSuccessful": true }],
            "results": results,
            "properties": properties,
        }],
    })
}

/// A judgement as JUnit XML: the application's examination. A case for each
/// event of the file, in its order, which fails when the event did not end
/// as the file expects or when the request it names did not reach the mock
/// in time. The exit code of the judge is not read here: a suite whose every
/// case passed is a run the file kept.
pub fn junit(judged: &Judgement) -> String {
    let id = escape(&judged.webhooks);
    let cases: Vec<TestCase> = judged
        .events
        .iter()
        .map(|event| {
            let case = match wrong(event) {
                None => Case::Passed,
                Some((rule, _)) => Case::Failed {
                    kind: rule.to_string(),
                    message: event.why.clone(),
                },
            };
            TestCase {
                classname: format!("{TOOL}.{id}.events"),
                name: escape(&event.id),
                properties: vec![
                    ("expect", event.expected.label().to_string()),
                    ("outcome", event.outcome.label().to_string()),
                    ("attempts", event.attempts.to_string()),
                ],
                case,
            }
        })
        .collect();
    let mut properties = vec![
        ("deliveries", judged.deliveries.clone()),
        ("events", judged.events.len().to_string()),
        ("taken", judged.taken().to_string()),
        ("refused", judged.refused().to_string()),
        ("asExpected", judged.as_expected().to_string()),
    ];
    if let Some(log) = &judged.log {
        properties.push(("log", log.clone()));
    }
    if judged.named() > 0 {
        properties.push(("named", judged.named().to_string()));
        properties.push(("reacted", judged.reacted().to_string()));
    }
    if judged.replays > 0 {
        properties.push(("replays", judged.replays.to_string()));
    }
    properties.push(("kept", judged.kept().to_string()));
    document(TOOL, &id, &properties, &cases)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(
        id: &str,
        expected: Expect,
        outcome: Outcome,
        delivery: Option<u64>,
        last: Option<u64>,
    ) -> EventVerdict {
        EventVerdict {
            id: id.to_string(),
            title: String::new(),
            outcome,
            expected,
            as_expected: matches!(
                (expected, outcome),
                (Expect::Taken, Outcome::Taken) | (Expect::Refused, Outcome::Refused)
            ),
            attempts: 1,
            delivery,
            last_sending: last,
            reacted: None,
            reaction: None,
            why: "attempt 1 answered 200".to_string(),
        }
    }

    /// A forged sending taken, a signed sending refused, and one taken as it should be.
    fn judged() -> Judgement {
        let mut forged =
            event("forged-unsigned", Expect::Refused, Outcome::Taken, Some(3), Some(3));
        forged.why = "attempt 1 answered 200; the file expects it refused".to_string();
        let mut signed = event("payment-paid", Expect::Taken, Outcome::Refused, None, Some(2));
        signed.why = "3 attempt(s), answered 400, 400, 400; the file expects it taken".to_string();
        signed.attempts = 3;
        Judgement {
            kind: String::new(),
            webhooks: "stripe".to_string(),
            title: String::new(),
            deliveries: "deliveries.jsonl".to_string(),
            log: Some("run.jsonl".to_string()),
            events: vec![
                event("payout-paid", Expect::Taken, Outcome::Taken, Some(1), Some(1)),
                signed,
                forged,
            ],
            replays: 0,
        }
    }

    #[test]
    fn a_result_for_what_did_not_end_as_the_file_expects() {
        let report = sarif(&judged());
        let run = &report["runs"][0];
        let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
        assert_eq!(
            rules.iter().map(|rule| rule["id"].as_str()).collect::<Vec<_>>(),
            [
                Some("event-taken"),
                Some("event-not-taken"),
                Some("reaction-not-made")
            ]
        );
        assert_eq!(
            rules[0]["properties"]["tags"],
            json!(["security", "external/cwe/cwe-347", "A08:2021"])
        );
        let results = run["results"].as_array().unwrap();
        // The event taken as it should be is no result: it is counted.
        assert_eq!(results.len(), 2, "{results:?}");
        assert_eq!(results[0]["ruleId"], "event-not-taken");
        assert_eq!(results[0]["ruleIndex"], 1);
        assert_eq!(
            results[0]["message"]["text"],
            "payment-paid: 3 attempt(s), answered 400, 400, 400; the file expects it taken"
        );
        // Placed where it was last sent, for it was never taken.
        assert_eq!(results[0]["locations"][0]["physicalLocation"]["region"]["startLine"], 2);
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "deliveries.jsonl"
        );
        assert_eq!(results[1]["ruleId"], "event-taken");
        assert_eq!(results[1]["locations"][0]["physicalLocation"]["region"]["startLine"], 3);
        assert_eq!(results[1]["properties"]["cwe"], "CWE-347");
        assert_eq!(results[1]["level"], "error");
        // The same wrong ending has the same fingerprint in a later run, and another has another.
        assert_eq!(
            results[1]["partialFingerprints"]["primaryLocationLineHash"],
            fingerprint("stripe", "event-taken forged-unsigned")
        );
        assert_ne!(
            results[0]["partialFingerprints"]["primaryLocationLineHash"],
            results[1]["partialFingerprints"]["primaryLocationLineHash"]
        );
        assert_eq!(
            run["properties"],
            json!({
                "webhooks": "stripe",
                "deliveries": "deliveries.jsonl",
                "events": 3,
                "taken": 2,
                "refused": 1,
                "asExpected": 1,
                "replays": 0,
                "kept": false,
                "log": "run.jsonl",
            })
        );
    }

    #[test]
    fn a_request_that_did_not_come_in_time_is_a_result_of_its_own() {
        let mut judged = judged();
        judged.events[0].reacted = Some(false);
        judged.events[0].why =
            "attempt 1 answered 200; nothing asked for within the 2s named".to_string();
        let results = sarif(&judged)["runs"][0]["results"].as_array().unwrap().clone();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["ruleId"], "reaction-not-made");
        assert_eq!(results[0]["ruleIndex"], 2);
        assert_eq!(results[0]["level"], "warning");
        // At the sending the application took, from which the request was due.
        assert_eq!(results[0]["locations"][0]["physicalLocation"]["region"]["startLine"], 1);
    }

    #[test]
    fn a_case_for_each_event_which_fails_when_it_did_not_end_as_expected() {
        let xml = junit(&judged());
        assert_eq!(
            xml,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <testsuites name=\"mockforge-webhooks\" tests=\"3\" failures=\"2\" errors=\"0\" skipped=\"0\">\n\
             \x20 <testsuite name=\"stripe\" tests=\"3\" failures=\"2\" errors=\"0\" skipped=\"0\">\n\
             \x20   <properties>\n\
             \x20     <property name=\"deliveries\" value=\"deliveries.jsonl\"/>\n\
             \x20     <property name=\"events\" value=\"3\"/>\n\
             \x20     <property name=\"taken\" value=\"2\"/>\n\
             \x20     <property name=\"refused\" value=\"1\"/>\n\
             \x20     <property name=\"asExpected\" value=\"1\"/>\n\
             \x20     <property name=\"log\" value=\"run.jsonl\"/>\n\
             \x20     <property name=\"kept\" value=\"false\"/>\n\
             \x20   </properties>\n\
             \x20   <testcase classname=\"mockforge-webhooks.stripe.events\" name=\"payout-paid\">\n\
             \x20     <properties>\n\
             \x20       <property name=\"expect\" value=\"taken\"/>\n\
             \x20       <property name=\"outcome\" value=\"taken\"/>\n\
             \x20       <property name=\"attempts\" value=\"1\"/>\n\
             \x20     </properties>\n\
             \x20   </testcase>\n\
             \x20   <testcase classname=\"mockforge-webhooks.stripe.events\" name=\"payment-paid\">\n\
             \x20     <properties>\n\
             \x20       <property name=\"expect\" value=\"taken\"/>\n\
             \x20       <property name=\"outcome\" value=\"refused\"/>\n\
             \x20       <property name=\"attempts\" value=\"3\"/>\n\
             \x20     </properties>\n\
             \x20     <failure message=\"3 attempt(s), answered 400, 400, 400; the file expects it taken\" type=\"event-not-taken\"/>\n\
             \x20   </testcase>\n\
             \x20   <testcase classname=\"mockforge-webhooks.stripe.events\" name=\"forged-unsigned\">\n\
             \x20     <properties>\n\
             \x20       <property name=\"expect\" value=\"refused\"/>\n\
             \x20       <property name=\"outcome\" value=\"taken\"/>\n\
             \x20       <property name=\"attempts\" value=\"1\"/>\n\
             \x20     </properties>\n\
             \x20     <failure message=\"attempt 1 answered 200; the file expects it refused\" type=\"event-taken\"/>\n\
             \x20   </testcase>\n\
             \x20 </testsuite>\n\
             </testsuites>"
        );
    }

    #[test]
    fn a_run_the_file_kept_passes_every_case() {
        let kept = Judgement {
            events: vec![event(
                "payout-paid",
                Expect::Taken,
                Outcome::Taken,
                Some(1),
                Some(1),
            )],
            ..judged()
        };
        assert!(kept.kept());
        let xml = junit(&kept);
        assert!(xml.contains("tests=\"1\" failures=\"0\" errors=\"0\" skipped=\"0\""), "{xml}");
        assert!(xml.contains("<property name=\"kept\" value=\"true\"/>"), "{xml}");
        assert_eq!(sarif(&kept)["runs"][0]["results"], json!([]));
        assert_eq!(sarif(&kept)["runs"][0]["properties"]["asExpected"], json!(1));
    }

    #[test]
    fn a_path_is_a_uri_and_an_event_never_sent_has_no_line() {
        let mut judged = judged();
        judged.deliveries = "C:\\run\\deliveries.jsonl".to_string();
        judged.events.truncate(1);
        judged.events[0] = event("never", Expect::Taken, Outcome::NeverSent, None, None);
        judged.events[0].as_expected = false;
        judged.events[0].attempts = 0;
        let report = sarif(&judged);
        let results = report["runs"][0]["results"].as_array().unwrap();
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "C:/run/deliveries.jsonl"
        );
        assert!(results[0]["locations"][0]["physicalLocation"].get("region").is_none());
    }
}
