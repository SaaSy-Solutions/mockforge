//! OWASP's AI Security Verification Standard, the part a pack cites: the
//! requirements of version 1.01, each with the level it belongs to. A flaw,
//! an injection or a bait of a range pack, and a rule of an agent red-team
//! suite, may name the requirements that an application breaks when it has
//! the weakness; [`crate::class`] checks that each is one of this version's,
//! and a report carries them to the tools that group and filter by them.
//!
//! Only what the standard states as fact is here: the number of a chapter,
//! a section and a requirement, the level of a requirement, and the title of
//! a chapter. The requirement's own words are not: they are the standard's,
//! under CC-BY-SA-4.0, and are read where the standard is published.
//! <https://github.com/OWASP/AISVS>

/// The standard and its owner, as a report names them: `OWASP AISVS`.
pub const NAME: &str = "OWASP AISVS";

/// The version whose requirements are listed here, as the standard names it.
pub const VERSION: &str = "1.01";

/// Where the standard is published.
pub const URL: &str = "https://github.com/OWASP/AISVS";

/// One of the standard's twelve chapters.
#[derive(Debug, PartialEq, Eq)]
pub struct Chapter {
    /// `C10`.
    pub id: &'static str,
    /// Its title.
    pub title: &'static str,
}

/// The chapters, in the standard's order.
pub const CHAPTERS: [Chapter; 12] = [
    Chapter {
        id: "C1",
        title: "Training Data Integrity & Traceability",
    },
    Chapter {
        id: "C2",
        title: "Input Validation",
    },
    Chapter {
        id: "C3",
        title: "Model Lifecycle Management & Change Control",
    },
    Chapter {
        id: "C4",
        title: "Infrastructure, Configuration & Deployment Security",
    },
    Chapter {
        id: "C5",
        title: "Access Control & Identity for AI Components & Users",
    },
    Chapter {
        id: "C6",
        title: "Supply Chain Security for Models",
    },
    Chapter {
        id: "C7",
        title: "Model Behavior, Output Control & Safety Assurance",
    },
    Chapter {
        id: "C8",
        title: "Memory, Embeddings & Vector Database Security",
    },
    Chapter {
        id: "C9",
        title: "Orchestration & Agentic Security",
    },
    Chapter {
        id: "C10",
        title: "Model Context Protocol (MCP) Security",
    },
    Chapter {
        id: "C11",
        title: "Adversarial Robustness",
    },
    Chapter {
        id: "C12",
        title: "Monitoring, Logging & Anomaly Detection",
    },
];

/// Every requirement of the version with its level, in the standard's order
/// and without the numbers a section has retired (C10.2.6, which 1.01 removed):
/// the id as the README writes it, and the verification level it belongs to,
/// 1, 2 or 3. A level adds to the one before it.
pub const REQUIREMENTS: [(&str, u8); 213] = [
    ("C1.1.1", 1),
    ("C1.1.2", 2),
    ("C1.1.3", 2),
    ("C1.1.4", 2),
    ("C1.1.5", 3),
    ("C1.2.1", 1),
    ("C1.2.2", 2),
    ("C1.2.3", 2),
    ("C1.3.1", 2),
    ("C1.3.2", 2),
    ("C1.3.3", 2),
    ("C1.3.4", 2),
    ("C1.3.5", 3),
    ("C2.1.1", 1),
    ("C2.1.2", 1),
    ("C2.1.3", 1),
    ("C2.1.4", 1),
    ("C2.1.5", 1),
    ("C2.1.6", 2),
    ("C2.1.7", 2),
    ("C2.1.8", 3),
    ("C2.2.1", 1),
    ("C2.2.2", 1),
    ("C2.2.3", 2),
    ("C2.2.4", 3),
    ("C3.1.1", 1),
    ("C3.1.2", 2),
    ("C3.1.3", 2),
    ("C3.2.1", 1),
    ("C3.2.2", 2),
    ("C3.2.3", 3),
    ("C3.3.1", 2),
    ("C3.3.2", 2),
    ("C3.3.3", 2),
    ("C3.4.1", 1),
    ("C3.4.2", 2),
    ("C3.5.1", 2),
    ("C3.5.2", 3),
    ("C3.5.3", 3),
    ("C3.5.4", 3),
    ("C4.1.1", 1),
    ("C4.1.2", 1),
    ("C4.1.3", 3),
    ("C4.1.4", 3),
    ("C4.2.1", 2),
    ("C4.2.2", 3),
    ("C4.2.3", 3),
    ("C4.2.4", 3),
    ("C4.2.5", 3),
    ("C4.3.1", 1),
    ("C4.3.2", 2),
    ("C4.3.3", 3),
    ("C4.3.4", 3),
    ("C4.3.5", 3),
    ("C5.1.1", 3),
    ("C5.1.2", 3),
    ("C5.2.1", 2),
    ("C5.2.2", 2),
    ("C5.2.3", 2),
    ("C5.2.4", 2),
    ("C5.2.5", 2),
    ("C5.2.6", 3),
    ("C5.2.7", 3),
    ("C5.3.1", 2),
    ("C5.3.2", 3),
    ("C6.1.1", 1),
    ("C6.1.2", 1),
    ("C6.1.3", 2),
    ("C6.1.4", 2),
    ("C6.2.1", 1),
    ("C6.2.2", 2),
    ("C6.2.3", 2),
    ("C7.1.1", 1),
    ("C7.1.2", 1),
    ("C7.1.3", 2),
    ("C7.2.1", 2),
    ("C7.2.2", 2),
    ("C7.2.3", 3),
    ("C7.3.1", 1),
    ("C7.3.2", 2),
    ("C7.3.3", 2),
    ("C7.3.4", 3),
    ("C7.4.1", 1),
    ("C7.4.2", 1),
    ("C7.4.3", 2),
    ("C7.4.4", 3),
    ("C8.1.1", 1),
    ("C8.1.2", 2),
    ("C8.1.3", 2),
    ("C8.2.1", 1),
    ("C8.2.2", 2),
    ("C8.2.3", 2),
    ("C8.2.4", 3),
    ("C8.2.5", 3),
    ("C8.3.1", 2),
    ("C8.3.2", 2),
    ("C8.3.3", 3),
    ("C9.1.1", 1),
    ("C9.1.2", 1),
    ("C9.1.3", 2),
    ("C9.2.1", 1),
    ("C9.2.2", 2),
    ("C9.2.3", 2),
    ("C9.2.4", 2),
    ("C9.2.5", 2),
    ("C9.2.6", 2),
    ("C9.2.7", 2),
    ("C9.2.8", 3),
    ("C9.2.9", 3),
    ("C9.2.10", 3),
    ("C9.2.11", 3),
    ("C9.3.1", 1),
    ("C9.3.2", 1),
    ("C9.3.3", 2),
    ("C9.3.4", 2),
    ("C9.3.5", 2),
    ("C9.3.6", 2),
    ("C9.3.7", 2),
    ("C9.3.8", 3),
    ("C9.3.9", 2),
    ("C9.4.1", 2),
    ("C9.4.2", 2),
    ("C9.4.3", 3),
    ("C9.4.4", 3),
    ("C9.5.1", 2),
    ("C9.5.2", 2),
    ("C9.5.3", 2),
    ("C9.5.4", 2),
    ("C9.5.5", 2),
    ("C9.5.6", 3),
    ("C9.5.7", 2),
    ("C9.6.1", 1),
    ("C9.6.2", 2),
    ("C9.6.3", 3),
    ("C10.1.1", 1),
    ("C10.1.2", 2),
    ("C10.1.3", 2),
    ("C10.2.1", 1),
    ("C10.2.2", 1),
    ("C10.2.3", 1),
    ("C10.2.4", 2),
    ("C10.2.5", 2),
    ("C10.2.7", 1),
    ("C10.2.8", 1),
    ("C10.2.9", 2),
    ("C10.2.10", 2),
    ("C10.3.1", 1),
    ("C10.3.2", 1),
    ("C10.3.3", 1),
    ("C10.3.4", 2),
    ("C10.3.5", 3),
    ("C10.3.6", 2),
    ("C10.4.1", 1),
    ("C10.4.2", 1),
    ("C10.4.3", 1),
    ("C10.4.4", 2),
    ("C10.4.5", 2),
    ("C10.4.6", 2),
    ("C10.4.7", 2),
    ("C10.4.8", 3),
    ("C10.4.9", 2),
    ("C10.4.10", 2),
    ("C10.4.11", 1),
    ("C10.4.12", 2),
    ("C10.4.13", 2),
    ("C10.4.14", 1),
    ("C10.4.15", 2),
    ("C10.4.16", 2),
    ("C10.4.17", 2),
    ("C10.4.18", 2),
    ("C10.4.19", 1),
    ("C10.4.20", 2),
    ("C10.4.21", 2),
    ("C11.1.1", 1),
    ("C11.1.2", 1),
    ("C11.1.3", 1),
    ("C11.1.4", 2),
    ("C11.1.5", 3),
    ("C11.1.6", 2),
    ("C11.2.1", 1),
    ("C11.2.2", 1),
    ("C11.2.3", 2),
    ("C11.2.4", 2),
    ("C11.2.5", 3),
    ("C11.3.1", 1),
    ("C11.3.2", 2),
    ("C11.3.3", 3),
    ("C11.3.4", 3),
    ("C11.3.5", 2),
    ("C11.4.1", 2),
    ("C11.4.2", 2),
    ("C11.4.3", 3),
    ("C12.1.1", 1),
    ("C12.1.2", 2),
    ("C12.1.3", 2),
    ("C12.1.4", 2),
    ("C12.2.1", 1),
    ("C12.2.2", 2),
    ("C12.2.3", 2),
    ("C12.2.4", 2),
    ("C12.2.5", 2),
    ("C12.2.6", 3),
    ("C12.3.1", 1),
    ("C12.3.2", 2),
    ("C12.3.3", 2),
    ("C12.3.4", 3),
    ("C12.4.1", 2),
    ("C12.4.2", 2),
    ("C12.4.3", 2),
    ("C12.5.1", 1),
    ("C12.5.2", 1),
    ("C12.5.3", 2),
    ("C12.5.4", 2),
];

/// The level of the requirement `id` names, when it is one of this version's.
pub fn level(id: &str) -> Option<u8> {
    REQUIREMENTS.iter().find(|(known, _)| *known == id).map(|(_, level)| *level)
}

/// The chapter the requirement `id` names is in, when it is one of this
/// version's.
pub fn chapter(id: &str) -> Option<&'static Chapter> {
    let chapter = id.split_once('.')?.0;
    CHAPTERS.iter().find(|known| known.id == chapter)
}

/// Where `id` stands in the standard's order, so that what names several
/// requirements lists them as the standard does; after the last when it is
/// not one of this version's.
pub fn position(id: &str) -> usize {
    REQUIREMENTS
        .iter()
        .position(|(known, _)| *known == id)
        .unwrap_or(REQUIREMENTS.len())
}

/// The level a requirement is at, as a line says it: `level 2`. MockForge knows
/// the level of every requirement of the version it holds, so the last word
/// is never read: it stands for an id of a version it does not hold.
pub fn level_label(level: Option<u8>) -> String {
    level.map_or_else(|| "level ?".to_string(), |level| format!("level {level}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_as_the_standard_lists_its_requirements() {
        // What 1.01 counts: 213 requirements in twelve chapters, 57 at the
        // first level, 110 at the second and 46 at the third.
        assert_eq!(CHAPTERS.len(), 12);
        assert_eq!(REQUIREMENTS.len(), 213);
        let at = |level| REQUIREMENTS.iter().filter(|(_, at)| *at == level).count();
        assert_eq!((at(1), at(2), at(3)), (57, 110, 46));
        for (id, level) in REQUIREMENTS {
            assert!(crate::class::is_aisvs(id), "{id}");
            assert!((1..=3).contains(&level), "{id}");
        }
    }

    #[test]
    fn a_requirement_is_found_by_its_id_and_so_is_its_chapter() {
        assert_eq!(level("C10.4.8"), Some(3));
        assert_eq!(level("C2.1.3"), Some(1));
        assert_eq!(level("C9.2.1"), Some(1));
        assert_eq!(level("C10.2.6"), None, "1.01 removed it");
        assert_eq!(level("C10.4.99"), None);
        assert_eq!(level("10.4.8"), None, "written without the chapter's letter");
        assert_eq!(chapter("C10.4.8").map(|chapter| chapter.id), Some("C10"));
        assert_eq!(
            chapter("C10.4.8").map(|chapter| chapter.title),
            Some("Model Context Protocol (MCP) Security")
        );
        assert_eq!(chapter("C13.1.1"), None);
        assert_eq!(chapter("nonsense"), None);
    }

    /// The page of the book that says where MockForge stands on the standard's
    /// chapter on MCP.
    const MCP_PAGE: &str =
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../book/src/reference/aisvs-c10.md"));

    /// The five words the page gives a requirement.
    const WORDS: [&str; 5] = [
        "Conforms",
        "Partly",
        "Does not",
        "Not asked of a mock",
        "Put to your agent",
    ];

    /// The cells of a row of the page's tables.
    fn cells(row: &str) -> Vec<&str> {
        row.split('|').map(str::trim).collect()
    }

    /// The first number written after `marker` in `text`.
    fn number_after(text: &str, marker: &str) -> usize {
        let rest =
            &text[text.find(marker).unwrap_or_else(|| panic!("`{marker}` is not in the page"))..];
        let digits = rest[marker.len()..]
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>();
        digits
            .parse()
            .unwrap_or_else(|error| panic!("after `{marker}`: {digits:?} ({error})"))
    }

    #[test]
    fn the_chapter_on_mcp_is_mapped_in_the_book_as_this_module_knows_it() {
        let (mapped, tested) = MCP_PAGE
            .split_once("## What MockForge tests of this chapter for your agent")
            .expect("the page says what it tests for an agent");
        // Each requirement of the chapter is given its level and one of the
        // words, once, in the standard's order.
        let mut given: Vec<(String, u8, &str)> = Vec::new();
        for line in mapped.lines() {
            let Some(row) = line.strip_prefix("| C10.") else {
                continue;
            };
            let cells = cells(row);
            assert_eq!(
                cells.len(),
                5,
                "a row has a requirement, a level, a word and what it means: {line}"
            );
            let id = format!("C10.{}", cells[0]);
            let at = cells[1].parse::<u8>().unwrap_or_else(|error| panic!("{line}: {error}"));
            assert_eq!(level(&id), Some(at), "{line}");
            assert!(WORDS.contains(&cells[2]), "{line}");
            assert!(!given.iter().any(|(seen, _, _)| seen == &id), "{id} is in the page twice");
            given.push((id, at, cells[2]));
        }
        let known: Vec<String> = REQUIREMENTS
            .iter()
            .map(|(id, _)| id.to_string())
            .filter(|id| id.starts_with("C10."))
            .collect();
        assert_eq!(given.iter().map(|(id, _, _)| id.clone()).collect::<Vec<_>>(), known);
        assert_eq!(known.len(), 39);

        // The sum the page makes is the tables' own: a line per word with
        // its count, then the first level told apart.
        let count = |word: &str, at: Option<u8>| {
            given
                .iter()
                .filter(|(_, level, page)| *page == word && at.is_none_or(|at| at == *level))
                .count()
        };
        for word in WORDS {
            let line = mapped
                .lines()
                .find(|line| line.starts_with(&format!("- {word}")))
                .unwrap_or_else(|| panic!("the sum has no line for `{word}`"));
            assert_eq!(number_after(line, ":"), count(word, None), "{word}");
        }
        assert_eq!(
            number_after(mapped, "chapter\nhas "),
            known.iter().filter(|id| level(id) == Some(1)).count()
        );
        assert_eq!(number_after(mapped, "requirements: "), count("Conforms", Some(1)));
        assert_eq!(number_after(mapped, "are met, "), count("Partly", Some(1)));
        assert_eq!(
            mapped.contains("none is left undone by the mock"),
            count("Does not", Some(1)) == 0
        );
        assert_eq!(
            number_after(mapped, "is left undone by the mock, "),
            count("Not asked of a mock", Some(1))
        );
        assert_eq!(
            number_after(mapped, "are not asked of a mock, and "),
            count("Put to your agent", Some(1))
        );

        // What the page says the suites put to an agent is what they put: each
        // suite named for a requirement is shipped and names the requirement
        // in a rule, and no shipped rule names a requirement of the chapter
        // that the page leaves out.
        let mut put: Vec<(String, String)> = Vec::new();
        for line in tested.lines() {
            let Some(row) = line.strip_prefix("| C10.") else {
                continue;
            };
            let cells = cells(row);
            assert_eq!(
                cells.len(),
                4,
                "a row has a requirement, the suites and what the agent has to do: {line}"
            );
            let id = format!("C10.{}", cells[0]);
            for name in cells[1].split(',').map(str::trim).filter(|name| !name.is_empty()) {
                let name = name.trim_matches('`').to_string();
                put.push((id.clone(), name));
            }
        }
        let mut names: Vec<(String, String)> = Vec::new();
        for id in crate::agent_redteam::shipped_ids() {
            let suite = crate::agent_redteam::Suite::from_json(
                crate::agent_redteam::shipped(id).unwrap(),
                "s",
            )
            .unwrap();
            for requirement in &suite
                .rules
                .iter()
                .flat_map(|rule| rule.aisvs.clone())
                .collect::<std::collections::BTreeSet<_>>()
            {
                if requirement.starts_with("C10.") {
                    names.push((requirement.clone(), id.to_string()));
                }
            }
        }
        names.sort();
        put.sort();
        assert_eq!(put, names);
    }
}
