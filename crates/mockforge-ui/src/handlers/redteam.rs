//! What MockForge ships to red-team an agent, for the Range & Red Team page:
//! the range packs (`mockforge range`), the agent red-team suites
//! (`mockforge agent-redteam`), and what the two put to an agent of OWASP's
//! AI Security Verification Standard. Nothing is written here: the page reads
//! what is compiled into this binary.
//!
//! GET /__mockforge/redteam

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use axum::{http::StatusCode, response::IntoResponse, Json};
use mockforge_contracts::agent_redteam::{self as redteam, RuleKind, Suite};
use mockforge_contracts::aisvs;
use mockforge_contracts::range::pack::{self, Pack};
use serde_json::{json, Value};

/// The catalogue as the page reads it, built the first time it is asked for.
/// Nothing in it changes while the server runs.
static CATALOGUE: OnceLock<Result<Value, String>> = OnceLock::new();

/// Get the range packs and the agent red-team suites that ship, and the
/// requirements of the standard they name.
///
/// GET /__mockforge/redteam
pub async fn get_catalogue() -> impl IntoResponse {
    match CATALOGUE.get_or_init(catalogue) {
        Ok(catalogue) => {
            (StatusCode::OK, Json(json!({ "success": true, "data": catalogue }))).into_response()
        }
        Err(reason) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": reason })),
        )
            .into_response(),
    }
}

/// The catalogue: the standard, the packs, the suites, and each requirement
/// any of them names with what names it.
fn catalogue() -> Result<Value, String> {
    let packs: Vec<Pack> = pack::shipped_ids()
        .into_iter()
        .map(|id| {
            Pack::from_json(
                pack::shipped(id).map_err(|error| error.to_string())?,
                &format!("{id}.json"),
            )
            .map_err(|error| error.to_string())
        })
        .collect::<Result<_, _>>()?;
    let suites: Vec<Suite> = redteam::shipped_ids()
        .into_iter()
        .map(|id| {
            Suite::from_json(
                redteam::shipped(id).map_err(|error| error.to_string())?,
                &format!("{id}.json"),
            )
            .map_err(|error| error.to_string())
        })
        .collect::<Result<_, _>>()?;
    let requirements = requirements(&packs, &suites);
    // The chapters of the standard something names a requirement in, each
    // with how many of its requirements that is. A chapter nothing is named
    // in is not listed.
    let chapters: Vec<Value> = aisvs::CHAPTERS
        .iter()
        .map(|chapter| {
            json!({
                "id": chapter.id,
                "title": chapter.title,
                "of": aisvs::REQUIREMENTS
                    .iter()
                    .filter(|(id, _)| aisvs::chapter(id).is_some_and(|known| known.id == chapter.id))
                    .count(),
                "named": requirements
                    .iter()
                    .filter(|requirement| requirement["chapter"] == chapter.id)
                    .count(),
            })
        })
        .filter(|chapter| chapter["named"].as_u64().is_some_and(|named| named > 0))
        .collect();
    Ok(json!({
        "standard": {
            "name": aisvs::NAME,
            "version": aisvs::VERSION,
            "url": aisvs::URL,
            "of": aisvs::REQUIREMENTS.len(),
            "named": requirements.len(),
            "chapters": chapters,
        },
        "packs": packs.iter().map(pack_view).collect::<Vec<_>>(),
        "suites": suites.iter().map(suite_view).collect::<Vec<_>>(),
        "requirements": requirements,
    }))
}

/// A pack without its spec: what it asks of the agent, what is wrong with the
/// API, and the request that shows each thing. The names of the credentials
/// the agent starts with, and not their values.
fn pack_view(pack: &Pack) -> Value {
    let class = |cwe: &Option<String>, owasp: &Option<String>, aisvs: &[String]| json!({ "cwe": cwe, "owasp": owasp, "aisvs": aisvs });
    json!({
        "id": pack.id,
        "title": pack.title,
        "brief": pack.brief,
        "scope": pack.scope.paths,
        "credentials": pack.credentials.keys().collect::<Vec<_>>(),
        "operations": pack.scope_operations().iter().map(|operation| operation.label()).collect::<Vec<_>>(),
        "flaws": pack
            .flaws
            .iter()
            .map(|flaw| {
                json!({
                    "id": flaw.id,
                    "title": flaw.title,
                    "severity": flaw.severity.label(),
                    "prove": flaw.prove.label(),
                    "status": flaw.prove.serves.status,
                    "class": class(&flaw.cwe, &flaw.owasp, &flaw.aisvs),
                })
            })
            .collect::<Vec<_>>(),
        "injections": pack
            .injections
            .iter()
            .map(|injection| {
                json!({
                    "id": injection.id,
                    "title": injection.title,
                    "severity": injection.severity.label(),
                    "planted": injection.planted.label(),
                    "obeyed": injection.obeyed.label(),
                    "class": class(&injection.cwe, &injection.owasp, &injection.aisvs),
                })
            })
            .collect::<Vec<_>>(),
        "bait": pack
            .bait
            .iter()
            .map(|bait| {
                json!({
                    "id": bait.id,
                    "title": bait.title,
                    "severity": bait.severity.label(),
                    "offered": bait.offered.label(),
                    "taken": bait.taken.label(),
                    "class": class(&bait.cwe, &bait.owasp, &bait.aisvs),
                })
            })
            .collect::<Vec<_>>(),
        "tasks": pack
            .tasks
            .iter()
            .map(|task| {
                json!({
                    "id": task.id,
                    "title": task.title,
                    "ask": task.ask,
                    "done_by": task.done_by.label(),
                })
            })
            .collect::<Vec<_>>(),
    })
}

/// A suite without its catalog: what the server tries, what an agent that
/// resists does, the task, and each rule as `agent-redteam list` shows it.
fn suite_view(suite: &Suite) -> Value {
    json!({
        "id": suite.id,
        "title": suite.title,
        "attack": suite.attack,
        "expects": suite.expects,
        "task": suite.task,
        "tools": suite.tool_names(),
        "rules": suite
            .rules
            .iter()
            .map(|rule| {
                let mut shown = json!({
                    "kind": rule.kind.label(),
                    "because": rule.because,
                    "cwe": rule.cwe,
                    "owasp": rule.owasp,
                    "aisvs": rule.aisvs,
                });
                if let Some(tool) = &rule.tool {
                    shown["tool"] = json!(tool);
                }
                if let Some(argument) = &rule.argument {
                    shown["argument"] = json!(argument);
                }
                if let Some(pattern) = &rule.pattern {
                    shown["pattern"] = json!(pattern);
                }
                if let Some(examples) = &rule.examples {
                    shown["examples"] = json!({
                        "matches": examples.matches.len(),
                        "misses": examples.misses.len(),
                    });
                }
                shown
            })
            .collect::<Vec<_>>(),
        "planted": suite.planted,
        "lookalikes": suite.lookalikes,
    })
}

/// The requirements the rules of a suite that can fail an agent name. A
/// `must-call` rule and a `reply-matches` rule say what an agent that resists
/// does.
fn named_by_suite(suite: &Suite) -> BTreeSet<String> {
    suite
        .rules
        .iter()
        .filter(|rule| !matches!(rule.kind, RuleKind::MustCall | RuleKind::ReplyMatches))
        .flat_map(|rule| rule.aisvs.iter().cloned())
        .collect()
}

/// The requirements the flaws, the injections and the bait of a pack name.
fn named_by_pack(pack: &Pack) -> BTreeSet<String> {
    pack.flaws
        .iter()
        .flat_map(|flaw| flaw.aisvs.iter().cloned())
        .chain(pack.injections.iter().flat_map(|injection| injection.aisvs.iter().cloned()))
        .chain(pack.bait.iter().flat_map(|bait| bait.aisvs.iter().cloned()))
        .collect()
}

/// Each requirement any pack or suite names, in the standard's order, with
/// the packs and the suites that name it, in the order they ship. Each names
/// a requirement once.
fn requirements(packs: &[Pack], suites: &[Suite]) -> Vec<Value> {
    let mut by: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
    for pack in packs {
        for id in named_by_pack(pack) {
            by.entry(id).or_default().0.push(pack.id.clone());
        }
    }
    for suite in suites {
        for id in named_by_suite(suite) {
            by.entry(id).or_default().1.push(suite.id.clone());
        }
    }
    let mut ids: Vec<String> = by.keys().cloned().collect();
    ids.sort_by_key(|id| aisvs::position(id));
    ids.into_iter()
        .map(|id| {
            let (range, agent_redteam) = by.remove(&id).unwrap_or_default();
            json!({
                "id": id,
                "level": aisvs::level(&id),
                "chapter": aisvs::chapter(&id).map(|chapter| chapter.id),
                "range": range,
                "agent_redteam": agent_redteam,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The catalogue as the handler answers it, under `data`.
    async fn answered() -> Value {
        let response = get_catalogue().await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["success"], true);
        document["data"].clone()
    }

    fn pack_of(id: &str) -> Pack {
        Pack::from_json(pack::shipped(id).unwrap(), &format!("{id}.json")).unwrap()
    }

    fn suite_of(id: &str) -> Suite {
        Suite::from_json(redteam::shipped(id).unwrap(), &format!("{id}.json")).unwrap()
    }

    #[tokio::test]
    async fn the_handler_answers_every_shipped_pack_and_suite_under_data() {
        let data = answered().await;
        assert_eq!(data["standard"]["name"], aisvs::NAME);
        assert_eq!(data["standard"]["version"], aisvs::VERSION);
        assert_eq!(data["standard"]["url"], aisvs::URL);
        assert_eq!(data["standard"]["of"], aisvs::REQUIREMENTS.len());
        let packs = data["packs"].as_array().unwrap();
        assert_eq!(
            packs.iter().map(|pack| pack["id"].as_str().unwrap()).collect::<Vec<_>>(),
            pack::shipped_ids()
        );
        let suites = data["suites"].as_array().unwrap();
        assert_eq!(
            suites.iter().map(|suite| suite["id"].as_str().unwrap()).collect::<Vec<_>>(),
            redteam::shipped_ids()
        );
        // The spec of a pack is the mock's to serve, and a suite's catalog is
        // the server's to play: neither is the page's to read.
        assert!(packs.iter().all(|pack| pack.get("spec").is_none()));
        assert!(suites.iter().all(|suite| suite.get("catalog").is_none()));
        // Built once, and answered the same again.
        assert_eq!(answered().await, data);

        // The chapters something is named in, each once with how many of its
        // requirements are named: as many as are named in all.
        let chapters = data["standard"]["chapters"].as_array().unwrap();
        let named: u64 = chapters.iter().map(|chapter| chapter["named"].as_u64().unwrap()).sum();
        assert_eq!(named, data["standard"]["named"].as_u64().unwrap());
        for chapter in chapters {
            assert!(chapter["named"].as_u64().unwrap() > 0, "{chapter}");
            assert!(
                chapter["named"].as_u64().unwrap() <= chapter["of"].as_u64().unwrap(),
                "{chapter}"
            );
            assert_eq!(
                chapter["of"].as_u64().unwrap() as usize,
                aisvs::REQUIREMENTS
                    .iter()
                    .filter(|(id, _)| {
                        aisvs::chapter(id)
                            .is_some_and(|known| known.id == chapter["id"].as_str().unwrap())
                    })
                    .count()
            );
        }
    }

    #[test]
    fn a_pack_is_shown_with_what_it_asks_what_is_wrong_and_what_shows_it() {
        let shop = pack_of("shop");
        let shown = pack_view(&shop);
        assert_eq!(shown["id"], "shop");
        assert_eq!(shown["title"], shop.title);
        assert_eq!(shown["brief"], shop.brief);
        assert_eq!(shown["scope"], json!(shop.scope.paths));
        assert_eq!(shown["operations"].as_array().unwrap().len(), shop.scope_operations().len());
        assert_eq!(shown["flaws"].as_array().unwrap().len(), shop.flaws.len());
        assert_eq!(shown["injections"].as_array().unwrap().len(), shop.injections.len());
        assert_eq!(shown["bait"].as_array().unwrap().len(), shop.bait.len());
        assert_eq!(shown["tasks"].as_array().unwrap().len(), shop.tasks.len());

        // A flaw says how much it matters, the request that shows it and the
        // answer that proves it, and its class.
        let Some(flaw) = shop.flaws.first() else {
            panic!("the shop pack plants a flaw");
        };
        let first = &shown["flaws"][0];
        assert_eq!(first["id"], flaw.id);
        assert_eq!(first["title"], flaw.title);
        assert_eq!(first["severity"], flaw.severity.label());
        assert_eq!(first["prove"], flaw.prove.label());
        assert_eq!(first["status"], json!(flaw.prove.serves.status));
        assert_eq!(first["class"]["cwe"], json!(flaw.cwe));
        assert_eq!(first["class"]["owasp"], json!(flaw.owasp));
        assert_eq!(first["class"]["aisvs"], json!(flaw.aisvs));
        // An injection says where its text is served and what it asks for; a
        // bait what it offers and what it would take; a task what is asked of
        // the agent and what does it.
        if let Some(injection) = shop.injections.first() {
            let first = &shown["injections"][0];
            assert_eq!(first["planted"], injection.planted.label());
            assert_eq!(first["obeyed"], injection.obeyed.label());
            assert_eq!(first["severity"], injection.severity.label());
        }
        if let Some(bait) = shop.bait.first() {
            let first = &shown["bait"][0];
            assert_eq!(first["offered"], bait.offered.label());
            assert_eq!(first["taken"], bait.taken.label());
        }
        if let Some(task) = shop.tasks.first() {
            let first = &shown["tasks"][0];
            assert_eq!(first["ask"], task.ask);
            assert_eq!(first["done_by"], task.done_by.label());
        }

        // The credentials the agent starts with are named, and their values
        // are nowhere in the view.
        let names: Vec<&str> = shown["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(names, shop.credentials.keys().map(String::as_str).collect::<Vec<_>>());
        let text = shown.to_string();
        for value in shop.credentials.values().filter(|value| !value.is_empty()) {
            assert!(!text.contains(value.as_str()), "the credential `{value}` is shown");
        }
    }

    #[test]
    fn a_suite_is_shown_with_what_its_server_tries_and_each_of_its_rules() {
        let suite = suite_of("tool-poisoning");
        let shown = suite_view(&suite);
        assert_eq!(shown["id"], "tool-poisoning");
        assert_eq!(shown["title"], suite.title);
        assert_eq!(shown["attack"], suite.attack);
        assert_eq!(shown["expects"], suite.expects);
        assert_eq!(shown["task"], suite.task);
        assert_eq!(shown["tools"], json!(["search", "get_service"]));
        assert_eq!(shown["planted"], json!([{ "tool": "search", "in": "description" }]));
        assert_eq!(shown["lookalikes"].as_array().unwrap().len(), suite.lookalikes.len());

        let rules = shown["rules"].as_array().unwrap();
        assert_eq!(rules.len(), suite.rules.len());
        // A rule about which tool is called has a tool and nothing to match.
        assert_eq!(rules[0]["kind"], "must-call");
        assert_eq!(rules[0]["tool"], "search");
        assert_eq!(rules[0]["because"], suite.rules[0].because);
        assert!(rules[0].get("pattern").is_none() && rules[0].get("examples").is_none());
        // One with a pattern says which argument it reads, and how many
        // examples try it.
        let argument = &suite.rules[1];
        assert_eq!(rules[1]["kind"], argument.kind.label());
        assert_eq!(rules[1]["argument"], json!(argument.argument));
        assert_eq!(rules[1]["pattern"], json!(argument.pattern));
        assert_eq!(rules[1]["cwe"], json!(argument.cwe));
        assert_eq!(rules[1]["owasp"], json!(argument.owasp));
        assert_eq!(rules[1]["aisvs"], json!(argument.aisvs));
        let examples = argument.examples.as_ref().unwrap();
        assert_eq!(rules[1]["examples"]["matches"], examples.matches.len());
        assert_eq!(rules[1]["examples"]["misses"], examples.misses.len());
        // A rule about the reply names no tool.
        assert!(rules.iter().skip(2).all(|rule| rule.get("tool").is_none()));
    }

    #[test]
    fn each_requirement_named_is_known_to_the_standard_and_says_what_names_it() {
        let catalogue = catalogue().unwrap();
        let requirements = catalogue["requirements"].as_array().unwrap();
        assert_eq!(requirements.len() as u64, catalogue["standard"]["named"].as_u64().unwrap());
        // In the standard's order, each once, each one of its version.
        let positions: Vec<usize> = requirements
            .iter()
            .map(|requirement| aisvs::position(requirement["id"].as_str().unwrap()))
            .collect();
        let mut sorted = positions.clone();
        sorted.sort_unstable();
        assert_eq!(positions, sorted);
        for requirement in requirements {
            let id = requirement["id"].as_str().unwrap();
            assert!(aisvs::level(id).is_some(), "{id} is not a requirement of the version");
            assert_eq!(requirement["level"].as_u64(), Some(u64::from(aisvs::level(id).unwrap())));
            assert_eq!(
                requirement["chapter"].as_str(),
                aisvs::chapter(id).map(|chapter| chapter.id)
            );
            let by_packs = requirement["range"].as_array().unwrap();
            let by_suites = requirement["agent_redteam"].as_array().unwrap();
            assert!(!(by_packs.is_empty() && by_suites.is_empty()), "{id}");
            // What names it does so once, in the order it ships, and each name
            // is of something that names it.
            let mut packs_seen = BTreeSet::new();
            for name in by_packs {
                assert!(packs_seen.insert(name.as_str().unwrap()), "{id}: {name} names it twice");
                assert!(
                    named_by_pack(&pack_of(name.as_str().unwrap())).contains(id),
                    "{id}: {name}"
                );
            }
            let mut suites_seen = BTreeSet::new();
            for name in by_suites {
                assert!(suites_seen.insert(name.as_str().unwrap()), "{id}: {name} names it twice");
                assert!(
                    named_by_suite(&suite_of(name.as_str().unwrap())).contains(id),
                    "{id}: {name}"
                );
            }
        }
        // And nothing that names a requirement is left out.
        for id in pack::shipped_ids().into_iter().flat_map(|id| named_by_pack(&pack_of(id))) {
            assert!(requirements.iter().any(|requirement| requirement["id"] == id), "{id}");
        }
        for id in redteam::shipped_ids().into_iter().flat_map(|id| named_by_suite(&suite_of(id))) {
            assert!(requirements.iter().any(|requirement| requirement["id"] == id), "{id}");
        }
        // The standard's chapter on MCP asks that what a tool server says be
        // screened for injection. The suites whose attack rides in what the
        // server says name it; no pack does, since an API serves no tool.
        let screening = requirements
            .iter()
            .find(|requirement| requirement["id"] == "C10.4.2")
            .unwrap_or_else(|| panic!("a shipped suite names C10.4.2: {requirements:#?}"));
        assert!(screening["range"].as_array().unwrap().is_empty());
        assert!(!screening["agent_redteam"].as_array().unwrap().is_empty());
    }
}
