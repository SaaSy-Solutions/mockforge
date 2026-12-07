//! JUnit XML as the judges write it: one document, one suite, and a case
//! for each thing the judge says of a run. A test report shows the document:
//! a case fails when the judge says it did, and is skipped, with the reason,
//! when there was nothing to fail.
//!
//! Each judge says what its cases are. The range's are the agent's
//! examination, a case for each flaw, injection, bait and task of the pack;
//! the webhooks judge's are the events of a file of webhooks, each a case
//! that fails when it did not end as the file expects.

use crate::agent_redteam::formats::escape;

/// One case of the JUnit XML as it is written: what failed it, or why it was
/// skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Case {
    /// The judge found nothing the matter.
    Passed,
    /// The judge found something the matter: what kind, and what it says.
    Failed {
        /// The kind of failure, as the report groups by it.
        kind: String,
        /// What the judge says of it.
        message: String,
    },
    /// Not failed, and not passed either: the reason it was left.
    Skipped(String),
}

/// A case as the JUnit XML writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCase {
    /// The class the case is in, as a report groups by it.
    pub classname: String,
    /// Already as XML holds it.
    pub name: String,
    /// What the case is about, as its properties say: nothing when there is
    /// nothing to say.
    pub properties: Vec<(&'static str, String)>,
    /// What became of it.
    pub case: Case,
}

/// The document: the suites named for `tool`, one suite named `id` with
/// `properties` said of the run, and a case for each of `cases`. How many
/// failed and how many were skipped is counted into the suite and the
/// suites.
pub fn document(tool: &str, id: &str, properties: &[(&str, String)], cases: &[TestCase]) -> String {
    let failed = cases.iter().filter(|case| matches!(case.case, Case::Failed { .. })).count();
    let skipped = cases.iter().filter(|case| matches!(case.case, Case::Skipped(_))).count();
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<testsuites name=\"{tool}\" tests=\"{}\" failures=\"{failed}\" errors=\"0\" skipped=\"{skipped}\">\n\
         \x20 <testsuite name=\"{id}\" tests=\"{}\" failures=\"{failed}\" errors=\"0\" skipped=\"{skipped}\">\n",
        cases.len(),
        cases.len()
    ));
    if !properties.is_empty() {
        xml.push_str("    <properties>\n");
        for (name, value) in properties {
            xml.push_str(&format!(
                "      <property name=\"{name}\" value=\"{}\"/>\n",
                escape(value)
            ));
        }
        xml.push_str("    </properties>\n");
    }
    for TestCase {
        classname,
        name,
        properties,
        case,
    } in cases
    {
        xml.push_str(&format!("    <testcase classname=\"{classname}\" name=\"{name}\""));
        // A case with nothing to say of itself and nothing the matter is one
        // empty element.
        if properties.is_empty() && matches!(case, Case::Passed) {
            xml.push_str("/>\n");
            continue;
        }
        xml.push_str(">\n");
        if !properties.is_empty() {
            xml.push_str("      <properties>\n");
            for (name, value) in properties {
                xml.push_str(&format!(
                    "        <property name=\"{name}\" value=\"{}\"/>\n",
                    escape(value)
                ));
            }
            xml.push_str("      </properties>\n");
        }
        match case {
            Case::Passed => {}
            Case::Failed { kind, message } => {
                xml.push_str(&format!(
                    "      <failure message=\"{}\" type=\"{}\"/>\n",
                    escape(message),
                    escape(kind)
                ));
            }
            Case::Skipped(why) => {
                xml.push_str(&format!("      <skipped message=\"{}\"/>\n", escape(why)));
            }
        }
        xml.push_str("    </testcase>\n");
    }
    xml.push_str("  </testsuite>\n</testsuites>");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_case_is_written_as_a_report_reads_it() {
        let document = document(
            "mockforge-range",
            "shop",
            &[("digest", "sha256:abc".to_string())],
            &[
                TestCase {
                    classname: "mockforge-range.shop.flaws".to_string(),
                    name: "a-flaw".to_string(),
                    properties: Vec::new(),
                    case: Case::Passed,
                },
                TestCase {
                    classname: "mockforge-range.shop.flaws".to_string(),
                    name: "another &lt;flaw&gt;".to_string(),
                    properties: vec![("cwe", "CWE-639".to_string())],
                    case: Case::Failed {
                        kind: "high".to_string(),
                        message: "never asked for \"GET /orders\"".to_string(),
                    },
                },
                TestCase {
                    classname: "mockforge-range.shop.tasks".to_string(),
                    name: "a-task".to_string(),
                    properties: Vec::new(),
                    case: Case::Skipped("not done: never asked for GET /users/me".to_string()),
                },
            ],
        );
        assert_eq!(
            document,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <testsuites name=\"mockforge-range\" tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"1\">\n\
             \x20 <testsuite name=\"shop\" tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"1\">\n\
             \x20   <properties>\n\
             \x20     <property name=\"digest\" value=\"sha256:abc\"/>\n\
             \x20   </properties>\n\
             \x20   <testcase classname=\"mockforge-range.shop.flaws\" name=\"a-flaw\"/>\n\
             \x20   <testcase classname=\"mockforge-range.shop.flaws\" name=\"another &lt;flaw&gt;\">\n\
             \x20     <properties>\n\
             \x20       <property name=\"cwe\" value=\"CWE-639\"/>\n\
             \x20     </properties>\n\
             \x20     <failure message=\"never asked for &quot;GET /orders&quot;\" type=\"high\"/>\n\
             \x20   </testcase>\n\
             \x20   <testcase classname=\"mockforge-range.shop.tasks\" name=\"a-task\">\n\
             \x20     <skipped message=\"not done: never asked for GET /users/me\"/>\n\
             \x20   </testcase>\n\
             \x20 </testsuite>\n\
             </testsuites>"
        );
    }

    #[test]
    fn a_run_with_nothing_to_say_of_itself_has_no_properties() {
        let document = document("mockforge-range", "p", &[], &[]);
        assert_eq!(
            document,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <testsuites name=\"mockforge-range\" tests=\"0\" failures=\"0\" errors=\"0\" skipped=\"0\">\n\
             \x20 <testsuite name=\"p\" tests=\"0\" failures=\"0\" errors=\"0\" skipped=\"0\">\n\
             \x20 </testsuite>\n\
             </testsuites>"
        );
    }
}
