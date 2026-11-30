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
}
