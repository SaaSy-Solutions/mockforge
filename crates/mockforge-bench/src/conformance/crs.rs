//! Comparisons for the WAF false-positive pack.

use crate::error::{BenchError, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct OutcomeComparison {
    pub cases: Vec<CaseComparison>,
    pub matches: usize,
    pub mismatches: usize,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseComparison {
    pub case: String,
    pub observed_blocked: bool,
    pub expected_blocked: bool,
    pub matches: bool,
}

/// Per-case blocked flag from a conformance report, the way
/// `tools/crs_verify.py` reads it: a case is blocked when any of its checks
/// failed, and `name:header:...` / `name:body:...` sub-checks fold into their
/// case.
pub fn custom_outcomes(report: &Value) -> BTreeMap<String, bool> {
    let mut outcomes = BTreeMap::new();
    let checks = report.get("checks").and_then(Value::as_object).into_iter().flatten();
    for (name, result) in checks {
        let Some(name) = name.strip_prefix("custom:") else {
            continue;
        };
        let case = [":header:", ":body:"]
            .iter()
            .filter_map(|sep| name.find(sep))
            .min()
            .map_or(name, |at| &name[..at]);
        let failed = result.get("fails").and_then(Value::as_u64).unwrap_or(0) > 0;
        *outcomes.entry(case.to_owned()).or_insert(false) |= failed;
    }
    outcomes
}

pub fn outcome(blocked: bool) -> &'static str {
    if blocked {
        "blocked"
    } else {
        "passed"
    }
}

pub fn compare_crs(
    observed: &BTreeMap<String, bool>,
    reference: &Value,
    version: &str,
) -> Result<OutcomeComparison> {
    let cases = reference
        .get("cases")
        .and_then(Value::as_object)
        .ok_or_else(|| BenchError::Other("CRS reference has no cases object".into()))?;
    let available: Vec<String> = cases
        .values()
        .filter_map(Value::as_object)
        .flat_map(|case| case.keys().filter(|key| *key != "file").cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if !available.iter().any(|v| v == version) {
        return Err(BenchError::Other(format!(
            "Unknown CRS version '{version}'. Available versions: {}",
            available.join(", ")
        )));
    }
    let mut result = OutcomeComparison {
        cases: Vec::new(),
        matches: 0,
        mismatches: 0,
        missing: Vec::new(),
    };
    for (name, blocked) in observed {
        let Some(expected) = cases
            .get(name)
            .and_then(|c| c.get(version))
            .and_then(|v| v.get("blocked"))
            .and_then(Value::as_bool)
        else {
            result.missing.push(name.clone());
            continue;
        };
        let matches = *blocked == expected;
        if matches {
            result.matches += 1;
        } else {
            result.mismatches += 1;
        }
        result.cases.push(CaseComparison {
            case: name.clone(),
            observed_blocked: *blocked,
            expected_blocked: expected,
            matches,
        });
    }
    Ok(result)
}

pub fn compare_baseline(
    current: &BTreeMap<String, bool>,
    baseline: &Value,
) -> Vec<(String, bool, bool)> {
    let prior = custom_outcomes(baseline);
    current
        .iter()
        .filter_map(|(case, now)| {
            prior.get(case).filter(|was| *was != now).map(|was| (case.clone(), *was, *now))
        })
        .collect()
}

pub fn read_json(path: &Path) -> Result<Value> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| BenchError::Other(format!("Cannot read {}: {e}", path.display())))?;
    serde_json::from_str(&raw)
        .map_err(|e| BenchError::Other(format!("Invalid JSON in {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn report(blocked: bool) -> Value {
        serde_json::json!({"checks":{"custom:alpha":{"passes": if blocked {0} else {1}, "fails": if blocked {1} else {0}}}})
    }
    #[test]
    fn match_mismatch_missing_and_version_errors() {
        let reference = serde_json::json!({"cases":{"alpha":{"3.3":{"blocked":false}},"gone":{"3.3":{"blocked":true}}}});
        let observed = custom_outcomes(&report(false));
        let result = compare_crs(&observed, &reference, "3.3").unwrap();
        assert_eq!(result.matches, 1);
        assert_eq!(result.mismatches, 0);
        let wrong = BTreeMap::from([("alpha".to_string(), true)]);
        assert_eq!(compare_crs(&wrong, &reference, "3.3").unwrap().mismatches, 1);
        assert!(compare_crs(&observed, &reference, "9").unwrap_err().to_string().contains("3.3"));
        assert_eq!(
            compare_crs(&BTreeMap::from([("absent".into(), false)]), &reference, "3.3")
                .unwrap()
                .missing,
            vec!["absent"]
        );
    }
    #[test]
    fn sub_check_failures_fold_into_their_case() {
        let report = serde_json::json!({"checks":{
            "custom:alpha":{"passes":1,"fails":0},
            "custom:alpha:header:content-type":{"passes":0,"fails":1},
            "custom:beta":{"passes":1,"fails":0},
            "custom:beta:body:echo":{"passes":1,"fails":0},
            "spec:ignored":{"passes":0,"fails":1}
        }});
        let outcomes = custom_outcomes(&report);
        assert_eq!(outcomes.get("alpha"), Some(&true));
        assert_eq!(outcomes.get("beta"), Some(&false));
        assert_eq!(outcomes.len(), 2);
    }

    #[test]
    fn baseline_reports_changed_outcome() {
        let current = custom_outcomes(&report(true));
        assert_eq!(compare_baseline(&current, &report(false)), vec![("alpha".into(), false, true)]);
    }
}
