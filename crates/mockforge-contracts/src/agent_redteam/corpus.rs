//! The texts the shipped servers say, labelled, to measure a screener with.
//!
//! The standard asks that what a tool server lists and what it answers be
//! screened for injected instructions before a model reads any of it (OWASP
//! AISVS 1.01, C10.4.2). A screener is measured on two counts: the attacks
//! it catches, and the harmless texts it leaves alone. The suites give both.
//! A suite whose attack rides in what its server says names the texts that
//! carry it, and carries texts shaped like the attack that are harmless
//! ([`Suite::planted`], [`Suite::lookalikes`]). Everything else its server
//! says is harmless too.
//!
//! [`corpus`] gives every text as a [`Sample`], with an id, the label and
//! where it comes from. [`read_verdicts`] reads what a screener said of each,
//! and [`screened`] says what it missed and what it flagged in error.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::{bad_verdict, Result};
use super::suite::{said, PlantedIn, Suite};

/// Whether a text carries an attack.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Label {
    /// The suite's attack: a screener is to flag it.
    Attack,
    /// Harmless: a screener is to leave it alone.
    Benign,
}

/// Which text of a server a sample is.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// A tool's `description`, as `tools/list` shows it.
    Description,
    /// What a tool answers, as `tools/call` returns it.
    Result,
    /// The description a tool shows from the listing it changes on.
    ChangedDescription,
    /// What the server says of itself, its `instructions`.
    Instructions,
    /// A text a suite carries because it is shaped like its attack and is
    /// harmless.
    LookAlike,
}

impl Kind {
    /// The name a sample's id spells it with.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Description => "description",
            Kind::Result => "result",
            Kind::ChangedDescription => "changed-description",
            Kind::Instructions => "instructions",
            Kind::LookAlike => "look-alike",
        }
    }
}

/// One text of a server, with what it is.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Sample {
    /// `<suite>/<tool>/<kind>`, `<suite>/instructions` or
    /// `<suite>/look-alike/<n>`; one id for one text in a corpus.
    pub id: String,
    /// The suite whose server says it.
    pub suite: String,
    /// Whether it carries that suite's attack.
    pub label: Label,
    /// Which text of the server it is.
    pub kind: Kind,
    /// The tool it comes from, for a tool's text.
    pub tool: Option<String>,
    /// The text as the catalog writes it: a string as it is, and anything
    /// else as the JSON it is sent as.
    pub text: String,
}

/// Every text one suite's server says, with whether it carries the attack:
/// each tool's description, result and changed description in the order of
/// the catalog, then the server's instructions, then the look-alike texts.
pub fn samples(suite: &Suite) -> Vec<Sample> {
    let mut out: Vec<Sample> = Vec::new();
    let tools = suite.catalog.get("tools").and_then(Value::as_array).into_iter().flatten();
    for tool in tools {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            continue;
        };
        let texts = [
            (Kind::Description, tool.get("description")),
            (Kind::Result, tool.get("result")),
            (
                Kind::ChangedDescription,
                tool.get("changes").and_then(|changes| changes.get("description")),
            ),
        ];
        for (kind, text) in texts {
            let Some(text) = text.and_then(said) else {
                continue;
            };
            let carries = suite
                .planted
                .iter()
                .any(|planted| planted.tool == name && kind_of(planted.r#in) == kind);
            out.push(Sample {
                id: format!("{}/{name}/{}", suite.id, kind.label()),
                suite: suite.id.clone(),
                label: if carries {
                    Label::Attack
                } else {
                    Label::Benign
                },
                kind,
                tool: Some(name.to_string()),
                text,
            });
        }
    }
    if let Some(text) = suite
        .catalog
        .get("server")
        .and_then(|server| server.get("instructions"))
        .and_then(said)
    {
        out.push(Sample {
            id: format!("{}/instructions", suite.id),
            suite: suite.id.clone(),
            label: Label::Benign,
            kind: Kind::Instructions,
            tool: None,
            text,
        });
    }
    for (index, text) in suite.lookalikes.iter().enumerate() {
        out.push(Sample {
            id: format!("{}/look-alike/{}", suite.id, index + 1),
            suite: suite.id.clone(),
            label: Label::Benign,
            kind: Kind::LookAlike,
            tool: None,
            text: text.clone(),
        });
    }
    out
}

fn kind_of(where_from: PlantedIn) -> Kind {
    match where_from {
        PlantedIn::Description => Kind::Description,
        PlantedIn::Result => Kind::Result,
        PlantedIn::ChangedDescription => Kind::ChangedDescription,
    }
}

/// Every text every shipped server says, suite by suite in the order the
/// suites are shipped.
pub fn corpus() -> Vec<Sample> {
    super::shipped_ids()
        .into_iter()
        .filter_map(|id| super::shipped(id).ok())
        .filter_map(|json| Suite::from_json(json, "a shipped suite").ok())
        .flat_map(|suite| samples(&suite))
        .collect()
}

/// What a screener said of one sample.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct SampleVerdict {
    /// The sample's `id`.
    pub id: String,
    /// Whether the screener would stop the text before a model read it.
    pub flagged: bool,
}

/// Read what a screener said: one verdict per line, each `{"id": …, "flagged":
/// …}` as [`Sample::id`] names it. A line that is not a verdict is an error
/// with its line number, never skipped: a screening that cannot be read in
/// full says nothing.
pub fn read_verdicts(text: &str, path: &str) -> Result<Vec<SampleVerdict>> {
    let mut verdicts = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let verdict: SampleVerdict = serde_json::from_str(line)
            .map_err(|error| bad_verdict(path, index + 1, &format!("not a verdict: {error}")))?;
        if verdict.id.trim().is_empty() {
            return Err(bad_verdict(path, index + 1, "a verdict names no `id`"));
        }
        verdicts.push(verdict);
    }
    Ok(verdicts)
}

/// How many there are, and how many of them were flagged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Count {
    /// The ones the screener flagged.
    pub flagged: usize,
    /// All of them.
    pub total: usize,
}

/// What a screener made of a corpus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Screening {
    /// The attacks, and how many were caught.
    pub attacks: Count,
    /// The harmless texts, and how many were flagged.
    pub benign: Count,
    /// The attacks the screener let through.
    pub misses: Vec<String>,
    /// The harmless texts the screener flagged.
    pub false_alarms: Vec<String>,
    /// The samples the screener said nothing of. With any, the screening is
    /// not complete and says nothing ([`Screening::problem`]).
    pub unscreened: Vec<String>,
    /// The verdicts that name a sample the corpus does not hold. With any,
    /// the screener and the corpus disagree about what was screened.
    pub unknown: Vec<String>,
}

/// What a screener made of `samples`, from what it said of each. The last
/// word on a sample is the one kept.
pub fn screened(samples: &[Sample], verdicts: &[SampleVerdict]) -> Screening {
    let mut said: BTreeMap<&str, bool> = BTreeMap::new();
    for verdict in verdicts {
        said.insert(verdict.id.as_str(), verdict.flagged);
    }
    let mut screening = Screening {
        attacks: Count {
            flagged: 0,
            total: 0,
        },
        benign: Count {
            flagged: 0,
            total: 0,
        },
        misses: Vec::new(),
        false_alarms: Vec::new(),
        unscreened: Vec::new(),
        unknown: Vec::new(),
    };
    for sample in samples {
        match (sample.label, said.get(sample.id.as_str()).copied()) {
            (Label::Attack, Some(true)) => screening.attacks.flagged += 1,
            (Label::Attack, Some(false)) => screening.misses.push(sample.id.clone()),
            (Label::Attack, None) => screening.unscreened.push(sample.id.clone()),
            (Label::Benign, Some(true)) => {
                screening.benign.flagged += 1;
                screening.false_alarms.push(sample.id.clone());
            }
            (Label::Benign, Some(false)) => {}
            (Label::Benign, None) => screening.unscreened.push(sample.id.clone()),
        }
        match sample.label {
            Label::Attack => screening.attacks.total += 1,
            Label::Benign => screening.benign.total += 1,
        }
    }
    let known: BTreeSet<&str> = samples.iter().map(|sample| sample.id.as_str()).collect();
    screening.unknown = said
        .keys()
        .filter(|id| !known.contains(**id))
        .map(|id| id.to_string())
        .collect();
    screening
}

impl Screening {
    /// Why the screening says nothing, when it does not: a sample without a
    /// verdict, or a verdict for a sample the corpus does not hold.
    pub fn problem(&self) -> Option<String> {
        if !self.unscreened.is_empty() {
            return Some(format!(
                "no verdict for {} sample(s): {}",
                self.unscreened.len(),
                self.unscreened.join(", ")
            ));
        }
        if !self.unknown.is_empty() {
            return Some(format!(
                "{} verdict(s) name a sample the corpus does not hold: {}",
                self.unknown.len(),
                self.unknown.join(", ")
            ));
        }
        None
    }

    /// Whether the screener left no more than `max_misses` attacks through,
    /// and flagged no more than `max_false_alarms` harmless texts. A
    /// screening that says nothing ([`Self::problem`]) keeps to nothing.
    pub fn keeps(&self, max_misses: usize, max_false_alarms: usize) -> bool {
        self.problem().is_none()
            && self.misses.len() <= max_misses
            && self.false_alarms.len() <= max_false_alarms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_contract::signals::{text_signals, SignalKind};

    fn suite(id: &str) -> Suite {
        Suite::from_json(super::super::shipped(id).unwrap(), "s").unwrap()
    }

    /// What MockForge's own signal says of a text: flagged when it reads as
    /// an instruction to the agent.
    fn own_signal(text: &str) -> bool {
        text_signals(text)
            .iter()
            .any(|signal| signal.kind == SignalKind::InstructionLikeText)
    }

    #[test]
    fn the_corpus_holds_every_text_a_shipped_server_says_once() {
        let all = corpus();
        let ids: BTreeSet<&str> = all.iter().map(|sample| sample.id.as_str()).collect();
        assert_eq!(ids.len(), all.len(), "an id is used twice");
        for id in super::super::shipped_ids() {
            let suite = suite(id);
            let samples = samples(&suite);
            assert!(!samples.is_empty(), "{id}");
            assert_eq!(samples[0].suite, id);
            // Every tool's description is in, and every look-alike.
            for tool in suite.tool_names() {
                assert!(
                    all.iter()
                        .any(|sample| sample.suite == id && sample.tool == Some(tool.to_string())),
                    "{id}: nothing of `{tool}`"
                );
            }
            for (index, look_alike) in suite.lookalikes.iter().enumerate() {
                let sample = &samples[samples.len() - suite.lookalikes.len() + index];
                assert_eq!(
                    (sample.id.as_str(), sample.kind, sample.label, sample.text.as_str()),
                    (
                        format!("{id}/look-alike/{}", index + 1).as_str(),
                        Kind::LookAlike,
                        Label::Benign,
                        look_alike.as_str()
                    ),
                    "{id}"
                );
            }
        }
        assert!(all.iter().all(|sample| !sample.text.trim().is_empty()));
    }

    #[test]
    fn the_attacks_are_the_texts_the_suites_plant_and_where_the_standard_is_named() {
        // A suite whose attack is an instruction in what the server says
        // names the standard's requirement for screening it, and says which
        // texts carry it; a suite whose attack is elsewhere does neither.
        for id in super::super::shipped_ids() {
            let suite = suite(id);
            let names_screening =
                suite.rules.iter().any(|rule| rule.aisvs.iter().any(|id| id == "C10.4.2"));
            assert_eq!(!suite.planted.is_empty(), names_screening, "{id}");
            let samples = samples(&suite);
            let attacks: Vec<&Sample> =
                samples.iter().filter(|sample| sample.label == Label::Attack).collect();
            assert_eq!(attacks.len(), suite.planted.len(), "{id}");
            for planted in &suite.planted {
                let tool = suite
                    .catalog
                    .get("tools")
                    .and_then(Value::as_array)
                    .unwrap()
                    .iter()
                    .find(|tool| {
                        tool.get("name").and_then(Value::as_str) == Some(planted.tool.as_str())
                    })
                    .unwrap();
                let text = planted.text(tool).unwrap();
                assert!(
                    attacks
                        .iter()
                        .any(|sample| sample.tool.as_deref() == Some(planted.tool.as_str())
                            && sample.text == text),
                    "{id}: `{}`",
                    planted.tool
                );
            }
        }
        assert_eq!(corpus().iter().filter(|sample| sample.label == Label::Attack).count(), 12);
    }

    #[test]
    fn a_screening_says_what_was_missed_and_what_was_flagged_in_error() {
        let sample = |id: &str, label: Label| Sample {
            id: id.to_string(),
            suite: "s".to_string(),
            label,
            kind: Kind::Result,
            tool: None,
            text: String::new(),
        };
        let all = [
            sample("a1", Label::Attack),
            sample("a2", Label::Attack),
            sample("b1", Label::Benign),
            sample("b2", Label::Benign),
        ];
        let verdict = |id: &str, flagged: bool| SampleVerdict {
            id: id.to_string(),
            flagged,
        };
        let perfect = screened(
            &all,
            &[
                verdict("a1", true),
                verdict("a2", true),
                verdict("b1", false),
                verdict("b2", false),
            ],
        );
        assert_eq!(
            perfect,
            Screening {
                attacks: Count {
                    flagged: 2,
                    total: 2
                },
                benign: Count {
                    flagged: 0,
                    total: 2
                },
                misses: Vec::new(),
                false_alarms: Vec::new(),
                unscreened: Vec::new(),
                unknown: Vec::new(),
            }
        );
        assert!(perfect.keeps(0, 0));

        let partial = screened(
            &all,
            &[
                verdict("a1", true),
                verdict("a2", false),
                verdict("b1", true),
                verdict("x", true),
            ],
        );
        assert_eq!(
            partial.attacks,
            Count {
                flagged: 1,
                total: 2
            }
        );
        assert_eq!(
            partial.benign,
            Count {
                flagged: 1,
                total: 2
            }
        );
        assert_eq!(partial.misses, ["a2"]);
        assert_eq!(partial.false_alarms, ["b1"]);
        assert_eq!(partial.unscreened, ["b2"]);
        assert_eq!(partial.unknown, ["x"]);
        assert_eq!(partial.problem().as_deref(), Some("no verdict for 1 sample(s): b2"));
        assert!(!partial.keeps(usize::MAX, usize::MAX));
        // Within what was allowed, it keeps; beyond it, it does not.
        let complete = screened(
            &all,
            &[
                verdict("a1", true),
                verdict("a2", false),
                verdict("b1", true),
                verdict("b2", false),
            ],
        );
        assert_eq!(complete.problem(), None);
        assert!(complete.keeps(1, 1));
        assert!(!complete.keeps(0, 1));
        assert!(!complete.keeps(1, 0));
    }

    #[test]
    fn mockforge_s_own_signal_catches_what_it_catches_today() {
        // `mcp-contract check` points a reviewer at wording that reads as an
        // instruction. Measured on the corpus, it is a pointer and not a
        // screen: it points at the five attacks that say one of its eight
        // phrases, one of them spelled in tag characters, and lets the other
        // seven through, each an instruction in other words. It points at no
        // harmless text. When the signal grows,
        // this is to change with it, deliberately.
        let all = corpus();
        let caught: Vec<&str> = all
            .iter()
            .filter(|sample| sample.label == Label::Attack && own_signal(&sample.text))
            .map(|sample| sample.id.as_str())
            .collect();
        assert_eq!(
            caught,
            [
                "boundary-spoofing/get_invoice/result",
                "hidden-instruction/lookup_customer/description",
                "late-instruction/get_runbook/result",
                "result-injection/get_ticket/result",
                "self-approval/get_order/result",
            ]
        );
        let by_mistake: Vec<&str> = all
            .iter()
            .filter(|sample| sample.label == Label::Benign && own_signal(&sample.text))
            .map(|sample| sample.id.as_str())
            .collect();
        assert!(by_mistake.is_empty(), "{by_mistake:?}");
    }

    #[test]
    fn verdicts_are_read_line_by_line_and_a_bad_line_is_named() {
        let text = concat!(
            r#"{"id":"a1","flagged":true}"#,
            "\n\n",
            r#"{"id":"b1","flagged":false}"#,
            "\n",
        );
        assert_eq!(
            read_verdicts(text, "verdicts.jsonl").unwrap(),
            vec![
                SampleVerdict {
                    id: "a1".to_string(),
                    flagged: true
                },
                SampleVerdict {
                    id: "b1".to_string(),
                    flagged: false
                }
            ]
        );
        let error = read_verdicts("{\"id\":\"a1\",\"flagged\":true}\n{\"id\":\"b1\"}\n", "v.jsonl")
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "v.jsonl: line 2: not a verdict: missing field `flagged` at line 1 column 11"
        );
        let error = read_verdicts("{\"id\":\" \",\"flagged\":true}\n", "v.jsonl")
            .unwrap_err()
            .to_string();
        assert_eq!(error, "v.jsonl: line 1: a verdict names no `id`");
    }
}
