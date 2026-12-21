//! #1951 - generated URI and parameter ranges for the WAF false-positive pack.
//!
//! `mockforge bench --uri-start A --uri-end B --param-start P --param-end Q`
//! builds the same requests as
//! `examples/waf-false-positives/tools/run_param_matrix.py`: one POST per URI
//! number `n` in `A..=B` to `/waf-fp/uri<n>`, each carrying the parameters
//! `p<P>` .. `p<Q>` form-encoded in the query, the body or both. The requests
//! run as custom conformance checks, so they are reported like the YAML
//! checks.

use crate::conformance::custom::{CustomCheck, CustomConformanceConfig, HeaderSpec};
use crate::error::{BenchError, Result};

/// The most requests (URIs) one run generates.
pub const MAX_REQUESTS: u64 = 100_000;

/// The most parameters, summed over every request, one run generates. Every
/// request is built before the run starts, so this bounds memory: split a
/// larger matrix into several URI ranges.
pub const MAX_TOTAL_PARAMS: u64 = 2_000_000;

/// Benign values that look like attacks to CRS, cycled through by the attack
/// phase. Same values and order as `run_param_matrix.py`.
pub const ATTACK_VALUES: [&str; 5] = [
    "Union Station: select a seat from the map",
    "<%= user.name.toUpperCase() %>",
    "https://example.invalid/search?q=ordinary+words",
    "../../public/images/logo.png",
    "normal user's profile and settings",
];

/// The value every parameter carries in the clean phase.
pub const CLEAN_VALUE: &str = "ordinary account status";

/// Which values the parameters carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatrixPhase {
    /// Plain prose, the control pass.
    #[default]
    Clean,
    /// The [`ATTACK_VALUES`], rotated by URI and parameter number.
    Attack,
}

impl MatrixPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Attack => "attack",
        }
    }
}

impl std::str::FromStr for MatrixPhase {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s {
            "clean" => Ok(Self::Clean),
            "attack" => Ok(Self::Attack),
            other => Err(format!("unknown phase '{other}' (expected clean or attack)")),
        }
    }
}

/// Where the parameters go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParamLocation {
    /// The query string only.
    #[default]
    Query,
    /// An `application/x-www-form-urlencoded` body only.
    Body,
    /// The same parameters in both.
    Both,
}

impl std::str::FromStr for ParamLocation {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s {
            "query" => Ok(Self::Query),
            "body" => Ok(Self::Body),
            "both" => Ok(Self::Both),
            other => {
                Err(format!("unknown parameter location '{other}' (expected query, body or both)"))
            }
        }
    }
}

/// The ranges and options of one generated run. All ranges are inclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamMatrix {
    pub uri_start: u64,
    pub uri_end: u64,
    pub param_start: u64,
    pub param_end: u64,
    pub phase: MatrixPhase,
    pub location: ParamLocation,
    /// The status a request must get to pass (a block is any other).
    pub expected_status: u16,
}

impl ParamMatrix {
    /// Build from the CLI flags. `None` when no range flag was given; an error
    /// when only some were, or the ranges are out of order or too large.
    #[allow(clippy::too_many_arguments)]
    pub fn from_flags(
        uri_start: Option<u64>,
        uri_end: Option<u64>,
        param_start: Option<u64>,
        param_end: Option<u64>,
        phase: MatrixPhase,
        location: ParamLocation,
        expected_status: u16,
    ) -> Result<Option<Self>> {
        let (uri_start, uri_end) = match (uri_start, uri_end) {
            (None, None) => {
                if param_start.is_some() || param_end.is_some() {
                    return Err(BenchError::Other(
                        "--param-start/--param-end need --uri-start and --uri-end".to_string(),
                    ));
                }
                return Ok(None);
            }
            (Some(s), Some(e)) => (s, e),
            _ => {
                return Err(BenchError::Other(
                    "--uri-start and --uri-end must be given together".to_string(),
                ))
            }
        };
        let (param_start, param_end) = match (param_start, param_end) {
            (None, None) => (1, 1),
            (Some(s), Some(e)) => (s, e),
            _ => {
                return Err(BenchError::Other(
                    "--param-start and --param-end must be given together".to_string(),
                ))
            }
        };
        let matrix = Self {
            uri_start,
            uri_end,
            param_start,
            param_end,
            phase,
            location,
            expected_status,
        };
        matrix.validate()?;
        Ok(Some(matrix))
    }

    /// Number of requests (URIs).
    pub fn request_count(&self) -> u64 {
        self.uri_end - self.uri_start + 1
    }

    /// Number of parameters in each request.
    pub fn params_per_request(&self) -> u64 {
        self.param_end - self.param_start + 1
    }

    /// Ranges in order and inside the caps.
    pub fn validate(&self) -> Result<()> {
        if self.uri_end < self.uri_start {
            return Err(BenchError::Other(format!(
                "--uri-end ({}) is before --uri-start ({})",
                self.uri_end, self.uri_start
            )));
        }
        if self.param_end < self.param_start {
            return Err(BenchError::Other(format!(
                "--param-end ({}) is before --param-start ({})",
                self.param_end, self.param_start
            )));
        }
        let requests = self.request_count();
        if requests > MAX_REQUESTS {
            return Err(BenchError::Other(format!(
                "--uri-start..--uri-end is {requests} requests; the cap is {MAX_REQUESTS} per run. Split the URI range into several runs."
            )));
        }
        let total = requests.saturating_mul(self.params_per_request());
        if total > MAX_TOTAL_PARAMS {
            return Err(BenchError::Other(format!(
                "{requests} requests x {} parameters is {total} parameters; the cap is {MAX_TOTAL_PARAMS} per run. Split the URI range into several runs.",
                self.params_per_request()
            )));
        }
        Ok(())
    }

    /// The value of parameter `param` in the request to URI `uri`.
    fn value(&self, uri: u64, param: u64) -> &'static str {
        match self.phase {
            MatrixPhase::Clean => CLEAN_VALUE,
            MatrixPhase::Attack => {
                let offset = (uri - self.uri_start) + (param - self.param_start);
                ATTACK_VALUES[(offset % ATTACK_VALUES.len() as u64) as usize]
            }
        }
    }

    /// The form-encoded parameters of the request to URI `uri`.
    fn encoded_params(&self, uri: u64) -> String {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for param in self.param_start..=self.param_end {
            form.append_pair(&format!("p{param}"), self.value(uri, param));
        }
        form.finish()
    }

    /// The requests as custom checks, in URI order.
    pub fn to_custom_config(&self) -> CustomConformanceConfig {
        let phase = self.phase.as_str();
        let custom_checks = (self.uri_start..=self.uri_end)
            .map(|uri| {
                let encoded = self.encoded_params(uri);
                let in_query = matches!(self.location, ParamLocation::Query | ParamLocation::Both);
                let in_body = matches!(self.location, ParamLocation::Body | ParamLocation::Both);
                let base = format!("/waf-fp/uri{uri}");
                let path = if in_query {
                    format!("{base}?{encoded}")
                } else {
                    base
                };
                let headers = HeaderSpec::List(vec![
                    ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
                    ("X-Waf-Fp-Case".to_string(), format!("param-matrix-{phase}-{uri}")),
                ]);
                CustomCheck {
                    name: format!("custom:param-matrix-{phase}-{uri}"),
                    path,
                    method: "POST".to_string(),
                    expected_status: self.expected_status,
                    body: in_body.then_some(encoded),
                    headers,
                    ..Default::default()
                }
            })
            .collect();
        CustomConformanceConfig {
            custom_checks,
            chain_iterations: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix(
        ranges: (u64, u64, u64, u64),
        phase: MatrixPhase,
        location: ParamLocation,
    ) -> ParamMatrix {
        ParamMatrix::from_flags(
            Some(ranges.0),
            Some(ranges.1),
            Some(ranges.2),
            Some(ranges.3),
            phase,
            location,
            200,
        )
        .expect("valid")
        .expect("ranges given")
    }

    /// Requests from `run_param_matrix.py` for the same ranges, captured from
    /// `requests(3, 4, 2, 4, "attack", "both")` and
    /// `requests(1, 1, 1, 2, "clean", "query")`.
    #[test]
    fn requests_match_run_param_matrix_py() {
        let attack =
            matrix((3, 4, 2, 4), MatrixPhase::Attack, ParamLocation::Both).to_custom_config();
        let uri3 = "p2=Union+Station%3A+select+a+seat+from+the+map&p3=%3C%25%3D+user.name.toUpperCase%28%29+%25%3E&p4=https%3A%2F%2Fexample.invalid%2Fsearch%3Fq%3Dordinary%2Bwords";
        let uri4 = "p2=%3C%25%3D+user.name.toUpperCase%28%29+%25%3E&p3=https%3A%2F%2Fexample.invalid%2Fsearch%3Fq%3Dordinary%2Bwords&p4=..%2F..%2Fpublic%2Fimages%2Flogo.png";
        let got: Vec<(&str, &str, Option<&str>)> = attack
            .custom_checks
            .iter()
            .map(|c| (c.name.as_str(), c.path.as_str(), c.body.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "custom:param-matrix-attack-3",
                    format!("/waf-fp/uri3?{uri3}").as_str(),
                    Some(uri3)
                ),
                (
                    "custom:param-matrix-attack-4",
                    format!("/waf-fp/uri4?{uri4}").as_str(),
                    Some(uri4)
                ),
            ]
        );

        let clean =
            matrix((1, 1, 1, 2), MatrixPhase::Clean, ParamLocation::Query).to_custom_config();
        assert_eq!(clean.custom_checks.len(), 1);
        let check = &clean.custom_checks[0];
        assert_eq!(
            check.path,
            "/waf-fp/uri1?p1=ordinary+account+status&p2=ordinary+account+status"
        );
        assert_eq!(check.body, None);
        assert_eq!(check.method, "POST");
        assert_eq!(check.expected_status, 200);
        assert_eq!(
            check.headers.pairs(),
            vec![
                ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
                ("X-Waf-Fp-Case".to_string(), "param-matrix-clean-1".to_string()),
            ]
        );
    }

    #[test]
    fn body_location_leaves_the_path_bare() {
        let config =
            matrix((7, 7, 1, 1), MatrixPhase::Clean, ParamLocation::Body).to_custom_config();
        assert_eq!(config.custom_checks[0].path, "/waf-fp/uri7");
        assert_eq!(config.custom_checks[0].body.as_deref(), Some("p1=ordinary+account+status"));
    }

    #[test]
    fn no_flags_is_no_matrix_and_param_range_defaults_to_one() {
        let none = ParamMatrix::from_flags(
            None,
            None,
            None,
            None,
            MatrixPhase::Clean,
            ParamLocation::Query,
            200,
        )
        .expect("ok");
        assert!(none.is_none());
        let m = ParamMatrix::from_flags(
            Some(1),
            Some(20),
            None,
            None,
            MatrixPhase::Clean,
            ParamLocation::Query,
            200,
        )
        .expect("ok")
        .expect("some");
        assert_eq!((m.param_start, m.param_end, m.request_count()), (1, 1, 20));
    }

    #[test]
    fn half_given_or_reversed_ranges_are_errors() {
        let q = ParamLocation::Query;
        let c = MatrixPhase::Clean;
        for (args, needle) in [
            ((Some(1), None, None, None), "together"),
            ((None, None, Some(1), Some(2)), "need --uri-start"),
            ((Some(1), Some(2), Some(1), None), "together"),
            ((Some(5), Some(4), None, None), "--uri-end (4) is before --uri-start (5)"),
            (
                (Some(1), Some(2), Some(9), Some(3)),
                "--param-end (3) is before --param-start (9)",
            ),
        ] {
            let err = ParamMatrix::from_flags(args.0, args.1, args.2, args.3, c, q, 200)
                .expect_err("should fail")
                .to_string();
            assert!(err.contains(needle), "{err} should contain {needle}");
        }
    }

    #[test]
    fn caps_name_the_limit() {
        let q = ParamLocation::Query;
        let c = MatrixPhase::Clean;
        let err = ParamMatrix::from_flags(Some(1), Some(MAX_REQUESTS + 1), None, None, c, q, 200)
            .expect_err("over request cap")
            .to_string();
        assert!(err.contains(&MAX_REQUESTS.to_string()), "{err}");
        // 10000 URIs x 2000 parameters: the README's run, over the parameter cap.
        let err = ParamMatrix::from_flags(Some(1), Some(10_000), Some(1), Some(2000), c, q, 200)
            .expect_err("over param cap")
            .to_string();
        assert!(err.contains(&MAX_TOTAL_PARAMS.to_string()), "{err}");
        // Exactly at both caps is allowed.
        ParamMatrix::from_flags(Some(1), Some(MAX_REQUESTS), Some(1), Some(20), c, q, 200)
            .expect("at cap");
    }
}
