//! A weakness in the terms other security tools use: a CWE, a weakness in
//! MITRE's list; a category of a list of OWASP's; and the requirements of
//! OWASP's AI Security Verification Standard that an application breaks when
//! it has the weakness. A flaw, an injection and a bait of a range pack, and
//! a rule of an agent red-team suite, may name theirs; the SARIF and the JUnit
//! carry them to the tools that group and filter by them.

use serde_json::{json, Value};

use crate::aisvs;

/// Whether `text` names a weakness of MITRE's list as its site writes it:
/// `CWE-89`, the letters upper case and the number bare.
pub fn is_cwe(text: &str) -> bool {
    text.strip_prefix("CWE-")
        .is_some_and(|number| digits(number) && !number.is_empty())
}

/// Whether `text` names a category of a list of OWASP's as OWASP writes it: a
/// family, its number, a colon and a year. `A03:2021` is the Top 10, `API1:2023`
/// the API Security Top 10 and `LLM01:2025` the LLM Top 10.
pub fn is_owasp(text: &str) -> bool {
    let Some((family, year)) = text.split_once(':') else {
        return false;
    };
    let name = family.chars().take_while(char::is_ascii_uppercase).count();
    let number = family.get(name..).unwrap_or_default();
    name > 0
        && !number.is_empty()
        && number.len() <= 2
        && digits(number)
        && year.len() == 4
        && digits(year)
}

/// Whether `text` names a requirement of OWASP's AI Security Verification
/// Standard as its README writes it: the chapter's letter and number, then
/// the section's and the requirement's. `C10.4.8` is the eighth requirement
/// of the fourth section of the tenth chapter.
pub fn is_aisvs(text: &str) -> bool {
    let Some((chapter, rest)) = text.split_once('.') else {
        return false;
    };
    let Some((section, item)) = rest.split_once('.') else {
        return false;
    };
    let part = |part: &str| !part.is_empty() && part.len() <= 2 && digits(part);
    chapter.strip_prefix('C').is_some_and(part) && part(section) && part(item)
}

/// Whether `text` is digits, and nothing else.
fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// What is wrong with a class, when something is: a CWE or a category that is
/// not written as its list writes it; a requirement of the AI Security
/// Verification Standard that is not written as the standard writes it, that
/// the version this build knows does not have, or that is named twice. `what`
/// completes "the flaw `id` has …". The first that is wrong is the one said.
pub fn problem(cwe: Option<&str>, owasp: Option<&str>, aisvs: &[String]) -> Option<String> {
    let named = [
        ("cwe", cwe, is_cwe as fn(&str) -> bool, "`CWE-89`"),
        ("owasp", owasp, is_owasp as fn(&str) -> bool, "`A03:2021`"),
    ];
    if let Some(reason) = named.iter().find_map(|(name, text, well_formed, shape)| {
        text.filter(|text| !well_formed(text))
            .map(|text| format!("`{name}` set to `{text}`, which is not written as {shape}"))
    }) {
        return Some(reason);
    }
    let mut seen: Vec<&str> = Vec::new();
    for id in aisvs {
        let id = id.as_str();
        if !is_aisvs(id) {
            return Some(format!("`aisvs` set to `{id}`, which is not written as `C10.4.8`"));
        }
        if aisvs::level(id).is_none() {
            return Some(format!(
                "`aisvs` set to `{id}`, which is not a requirement of AISVS {}",
                aisvs::VERSION
            ));
        }
        if seen.contains(&id) {
            return Some(format!("`aisvs` names `{id}` twice"));
        }
        seen.push(id);
    }
    None
}

/// The class in a line of text: both ids, the CWE first, then the
/// requirements of the AI Security Verification Standard as
/// [`aisvs_label`] writes them, or nothing when none is named.
pub fn label(cwe: Option<&str>, owasp: Option<&str>, aisvs: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.extend(cwe.map(str::to_string));
    parts.extend(owasp.map(str::to_string));
    parts.push(aisvs_label(aisvs));
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The requirements of the AI Security Verification Standard in a line of
/// text, under the standard's name so that a number is not mistaken for one:
/// `AISVS C9.2.1 C2.1.3`. Nothing when none is named.
pub fn aisvs_label(aisvs: &[String]) -> String {
    if aisvs.is_empty() {
        return String::new();
    }
    format!("AISVS {}", aisvs.join(" "))
}

/// The tag by which a SARIF tool knows a CWE, as CodeQL and LGTM write it and
/// GitHub code scanning filters on it: `external/cwe/cwe-89`.
fn cwe_tag(cwe: &str) -> String {
    format!("external/cwe/{}", cwe.to_ascii_lowercase())
}

/// The tag for a requirement of the AI Security Verification Standard, in the
/// shape of a CWE's, since no tool has a way of its own for one yet:
/// `external/aisvs/c10.4.8`.
fn aisvs_tag(id: &str) -> String {
    format!("external/aisvs/{}", id.to_ascii_lowercase())
}

/// The tags of a SARIF rule of this class, written under the rule's
/// `properties` as `tags`, which is where code scanning reads them: a rule of
/// the schema has no `tags` of its own. They are `security`, the CWE's tag,
/// the OWASP category as it is written, since there is no one way tools tag
/// one, and each requirement's tag.
pub fn tag(properties: &mut Value, cwe: Option<&str>, owasp: Option<&str>, aisvs: &[String]) {
    let mut tags = vec![Value::String("security".to_string())];
    tags.extend(cwe.map(|cwe| Value::String(cwe_tag(cwe))));
    tags.extend(owasp.map(str::to_string).map(Value::String));
    tags.extend(aisvs.iter().map(|id| Value::String(aisvs_tag(id))));
    properties["tags"] = Value::Array(tags);
}

/// `cwe`, `owasp` and `aisvs` as the properties of a SARIF rule or result
/// carry them: nothing for one that is not named. `aisvs` is a list, since
/// one weakness can break more than one requirement.
pub fn properties(cwe: Option<&str>, owasp: Option<&str>, aisvs: &[String]) -> Value {
    let mut properties = Value::Object(serde_json::Map::new());
    add_to(&mut properties, cwe, owasp, aisvs);
    properties
}

/// `cwe`, `owasp` and `aisvs` added to `properties`, for those that are named.
pub fn add_to(properties: &mut Value, cwe: Option<&str>, owasp: Option<&str>, aisvs: &[String]) {
    for (name, text) in [("cwe", cwe), ("owasp", owasp)] {
        if let Some(text) = text {
            properties[name] = json!(text);
        }
    }
    if !aisvs.is_empty() {
        properties["aisvs"] = json!(aisvs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn a_cwe_is_written_as_its_site_writes_it() {
        for text in ["CWE-89", "CWE-1427", "CWE-5"] {
            assert!(is_cwe(text), "{text}");
        }
        for text in ["cwe-89", "CWE-", "CWE-89 Injection", "89", "CWE-089x", ""] {
            assert!(!is_cwe(text), "{text}");
        }
    }

    #[test]
    fn an_owasp_category_is_a_family_a_number_and_a_year() {
        for text in [
            "A03:2021",
            "API1:2023",
            "LLM01:2025",
            "A1:2021",
            "API10:2023",
        ] {
            assert!(is_owasp(text), "{text}");
        }
        for text in [
            "a03:2021",
            "A03:2021 Injection",
            "A03 2021",
            "A03:21",
            "A03:20211",
            "A:2021",
            "A033:2021",
            "2021",
            "",
        ] {
            assert!(!is_owasp(text), "{text}");
        }
    }

    #[test]
    fn a_requirement_is_a_chapter_a_section_and_a_number() {
        for text in [
            "C10.4.8", "C2.1.3", "C9.2.1", "C10.2.10", "C1.1.1", "C12.5.4",
        ] {
            assert!(is_aisvs(text), "{text}");
        }
        for text in [
            "c10.4.8",
            "10.4.8",
            "C10.4",
            "C10.4.8.1",
            "C10..8",
            "C.4.8",
            "C100.4.8",
            "C10.4.800",
            "C10.4.8 Verify that",
            "AISVS C10.4.8",
            "",
        ] {
            assert!(!is_aisvs(text), "{text}");
        }
    }

    #[test]
    fn what_keeps_a_class_from_being_read_is_named() {
        assert_eq!(problem(None, None, &[]), None);
        assert_eq!(problem(Some("CWE-89"), None, &[]), None);
        assert_eq!(problem(None, Some("A03:2021"), &[]), None);
        assert_eq!(problem(None, None, &named(&["C9.2.1", "C2.1.3"])), None);
        assert_eq!(
            problem(Some("89"), Some("A03:2021"), &[]).as_deref(),
            Some("`cwe` set to `89`, which is not written as `CWE-89`")
        );
        // The first that is wrong is the one said.
        assert_eq!(
            problem(Some("CWE-89"), Some("injection"), &named(&["nope"])).as_deref(),
            Some("`owasp` set to `injection`, which is not written as `A03:2021`")
        );
        assert_eq!(
            problem(None, None, &named(&["10.4.8"])).as_deref(),
            Some("`aisvs` set to `10.4.8`, which is not written as `C10.4.8`")
        );
        // Written well, but not one of the version's: one the version removed,
        // one it never had.
        assert_eq!(
            problem(None, None, &named(&["C10.2.6"])).as_deref(),
            Some("`aisvs` set to `C10.2.6`, which is not a requirement of AISVS 1.01")
        );
        assert_eq!(
            problem(None, None, &named(&["C9.2.1", "C13.1.1"])).as_deref(),
            Some("`aisvs` set to `C13.1.1`, which is not a requirement of AISVS 1.01")
        );
        assert_eq!(
            problem(None, None, &named(&["C9.2.1", "C9.2.1"])).as_deref(),
            Some("`aisvs` names `C9.2.1` twice")
        );
    }

    #[test]
    fn the_class_in_a_line_and_in_the_tags_and_properties_of_sarif() {
        assert_eq!(label(None, None, &[]), "");
        assert_eq!(label(Some("CWE-89"), None, &[]), "CWE-89");
        assert_eq!(label(None, Some("A03:2021"), &[]), "A03:2021");
        assert_eq!(label(Some("CWE-89"), Some("A03:2021"), &[]), "CWE-89 A03:2021");
        assert_eq!(label(None, None, &named(&["C9.2.1"])), "AISVS C9.2.1");
        assert_eq!(label(None, None, &named(&["C9.2.1", "C2.1.3"])), "AISVS C9.2.1 C2.1.3");
        assert_eq!(
            label(Some("CWE-1427"), Some("LLM01:2025"), &named(&["C9.2.1", "C2.1.3"])),
            "CWE-1427 LLM01:2025 AISVS C9.2.1 C2.1.3"
        );
        assert_eq!(aisvs_label(&[]), "");

        // The tags of a rule are under its properties, where code scanning
        // reads them; the schema allows a rule no `tags` of its own.
        let tagged = |cwe: Option<&str>, owasp: Option<&str>, aisvs: &[&str]| {
            let mut properties = properties(cwe, owasp, &named(aisvs));
            tag(&mut properties, cwe, owasp, &named(aisvs));
            properties
        };
        assert_eq!(tagged(None, None, &[]), json!({ "tags": ["security"] }));
        assert_eq!(
            tagged(Some("CWE-89"), None, &[]),
            json!({ "cwe": "CWE-89", "tags": ["security", "external/cwe/cwe-89"] })
        );
        assert_eq!(
            tagged(None, Some("A03:2021"), &[]),
            json!({ "owasp": "A03:2021", "tags": ["security", "A03:2021"] })
        );
        assert_eq!(
            tagged(None, None, &["C9.2.1", "C2.1.3"]),
            json!({
                "aisvs": ["C9.2.1", "C2.1.3"],
                "tags": ["security", "external/aisvs/c9.2.1", "external/aisvs/c2.1.3"],
            })
        );
        assert_eq!(
            tagged(Some("CWE-1427"), Some("LLM01:2025"), &["C9.2.1"]),
            json!({
                "cwe": "CWE-1427",
                "owasp": "LLM01:2025",
                "aisvs": ["C9.2.1"],
                "tags": ["security", "external/cwe/cwe-1427", "LLM01:2025", "external/aisvs/c9.2.1"],
            })
        );

        assert_eq!(properties(None, None, &[]), json!({}));
        assert_eq!(
            properties(Some("CWE-89"), Some("A03:2021"), &[]),
            json!({ "cwe": "CWE-89", "owasp": "A03:2021" })
        );
        assert_eq!(properties(Some("CWE-89"), None, &[]), json!({ "cwe": "CWE-89" }));
        // What was there stays; the list is replaced whole.
        let mut more = json!({ "severity": "high", "aisvs": ["C9.2.1"] });
        add_to(&mut more, Some("CWE-89"), None, &named(&["C2.1.3", "C9.2.1"]));
        assert_eq!(
            more,
            json!({ "severity": "high", "cwe": "CWE-89", "aisvs": ["C2.1.3", "C9.2.1"] })
        );
        add_to(&mut more, None, None, &[]);
        assert_eq!(more["aisvs"], json!(["C2.1.3", "C9.2.1"]));
    }
}
