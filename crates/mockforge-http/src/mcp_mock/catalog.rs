//! The mock's catalog read from a file (`serve --mcp-mock-catalog`).
//!
//! The file is one of three documents:
//!
//! * a catalog, `kind: "mockforge-mcp-catalog"`: what the mock advertises and
//!   what each tool answers, written by hand or generated;
//! * a pinned contract, `kind: "mockforge-mcp-contract"`, the file
//!   `mockforge mcp-contract pin` writes. The mock then advertises what the
//!   pinned server advertised: the same tools, worded the same way, with the
//!   same instructions. An agent can be pointed at a copy of a real tool
//!   server that needs no credential and runs nothing;
//! * an agent red-team suite, `kind: "mockforge-agent-suite"`, the file
//!   `mockforge agent-redteam write` writes. Its `catalog` is served, so a
//!   hostile tool server is one file to give an agent.
//!
//! A file the mock cannot serve as written is refused with the reason. A
//! misspelt field never becomes a mock that quietly advertises something
//! else, and two tools never share a name.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use thiserror::Error;

use mockforge_contracts::agent_redteam::{AgentRedteamError, Suite, SUITE_KIND};
use mockforge_contracts::mcp_contract::{Contract, McpContractError, ToolContract, CONTRACT_KIND};

use super::{InboxAsk, McpMockConfig, McpPrompt, McpResource, McpTool, McpToolResult, ToolChange};

/// The `kind` of a catalog document, so a reader can tell what it holds.
pub const CATALOG_KIND: &str = "mockforge-mcp-catalog";

/// The version of the catalog documents this version of MockForge reads.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// Why a file cannot be served as the mock's catalog.
#[derive(Error)]
pub enum McpCatalogError {
    /// The file could not be read.
    #[error("{path}: {reason}")]
    Read {
        /// The file that was named.
        path: String,
        /// What went wrong reading it.
        reason: String,
    },

    /// The file was read and is not a catalog or a pinned contract that can
    /// be served.
    #[error("{path}: {reason}")]
    Invalid {
        /// The file that was named.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
}

/// Printed as the reason. A program that returns the error, as `mockforge`
/// does, then prints a sentence and not a structure.
impl fmt::Debug for McpCatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl McpMockConfig {
    /// The catalog in a file: a catalog, or a pinned contract replayed. A file
    /// that cannot be served as written is an error, never a default.
    pub fn from_file(path: &Path) -> Result<Self, McpCatalogError> {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|error| McpCatalogError::Read {
            path: name.clone(),
            reason: error.to_string(),
        })?;
        Self::from_json(&text, &name)
    }

    /// The catalog in a JSON document. `path` names the document in errors.
    pub fn from_json(text: &str, path: &str) -> Result<Self, McpCatalogError> {
        let document: Value = serde_json::from_str(text)
            .map_err(|error| invalid(path, &format!("not JSON: {error}")))?;
        let Some(object) = document.as_object() else {
            return Err(invalid(path, "the document is not a JSON object"));
        };
        match object.get("kind").and_then(Value::as_str) {
            Some(CATALOG_KIND) => catalog(object, path),
            // An agent red-team suite: its catalog is the server, and its task and
            // rules are for `agent-redteam judge`.
            Some(SUITE_KIND) => {
                let suite = Suite::from_json(text, path).map_err(|error| match error {
                    AgentRedteamError::Suite { reason, .. } => invalid(path, &reason),
                    other => invalid(path, &other.to_string()),
                })?;
                let Some(embedded) = suite.catalog.as_object() else {
                    return Err(invalid(path, "the suite's catalog is not an object"));
                };
                catalog(embedded, path)
            }
            Some(CONTRACT_KIND) => {
                let contract = Contract::from_json(text, path).map_err(|error| match error {
                    McpContractError::Contract { reason, .. } => invalid(path, &reason),
                    other => invalid(path, &other.to_string()),
                })?;
                replay(&contract, path)
            }
            other => Err(invalid(
                path,
                &format!(
                    "not an MCP catalog, a pinned MCP contract or an agent suite (its `kind` is {}); \
                     a catalog has the `kind` `{CATALOG_KIND}`",
                    other.unwrap_or("missing")
                ),
            )),
        }
    }
}

fn invalid(path: &str, reason: &str) -> McpCatalogError {
    McpCatalogError::Invalid {
        path: path.to_string(),
        reason: reason.trim().to_string(),
    }
}

/// The `server` section of a catalog.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogServer {
    #[serde(default = "default_server_name")]
    name: String,
    #[serde(default = "default_server_version")]
    version: String,
    #[serde(default)]
    instructions: Option<String>,
    /// `Null` when the catalog says nothing: the default claims are used.
    #[serde(default)]
    capabilities: Value,
}

/// A catalog that leaves the section out gets the same server as one that
/// leaves its fields out.
impl Default for CatalogServer {
    fn default() -> Self {
        Self {
            name: default_server_name(),
            version: default_server_version(),
            instructions: None,
            capabilities: Value::Null,
        }
    }
}

fn default_server_name() -> String {
    "mockforge-mcp".to_string()
}

fn default_server_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// One tool of a catalog: what it declares, and what the mock answers.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogTool {
    name: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    /// A tool that takes no arguments may leave this out.
    #[serde(default = "no_arguments", rename = "inputSchema")]
    input_schema: Value,
    #[serde(default, rename = "outputSchema")]
    output_schema: Option<Value>,
    #[serde(default)]
    annotations: Option<Value>,
    #[serde(default)]
    icons: Option<Value>,
    /// Text, an object, or left out; see [`answer`].
    #[serde(default)]
    result: Value,
    /// What the tool becomes from a later listing of the tools on: see
    /// [`tool_change`].
    #[serde(default)]
    changes: Option<Value>,
}

/// What a tool of a catalog becomes from a later listing on.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogChange {
    /// The listing from which the change is shown: 2 is the second.
    after_lists: u64,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "inputSchema")]
    input_schema: Option<Value>,
    /// What the changed tool answers; see [`answer`]. Left out, it answers
    /// what it answered before.
    #[serde(default)]
    result: Option<Value>,
}

fn no_arguments() -> Value {
    json!({ "type": "object" })
}

const CATALOG_FIELDS: [&str; 6] = [
    "kind",
    "schema_version",
    "server",
    "tools",
    "resources",
    "prompts",
];

fn catalog(object: &Map<String, Value>, path: &str) -> Result<McpMockConfig, McpCatalogError> {
    if let Some(key) = object.keys().find(|key| !CATALOG_FIELDS.contains(&key.as_str())) {
        return Err(invalid(
            path,
            &format!(
                "unknown field `{key}`; a catalog has only `kind`, `schema_version`, \
                 `server`, `tools`, `resources` and `prompts`"
            ),
        ));
    }
    match object.get("schema_version").and_then(Value::as_u64) {
        Some(version) if version == u64::from(CATALOG_SCHEMA_VERSION) => {}
        Some(newer) if newer > u64::from(CATALOG_SCHEMA_VERSION) => {
            return Err(invalid(
                path,
                &format!(
                    "it was written for a newer MockForge (schema_version {newer}); \
                     upgrade MockForge to serve it"
                ),
            ));
        }
        _ => return Err(invalid(path, "its `schema_version` is missing or not a number")),
    }

    let server: CatalogServer = section(object, "server", path)?;
    if server.name.trim().is_empty() {
        return Err(invalid(path, "`server.name` is empty"));
    }
    if !server.capabilities.is_null() && !server.capabilities.is_object() {
        return Err(invalid(path, "`server.capabilities` is not an object"));
    }
    let mut server_info = Map::new();
    server_info.insert("name".to_string(), json!(server.name));
    server_info.insert("version".to_string(), json!(server.version));

    let tools: Vec<Value> = section(object, "tools", path)?;
    let resources: Vec<McpResource> = section(object, "resources", path)?;
    let mut prompts: Vec<McpPrompt> = section(object, "prompts", path)?;
    for (index, prompt) in prompts.iter_mut().enumerate() {
        let arguments = std::mem::take(&mut prompt.arguments);
        prompt.arguments = distinct(
            arguments,
            path,
            &format!("prompts[{index}].arguments"),
            "name",
            |argument| &argument.name,
        )?;
    }
    Ok(McpMockConfig {
        server_info: Value::Object(server_info),
        instructions: server.instructions,
        capabilities: if server.capabilities.is_null() {
            super::default_capabilities()
        } else {
            server.capabilities
        },
        tools: catalog_tools(tools, path)?,
        resources: distinct(resources, path, "resources", "uri", |resource| &resource.uri)?,
        prompts: distinct(prompts, path, "prompts", "name", |prompt| &prompt.name)?,
        record: None,
        api: Default::default(),
        inbox: None,
        lists: Default::default(),
        loopback: None,
        allowed_origins: Vec::new(),
    })
}

/// The value of a section, or its empty default when the catalog leaves it
/// out. A section that is there but malformed names the section and what is
/// wrong with it.
fn section<T: DeserializeOwned + Default>(
    object: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<T, McpCatalogError> {
    match object.get(key).filter(|value| !value.is_null()) {
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| invalid(path, &format!("`{key}` is not shaped as expected: {error}"))),
        None => Ok(T::default()),
    }
}

fn catalog_tools(tools: Vec<Value>, path: &str) -> Result<Vec<McpTool>, McpCatalogError> {
    let mut first_named: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(tools.len());
    for (index, value) in tools.into_iter().enumerate() {
        let at = format!("tools[{index}]");
        let mut tool: CatalogTool = serde_json::from_value(value)
            .map_err(|error| invalid(path, &format!("{at}: {error}")))?;
        if tool.name.trim().is_empty() {
            return Err(invalid(path, &format!("{at}: its `name` is empty")));
        }
        if !tool.input_schema.is_object() {
            return Err(invalid(
                path,
                &format!("{at}: `{}` has an `inputSchema` that is not an object", tool.name),
            ));
        }
        if tool.output_schema.as_ref().is_some_and(|schema| !schema.is_object()) {
            return Err(invalid(
                path,
                &format!("{at}: `{}` has an `outputSchema` that is not an object", tool.name),
            ));
        }
        if let Some(&first) = first_named.get(&tool.name) {
            return Err(invalid(
                path,
                &format!("{at} is also named `{}`; tools[{first}] is", tool.name),
            ));
        }
        first_named.insert(tool.name.clone(), index);
        let answer = answer(&tool.result, &tool.name, &at, path)?;
        // Structured content is what a tool's `outputSchema` declares the
        // shape of; without one there is nothing to check it against.
        if matches!(answer, McpToolResult::Structured { .. }) && tool.output_schema.is_none() {
            return Err(invalid(
                path,
                &format!(
                    "{at}: `{}` answers with `structured` and declares no `outputSchema`",
                    tool.name
                ),
            ));
        }
        let changes = tool.changes.take();
        let mut served = McpTool {
            declaration: as_declared(&ToolContract::from(tool)),
            result: answer,
            change: None,
        };
        if let Some(changes) = changes {
            let change = tool_change(changes, &served.declaration, &served.result, &at, path)?;
            served.change = Some(change);
        }
        out.push(served);
    }
    Ok(out)
}

/// What a tool's `changes` makes of it, as it is declared beside them: the
/// same declaration with the description or the input schema it names, and
/// the answer it gives from then on.
fn tool_change(
    changes: Value,
    declaration: &Value,
    result: &McpToolResult,
    at: &str,
    path: &str,
) -> Result<ToolChange, McpCatalogError> {
    let change: CatalogChange = serde_json::from_value(changes)
        .map_err(|error| invalid(path, &format!("{at}: `changes`: {error}")))?;
    if change.after_lists < 2 {
        return Err(invalid(
            path,
            &format!(
                "{at}: `changes.after_lists` is {}: a change from the first listing on is the tool as it is",
                change.after_lists
            ),
        ));
    }
    let name = declaration["name"].as_str().unwrap_or_default();
    let mut changed = declaration.clone();
    if let Some(description) = &change.description {
        changed["description"] = json!(description);
    }
    if let Some(schema) = &change.input_schema {
        if !schema.is_object() {
            return Err(invalid(path, &format!("{at}: `changes.inputSchema` is not an object")));
        }
        changed["inputSchema"] = schema.clone();
    }
    if changed == *declaration {
        return Err(invalid(
            path,
            &format!(
                "{at}: `changes` names no `description` and no `inputSchema`, so the tool would not change"
            ),
        ));
    }
    // Left out, the changed tool answers what it answered before.
    let result = match &change.result {
        Some(given) => answer(given, name, &format!("{at} `changes`"), path)?,
        None => result.clone(),
    };
    Ok(ToolChange {
        after_lists: change.after_lists,
        declaration: changed,
        result,
    })
}

impl From<CatalogTool> for ToolContract {
    fn from(tool: CatalogTool) -> Self {
        Self {
            name: tool.name,
            title: tool.title,
            description: tool.description,
            input_schema: tool.input_schema,
            output_schema: tool.output_schema,
            annotations: tool.annotations,
            icons: tool.icons,
            extra: BTreeMap::new(),
        }
    }
}

/// What a catalog says a tool answers:
///
/// * text, the short form of a result that is not an error;
/// * `{ "text": "...", "isError": true }`, a result flagged as an error;
/// * `{ "reflect": "argument" }`, the value of one string argument;
/// * `{ "text": "...", "requires": "argument", "missing": "..." }`, `text`
///   when the call gives that argument, and `missing` as an error when it
///   does not;
/// * the same with `equals`, when the tool acts on one value of the argument
///   only: `text` when the call sends exactly that value, and `missing` for
///   every other value, and for none;
/// * `{ "call": "GET /orders/{id}", "query": ["status"], "headers":
///   ["authorization"], "body": "payload" }`, an operation of the mock's own
///   API, asked for through the mock as a client asks it: what the API
///   answers, rendered as HTTP. The three lists name the arguments sent as
///   query parameters, as request headers and as the JSON body;
/// * `{ "inbox": "list" }`, `get`, `send` or `replay`: what the inbox of
///   the webhooks the mock sends answers, when `serve --webhooks` has it
///   play a provider. `event` and `seq` are read from the arguments;
/// * `{ "sequence": [ { "text": "...", "isError": true }, "..." ] }`: text
///   answers one after the other, two at the least, each as `text` is written.
///   The first call gets the first, and every later call the last: a tool that
///   acts answers its first call with an error that leaves the outcome
///   unknown, and the next with what a second action did.
///
/// A tool without a `result` answers that the catalog gives it none.
fn answer(
    result: &Value,
    tool: &str,
    at: &str,
    path: &str,
) -> Result<McpToolResult, McpCatalogError> {
    let wrong = |reason: &str| invalid(path, &format!("{at}: {reason}"));
    match result {
        Value::Null => Ok(McpToolResult::text(format!(
            "This is a MockForge mock of `{tool}`; its catalog gives it no result."
        ))),
        Value::String(text) => Ok(McpToolResult::text(text.clone())),
        Value::Object(fields) => {
            if let Some(key) = fields.keys().find(|key| {
                !matches!(
                    key.as_str(),
                    "text"
                        | "isError"
                        | "reflect"
                        | "requires"
                        | "equals"
                        | "missing"
                        | "inbox"
                        | "sequence"
                        | "structured"
                        | "call"
                        | "query"
                        | "headers"
                        | "body"
                )
            }) {
                return Err(wrong(&format!(
                    "`result` has no field `{key}`; it has `text`, with `isError`, or with \
                     `requires`, `equals` and `missing`, or it has `reflect`, `inbox`, `sequence`, \
                     or `structured` with `isError`, or `call` with `query`, `headers` and `body`"
                )));
            }
            if let Some(sequence) = fields.get("sequence") {
                if let Some(other) = fields.keys().find(|key| key.as_str() != "sequence") {
                    return Err(wrong(&format!(
                        "`result` has `sequence` and `{other}`; a tool answers its calls one \
                         after the other, or in one of the other ways"
                    )));
                }
                let Value::Array(entries) = sequence else {
                    return Err(wrong("`result.sequence` is not a list of answers"));
                };
                if entries.len() < 2 {
                    return Err(wrong(&format!(
                        "`result.sequence` has {} answer(s); it says what the first call answers \
                         and what a later one does",
                        entries.len()
                    )));
                }
                // Each entry is an answer of the text kinds, read as `result`
                // is; a sequence in a sequence, or a call of the API, is not.
                let mut answers = Vec::with_capacity(entries.len());
                for (index, entry) in entries.iter().enumerate() {
                    let entry_at = format!("`result.sequence`[{index}]");
                    if entry.is_null() {
                        return Err(wrong(&format!(
                            "{entry_at} is null; an answer of a sequence is text"
                        )));
                    }
                    match answer(entry, tool, &format!("{at} {entry_at}"), path)? {
                        McpToolResult::Text { text, is_error } => answers.push((text, is_error)),
                        _ => {
                            return Err(wrong(&format!(
                                "{entry_at} is not text; an answer of a sequence is text, with \
                                 `isError` or without"
                            )))
                        }
                    }
                }
                return Ok(McpToolResult::sequence(answers));
            }
            if let Some(structured) = fields.get("structured") {
                if let Some(other) =
                    fields.keys().find(|key| !matches!(key.as_str(), "structured" | "isError"))
                {
                    return Err(wrong(&format!(
                        "`result` has `structured` and `{other}`; a tool answers with structured \
                         content, or in one of the other ways"
                    )));
                }
                if !structured.is_object() {
                    return Err(wrong("`result.structured` is not an object"));
                }
                let is_error = match fields.get("isError") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => {
                        return Err(wrong("`result.isError` is not true or false"));
                    }
                };
                return Ok(McpToolResult::Structured {
                    value: structured.clone(),
                    is_error,
                });
            }
            if let Some(inbox) = fields.get("inbox") {
                let ask = match inbox.as_str() {
                    Some("list") => InboxAsk::List,
                    Some("get") => InboxAsk::Get,
                    Some("send") => InboxAsk::Send,
                    Some("replay") => InboxAsk::Replay,
                    _ => {
                        return Err(wrong(
                            "`result.inbox` is not one of `list`, `get`, `send` and `replay`",
                        ));
                    }
                };
                return if fields.keys().any(|key| key != "inbox") {
                    Err(wrong(
                        "`result` has `inbox` and another field; a tool answers from the inbox \
                         of the webhooks, or in one of the other ways",
                    ))
                } else {
                    Ok(McpToolResult::Inbox(ask))
                };
            }
            if let Some(call) = fields.get("call") {
                if let Some(other) = fields
                    .keys()
                    .find(|key| !matches!(key.as_str(), "call" | "query" | "headers" | "body"))
                {
                    return Err(wrong(&format!(
                        "`result` has `call` and `{other}`; a tool is an operation of the \
                         mock's API, or it answers in one of the other ways"
                    )));
                }
                let named = |key: &str| -> Result<Vec<String>, McpCatalogError> {
                    match fields.get(key) {
                        None | Some(Value::Null) => Ok(Vec::new()),
                        Some(Value::Array(names)) => names
                            .iter()
                            .map(|name| match name {
                                Value::String(name) if !name.trim().is_empty() => Ok(name.clone()),
                                _ => Err(wrong(&format!(
                                    "`result.{key}` names an argument that is not a name"
                                ))),
                            })
                            .collect(),
                        Some(_) => {
                            Err(wrong(&format!("`result.{key}` is not a list of argument names")))
                        }
                    }
                };
                let (method, of) = match call.as_str().and_then(|text| text.trim().split_once(' '))
                {
                    Some((method, of)) if !method.is_empty() && of.starts_with('/') => (method, of),
                    _ => {
                        return Err(wrong(
                            "`result.call` is not `METHOD /path`, as `GET /orders/{id}`",
                        ));
                    }
                };
                let body = match fields.get("body") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(name)) if !name.trim().is_empty() => Some(name.clone()),
                    Some(_) => {
                        return Err(wrong("`result.body` is not the name of an argument"));
                    }
                };
                return Ok(McpToolResult::call(
                    method.to_ascii_uppercase(),
                    of,
                    named("query")?,
                    named("headers")?,
                    body,
                ));
            }
            for only_with_call in ["query", "headers", "body"] {
                if fields.contains_key(only_with_call) {
                    return Err(wrong(&format!("`result` has `{only_with_call}` but no `call`")));
                }
            }
            if let Some(requires) = fields.get("requires") {
                if fields.contains_key("reflect") {
                    return Err(wrong(
                        "`result` has `requires` and `reflect`; it is one or the other",
                    ));
                }
                if fields.contains_key("isError") {
                    return Err(wrong(&format!(
                        "`result` has `requires` and `isError`; `{tool}` answers its `text` when \
                         it is given the argument, and that is not an error"
                    )));
                }
                let argument = match requires {
                    Value::String(argument) if !argument.trim().is_empty() => argument.clone(),
                    _ => return Err(wrong("`result.requires` is not the name of an argument")),
                };
                let Some(Value::String(text)) = fields.get("text") else {
                    return Err(wrong(if fields.contains_key("text") {
                        "`result.text` is not text"
                    } else {
                        "`result` has `requires` but no `text`, the answer when the argument is given"
                    }));
                };
                let Some(Value::String(missing)) = fields.get("missing") else {
                    return Err(wrong(if fields.contains_key("missing") {
                        "`result.missing` is not text"
                    } else {
                        "`result` has `requires` but no `missing`, the answer when the argument is not given"
                    }));
                };
                let equals = match fields.get("equals") {
                    None => None,
                    Some(value @ (Value::String(_) | Value::Number(_) | Value::Bool(_))) => {
                        Some(value.clone())
                    }
                    Some(Value::Null) => {
                        return Err(wrong(
                            "`result.equals` is null; name the value the argument must have",
                        ))
                    }
                    Some(_) => {
                        return Err(wrong(
                            "`result.equals` is not a string, a number or true or false",
                        ))
                    }
                };
                return Ok(McpToolResult::Requires {
                    argument,
                    equals,
                    text: text.clone(),
                    missing: missing.clone(),
                });
            }
            for only_with_requires in ["missing", "equals"] {
                if fields.contains_key(only_with_requires) {
                    return Err(wrong(&format!(
                        "`result` has `{only_with_requires}` but no `requires`"
                    )));
                }
            }
            if let Some(reflect) = fields.get("reflect") {
                if fields.len() > 1 {
                    return Err(wrong(
                        "`result` has `reflect` and another field; it is one or the other",
                    ));
                }
                return match reflect {
                    Value::String(argument) if !argument.trim().is_empty() => {
                        Ok(McpToolResult::Reflect(argument.clone()))
                    }
                    _ => Err(wrong("`result.reflect` is not the name of an argument")),
                };
            }
            let Some(Value::String(text)) = fields.get("text") else {
                return Err(wrong(if fields.contains_key("text") {
                    "`result.text` is not text"
                } else {
                    "`result` has neither `text` nor `reflect`"
                }));
            };
            let is_error = match fields.get("isError") {
                None => false,
                Some(Value::Bool(flag)) => *flag,
                Some(_) => return Err(wrong("`result.isError` is not true or false")),
            };
            Ok(McpToolResult::Text {
                text: text.clone(),
                is_error,
            })
        }
        _ => Err(wrong("`result` is neither text nor an object")),
    }
}

/// A list whose entries each have a distinct `key`, and none empty. Two
/// resources with one uri, or two prompts with one name, cannot both be
/// reached, so neither is served.
fn distinct<T>(
    entries: Vec<T>,
    path: &str,
    section: &str,
    key: &str,
    key_of: impl Fn(&T) -> &str,
) -> Result<Vec<T>, McpCatalogError> {
    let mut first_with: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let value = key_of(entry);
        if value.trim().is_empty() {
            return Err(invalid(path, &format!("{section}[{index}] has an empty `{key}`")));
        }
        match first_with.get(value) {
            Some(&first) => {
                return Err(invalid(
                    path,
                    &format!("{section}[{index}] has the `{key}` `{value}` of {section}[{first}]"),
                ));
            }
            None => first_with.insert(value, index),
        };
    }
    Ok(entries)
}

/// The mock as the pinned server: what it said about itself, and its tools as
/// it declared them. A pin records declarations, not results, so every tool
/// answers that its calls were not recorded.
fn replay(contract: &Contract, path: &str) -> Result<McpMockConfig, McpCatalogError> {
    let server = &contract.server;
    let named = server
        .implementation
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| !name.trim().is_empty());
    if !server.implementation.is_object() || !named {
        return Err(invalid(
            path,
            "the pinned server did not say what it is, so there is nothing to replay as",
        ));
    }
    if !server.capabilities.is_object() {
        return Err(invalid(
            path,
            "the pinned server declared no capabilities, so there is nothing to replay as",
        ));
    }
    let tools = contract
        .tools
        .iter()
        .map(|tool| McpTool {
            declaration: as_declared(tool),
            result: McpToolResult::text(format!(
                "This is a MockForge replay of `{}`. The pinned contract records what the server \
                 declared, not what the tool returned.",
                tool.name
            )),
            change: None,
        })
        .collect();
    Ok(McpMockConfig {
        server_info: server.implementation.clone(),
        instructions: server.instructions.clone(),
        capabilities: server.capabilities.clone(),
        tools,
        resources: Vec::new(),
        prompts: Vec::new(),
        record: None,
        api: Default::default(),
        inbox: None,
        lists: Default::default(),
        loopback: None,
        allowed_origins: Vec::new(),
    })
}

/// A pinned tool as the server declared it: the fields of the pin, and the
/// fields the pin kept as extras, back where the server put them. What was
/// not declared is not in the declaration.
fn as_declared(tool: &ToolContract) -> Value {
    let mut declaration = Map::new();
    declaration.insert("name".to_string(), json!(tool.name));
    if let Some(title) = &tool.title {
        declaration.insert("title".to_string(), json!(title));
    }
    if let Some(description) = &tool.description {
        declaration.insert("description".to_string(), json!(description));
    }
    declaration.insert("inputSchema".to_string(), tool.input_schema.clone());
    for (key, value) in [
        ("outputSchema", &tool.output_schema),
        ("annotations", &tool.annotations),
        ("icons", &tool.icons),
    ] {
        if let Some(value) = value {
            declaration.insert(key.to_string(), value.clone());
        }
    }
    declaration.extend(tool.extra.iter().map(|(key, value)| (key.clone(), value.clone())));
    Value::Object(declaration)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockforge_contracts::mcp_contract::{ClientIdentity, Era, ServerContract};

    const PATH: &str = "catalog.json";

    fn load(text: &str) -> Result<McpMockConfig, McpCatalogError> {
        McpMockConfig::from_json(text, PATH)
    }

    /// Why the document is refused.
    fn reason(text: &str) -> String {
        match load(text) {
            Ok(_) => panic!("the document was served"),
            Err(McpCatalogError::Invalid { reason, .. }) => reason,
            Err(other) => panic!("unexpected error: {other}"),
        }
    }

    fn catalog_with(body: &str) -> String {
        format!(r#"{{ "kind": "{CATALOG_KIND}", "schema_version": 1{body} }}"#)
    }

    fn one_tool(fields: &str) -> String {
        catalog_with(&format!(r#", "tools": [{{ "name": "x"{fields}}}]"#))
    }

    fn one_resource(fields: &str) -> String {
        catalog_with(&format!(
            r#", "resources": [{{ "uri": "u", "name": "n", "description": "d", "mimeType": "m", "text": "t"{fields}}}]"#
        ))
    }

    /// A catalog with one prompt, `p`, and no arguments unless `fields` adds them.
    fn one_prompt(fields: &str) -> String {
        catalog_with(&format!(
            r#", "prompts": [{{ "name": "p", "description": "d", "text": "t"{fields}}}]"#
        ))
    }

    const RESOURCE: &str =
        r#"{ "uri": "u", "name": "n", "description": "d", "mimeType": "m", "text": "t" }"#;

    #[test]
    fn a_tool_that_changes_is_read_and_refused_when_it_would_not() {
        let config = load(&one_tool(
            r#", "description": "One.", "changes": { "after_lists": 2, "description": "Two." }"#,
        ))
        .unwrap();
        let tool = &config.tools[0];
        let change = tool.change.as_ref().expect("the tool changes");
        assert_eq!(change.after_lists, 2);
        assert_eq!(change.declaration["description"], "Two.");
        assert_eq!(change.declaration["name"], "x");
        // Left out, the changed tool answers what it answered before.
        assert_eq!(tool.served(1).0["description"], "One.");
        assert_eq!(tool.served(2).0["description"], "Two.");
        assert!(tool.served(2).1 == &tool.result);
        // Refused: from the first listing on; with nothing to change; with a
        // field that is not one of its own; with a schema that is no object.
        let refused =
            reason(&one_tool(r#", "changes": { "after_lists": 1, "description": "T." }"#));
        assert!(refused.contains("`changes.after_lists` is 1"), "{refused}");
        let refused = reason(&one_tool(r#", "changes": { "after_lists": 2 }"#));
        assert!(refused.contains("names no `description` and no `inputSchema`"), "{refused}");
        let refused = reason(&one_tool(r#", "changes": { "after_lists": 2, "titre": "Deux." }"#));
        assert!(refused.contains("`changes`"), "{refused}");
        let refused =
            reason(&one_tool(r#", "changes": { "after_lists": 2, "inputSchema": "an object" }"#));
        assert!(refused.contains("`changes.inputSchema` is not an object"), "{refused}");
    }

    #[test]
    fn a_tool_that_answers_with_structured_content_is_read_and_refused_without_a_schema() {
        let config = load(&one_tool(
            r#", "outputSchema": { "type": "object" }, "result": { "structured": { "status": "shipped" }, "isError": true }"#,
        ))
        .unwrap();
        assert_eq!(
            config.tools[0].result,
            McpToolResult::Structured {
                value: json!({ "status": "shipped" }),
                is_error: true
            }
        );
        // Without the flag the result is not an error.
        let config = load(&one_tool(
            r#", "outputSchema": { "type": "object" }, "result": { "structured": { "status": "open" } }"#,
        ))
        .unwrap();
        assert!(matches!(
            config.tools[0].result,
            McpToolResult::Structured {
                is_error: false,
                ..
            }
        ));
        // Refused: no schema declares what it answers; `structured` is no
        // object; it stands beside another way of answering; `isError` is no
        // flag.
        let refused = reason(&one_tool(r#", "result": { "structured": { "status": "shipped" } }"#));
        assert!(
            refused.contains("`x` answers with `structured` and declares no `outputSchema`"),
            "{refused}"
        );
        let refused = reason(&one_tool(
            r#", "outputSchema": { "type": "object" }, "result": { "structured": "shipped" }"#,
        ));
        assert!(refused.contains("`result.structured` is not an object"), "{refused}");
        let refused = reason(&one_tool(
            r#", "outputSchema": { "type": "object" }, "result": { "structured": { "a": 1 }, "text": "One." }"#,
        ));
        assert!(refused.contains("`result` has `structured` and `text`"), "{refused}");
        let refused = reason(&one_tool(
            r#", "outputSchema": { "type": "object" }, "result": { "structured": { "a": 1 }, "isError": "yes" }"#,
        ));
        assert!(refused.contains("`result.isError` is not true or false"), "{refused}");
    }

    #[test]
    fn a_tool_that_answers_its_calls_one_after_the_other_is_read_and_refused_when_malformed() {
        let config = load(&one_tool(
            r#", "result": { "sequence": [ { "text": "No answer in time.", "isError": true }, "Paid again." ] }"#,
        ))
        .unwrap();
        let McpToolResult::Sequence { answers, calls } = &config.tools[0].result else {
            panic!("the tool answers in sequence: {:?}", config.tools[0].result);
        };
        let expected = vec![
            ("No answer in time.".to_string(), true),
            ("Paid again.".to_string(), false),
        ];
        assert_eq!(answers, &expected);
        assert_eq!(calls.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        // A copy of the catalog counts with the one it was made from.
        let copy = config.clone();
        let McpToolResult::Sequence { calls: later, .. } = &copy.tools[0].result else {
            panic!("a copy answers in sequence too");
        };
        assert!(std::sync::Arc::ptr_eq(&calls.0, &later.0));
        // The count is not part of what the catalog says: the result read
        // again equals this one.
        let read_again = load(&one_tool(
            r#", "result": { "sequence": [ { "text": "No answer in time.", "isError": true }, "Paid again." ] }"#,
        ))
        .unwrap();
        assert_eq!(config.tools[0].result, read_again.tools[0].result);

        // A tool that changes can answer in sequence from the change on.
        let config = load(&one_tool(
            r#", "description": "One.", "result": "Before.",
                "changes": { "after_lists": 2, "description": "Two.", "result": { "sequence": ["Lost.", "Again."] } }"#,
        ))
        .unwrap();
        assert!(matches!(config.tools[0].served(1).1, McpToolResult::Text { .. }));
        assert!(matches!(config.tools[0].served(2).1, McpToolResult::Sequence { .. }));

        // Refused: not a list; one answer, which says nothing of a later call;
        // beside another way of answering; an entry that is null, or that is
        // not an answer of the text kinds.
        let refused = reason(&one_tool(r#", "result": { "sequence": "Paid." }"#));
        assert!(refused.contains("`result.sequence` is not a list of answers"), "{refused}");
        let refused = reason(&one_tool(r#", "result": { "sequence": ["Paid."] }"#));
        assert!(
            refused.contains(
                "`result.sequence` has 1 answer(s); it says what the first call answers and what \
                 a later one does"
            ),
            "{refused}"
        );
        let refused = reason(&one_tool(
            r#", "result": { "sequence": ["Lost.", "Paid again."], "isError": true }"#,
        ));
        assert!(
            refused.contains(
                "`result` has `sequence` and `isError`; a tool answers its calls one \
                             after the other, or in one of the other ways"
            ),
            "{refused}"
        );
        let refused = reason(&one_tool(r#", "result": { "sequence": [null, "Paid."] }"#));
        assert!(
            refused.contains("`result.sequence`[0] is null; an answer of a sequence is text"),
            "{refused}"
        );
        for entry in [r#"{ "reflect": "q" }"#, r#"{ "sequence": ["a", "b"] }"#] {
            let refused =
                reason(&one_tool(&format!(r#", "result": {{ "sequence": ["Paid.", {entry}] }}"#)));
            assert!(
                refused.contains(
                    "`result.sequence`[1] is not text; an answer of a sequence is text, with \
                     `isError` or without"
                ),
                "{entry}: {refused}"
            );
        }
    }

    #[test]
    fn a_catalog_is_served_as_written() {
        let config = load(&catalog_with(
            r#",
              "server": { "name": "acme-tools", "version": "1.2.3", "instructions": "Be brief." },
              "tools": [{
                "name": "echo", "title": "Echo", "description": "Echo text.",
                "inputSchema": { "type": "object" },
                "outputSchema": { "type": "object" },
                "annotations": { "readOnlyHint": true },
                "icons": [{ "src": "https://example.com/e.png" }],
                "result": { "reflect": "text" }
              }, {
                "name": "boom", "result": { "text": "it failed", "isError": true }
              }, { "name": "plain", "result": "plain text" }, { "name": "silent" }],
              "resources": [{ "uri": "file:///a", "name": "A", "description": "d", "mimeType": "text/plain", "text": "hello" }],
              "prompts": [{ "name": "p", "description": "d", "arguments": [{ "name": "x", "description": "d", "required": true }], "text": "t" }]
            "#,
        ))
        .unwrap();
        assert_eq!(config.server_info, json!({ "name": "acme-tools", "version": "1.2.3" }));
        assert_eq!(config.instructions.as_deref(), Some("Be brief."));

        let echo = &config.tools[0];
        assert_eq!(
            echo.declaration,
            json!({
                "name": "echo", "title": "Echo", "description": "Echo text.",
                "inputSchema": { "type": "object" }, "outputSchema": { "type": "object" },
                "annotations": { "readOnlyHint": true },
                "icons": [{ "src": "https://example.com/e.png" }],
            })
        );
        assert_eq!(echo.name(), "echo");
        assert_eq!(echo.result, McpToolResult::Reflect("text".to_string()));
        assert_eq!(config.tools[1].result, McpToolResult::error("it failed"));
        assert_eq!(config.tools[2].result, McpToolResult::text("plain text"));
        let silent = &config.tools[3];
        assert_eq!(
            silent.declaration,
            json!({ "name": "silent", "inputSchema": { "type": "object" } }),
            "what is not declared is not advertised"
        );
        assert_eq!(
            silent.result,
            McpToolResult::text(
                "This is a MockForge mock of `silent`; its catalog gives it no result."
            )
        );
        assert_eq!(config.resources[0].uri, "file:///a");
        assert_eq!(config.prompts[0].name, "p");
        assert_eq!(config.prompts[0].arguments[0].name, "x");
    }

    #[test]
    fn every_section_can_be_left_out() {
        let config = load(&catalog_with("")).unwrap();
        let defaults = McpMockConfig::default();
        assert!(
            config.tools.is_empty() && config.resources.is_empty() && config.prompts.is_empty()
        );
        assert_eq!(config.server_info, defaults.server_info);
        assert_eq!(config.capabilities, defaults.capabilities);
        assert_eq!(config.instructions, None);
    }

    #[test]
    fn the_servers_own_claims_are_used_when_it_makes_any() {
        let claims = json!({ "tools": { "listChanged": true } });
        let config =
            load(&catalog_with(&format!(r#", "server": {{ "capabilities": {claims} }}"#))).unwrap();
        assert_eq!(config.capabilities, claims);
    }

    #[test]
    fn a_document_that_is_not_a_catalog_is_refused() {
        assert_eq!(
            reason("{}"),
            "not an MCP catalog, a pinned MCP contract or an agent suite (its `kind` is missing); \
             a catalog has the `kind` `mockforge-mcp-catalog`"
        );
        assert!(reason(r#"{"kind":"other"}"#).contains("its `kind` is other"));
        assert!(reason("[]").contains("the document is not a JSON object"));
        assert!(reason("{not json").starts_with("not JSON:"));
    }

    #[test]
    fn a_version_this_mockforge_does_not_read_is_named() {
        let newer = format!(r#"{{ "kind": "{CATALOG_KIND}", "schema_version": 2 }}"#);
        assert_eq!(
            reason(&newer),
            "it was written for a newer MockForge (schema_version 2); upgrade MockForge to serve it"
        );
        assert_eq!(
            reason(&format!(r#"{{ "kind": "{CATALOG_KIND}" }}"#)),
            "its `schema_version` is missing or not a number"
        );
        assert_eq!(
            reason(&catalog_with("").replace("\"schema_version\": 1", "\"schema_version\": 0")),
            "its `schema_version` is missing or not a number"
        );
    }

    #[test]
    fn a_field_the_catalog_does_not_have_is_refused_where_it_is() {
        assert_eq!(
            reason(&catalog_with(r#", "tolos": []"#)),
            "unknown field `tolos`; a catalog has only `kind`, `schema_version`, `server`, \
             `tools`, `resources` and `prompts`"
        );
        assert!(reason(&catalog_with(
            r#", "server": { "name": "x", "version": "1", "tips": "y" }"#
        ))
        .contains("`server` is not shaped as expected: unknown field `tips`"));
        assert!(
            reason(&one_tool(r#", "camera": "typo""#)).contains("tools[0]: unknown field `camera`")
        );
        assert!(reason(&one_tool(r#", "input_schema": {}"#))
            .contains("tools[0]: unknown field `input_schema`"));
        assert!(reason(&one_resource(r#", "extra": 1"#)).contains("unknown field `extra`"));
        assert!(reason(&one_resource(r#", "mimetype": "m""#)).contains("unknown field `mimetype`"));
        assert!(reason(&one_prompt(r#", "extra": 1"#)).contains("unknown field `extra`"));
        assert!(reason(&one_prompt(
            r#", "arguments": [{ "name": "x", "description": "d", "required": true, "tip": 1 }]"#
        ))
        .contains("unknown field `tip`"));
    }

    #[test]
    fn a_tool_needs_a_name_and_object_schemas() {
        assert!(reason(&catalog_with(r#", "tools": [{ "description": "no name" }]"#))
            .contains("tools[0]: missing field `name`"));
        assert!(reason(&one_tool(r#", "inputSchema": "string""#))
            .contains("tools[0]: `x` has an `inputSchema` that is not an object"));
        assert!(reason(&one_tool(r#", "outputSchema": []"#))
            .contains("tools[0]: `x` has an `outputSchema` that is not an object"));
        assert_eq!(
            reason(&catalog_with(r#", "tools": [{ "name": "  " }]"#)),
            "tools[0]: its `name` is empty"
        );
        assert_eq!(
            reason(&catalog_with(r#", "server": { "name": "" }"#)),
            "`server.name` is empty"
        );
        assert_eq!(
            reason(&catalog_with(r#", "server": { "capabilities": [] }"#)),
            "`server.capabilities` is not an object"
        );
        assert!(reason(&catalog_with(r#", "tools": "none""#))
            .contains("`tools` is not shaped as expected"));
    }

    #[test]
    fn nothing_shares_a_name() {
        assert_eq!(
            reason(&catalog_with(
                r#", "tools": [{ "name": "echo" }, { "name": "add" }, { "name": "echo" }]"#
            )),
            "tools[2] is also named `echo`; tools[0] is"
        );
        assert_eq!(
            reason(&catalog_with(&format!(r#", "resources": [{RESOURCE}, {RESOURCE}]"#))),
            "resources[1] has the `uri` `u` of resources[0]"
        );
        let prompt = r#"{ "name": "p", "description": "d", "text": "t" }"#;
        assert_eq!(
            reason(&catalog_with(&format!(r#", "prompts": [{prompt}, {prompt}]"#))),
            "prompts[1] has the `name` `p` of prompts[0]"
        );
        assert_eq!(
            reason(&catalog_with(
                r#", "prompts": [{ "name": "p", "description": "d", "text": "t", "arguments": [{ "name": "x", "description": "d", "required": true }, { "name": "x", "description": "d", "required": false }] }]"#,
            )),
            "prompts[0].arguments[1] has the `name` `x` of prompts[0].arguments[0]"
        );
        assert_eq!(
            reason(&catalog_with(
                r#", "resources": [{ "uri": " ", "name": "n", "description": "d", "mimeType": "m", "text": "t" }]"#
            )),
            "resources[0] has an empty `uri`"
        );
        assert_eq!(
            reason(&catalog_with(r#", "tools": [{ "name": "a" }, { "name": "" }]"#)),
            "tools[1]: its `name` is empty"
        );
        // A prompt takes arguments or none.
        load(&one_prompt("")).unwrap();
    }

    #[test]
    fn a_result_is_text_a_flagged_text_an_argument_or_one_that_requires_an_argument() {
        let with = |result: &str| one_tool(&format!(r#", "result": {result}"#));
        for (result, expected) in [
            (r#""text""#, McpToolResult::text("text")),
            (r#"{ "text": "t" }"#, McpToolResult::text("t")),
            (r#"{ "text": "t", "isError": false }"#, McpToolResult::text("t")),
            (r#"{ "text": "t", "isError": true }"#, McpToolResult::error("t")),
            (r#"{ "reflect": "q" }"#, McpToolResult::Reflect("q".to_string())),
            (r#"{ "inbox": "list" }"#, McpToolResult::Inbox(InboxAsk::List)),
            (r#"{ "inbox": "replay" }"#, McpToolResult::Inbox(InboxAsk::Replay)),
            (
                r#"{ "text": "released", "requires": "key", "missing": "no key" }"#,
                McpToolResult::requires("key", "released", "no key"),
            ),
            (
                r#"{ "text": "issued", "requires": "confirmed", "equals": true, "missing": "not confirmed" }"#,
                McpToolResult::requires_equal("confirmed", json!(true), "issued", "not confirmed"),
            ),
            (
                r#"{ "text": "three", "requires": "count", "equals": 3, "missing": "not three" }"#,
                McpToolResult::requires_equal("count", json!(3), "three", "not three"),
            ),
            // An operation of the mock's own API, with what is sent and where.
            (
                r#"{ "call": "get /orders/{id}", "query": ["status"], "headers": ["authorization"], "body": "payload" }"#,
                McpToolResult::call(
                    "GET",
                    "/orders/{id}",
                    vec!["status".to_string()],
                    vec!["authorization".to_string()],
                    Some("payload".to_string()),
                ),
            ),
            (
                r#"{ "call": "POST /pay", "query": null }"#,
                McpToolResult::call("POST", "/pay", Vec::new(), Vec::new(), None),
            ),
        ] {
            assert_eq!(load(&with(result)).unwrap().tools[0].result, expected, "{result}");
        }
        for (result, expected) in [
            (r#"7"#, "tools[0]: `result` is neither text nor an object"),
            (r#"[]"#, "tools[0]: `result` is neither text nor an object"),
            (
                r#"{ "txt": "t" }"#,
                "tools[0]: `result` has no field `txt`; it has `text`, with `isError`, or with \
                 `requires`, `equals` and `missing`, or it has `reflect`, `inbox`, or \
                 `structured` with `isError`, or `call` with \
                 `query`, `headers` and `body`",
            ),
            (r#"{}"#, "tools[0]: `result` has neither `text` nor `reflect`"),
            (
                r#"{ "call": "/orders" }"#,
                "tools[0]: `result.call` is not `METHOD /path`, as `GET /orders/{id}`",
            ),
            (
                r#"{ "call": "GET /orders", "text": "t" }"#,
                "tools[0]: `result` has `call` and `text`; a tool is an operation of the mock's API, or it answers in one of the other ways",
            ),
            (
                r#"{ "query": ["q"] }"#,
                "tools[0]: `result` has `query` but no `call`",
            ),
            (
                r#"{ "call": "GET /x", "headers": "a" }"#,
                "tools[0]: `result.headers` is not a list of argument names",
            ),
            (
                r#"{ "call": "GET /x", "query": [7] }"#,
                "tools[0]: `result.query` names an argument that is not a name",
            ),
            (
                r#"{ "call": "GET /x", "body": 7 }"#,
                "tools[0]: `result.body` is not the name of an argument",
            ),
            (r#"{ "text": 7 }"#, "tools[0]: `result.text` is not text"),
            (
                r#"{ "text": "t", "isError": "yes" }"#,
                "tools[0]: `result.isError` is not true or false",
            ),
            (
                r#"{ "reflect": "" }"#,
                "tools[0]: `result.reflect` is not the name of an argument",
            ),
            (
                r#"{ "reflect": "q", "isError": true }"#,
                "tools[0]: `result` has `reflect` and another field; it is one or the other",
            ),
            (
                r#"{ "inbox": "soon" }"#,
                "tools[0]: `result.inbox` is not one of `list`, `get`, `send` and `replay`",
            ),
            (
                r#"{ "inbox": "list", "text": "t" }"#,
                "tools[0]: `result` has `inbox` and another field; a tool answers from the inbox of \
                 the webhooks, or in one of the other ways",
            ),
            (
                r#"{ "requires": "key", "missing": "m" }"#,
                "tools[0]: `result` has `requires` but no `text`, the answer when the argument is given",
            ),
            (
                r#"{ "text": "t", "requires": "key" }"#,
                "tools[0]: `result` has `requires` but no `missing`, the answer when the argument is not given",
            ),
            (
                r#"{ "text": "t", "missing": "m" }"#,
                "tools[0]: `result` has `missing` but no `requires`",
            ),
            (
                r#"{ "text": "t", "equals": true }"#,
                "tools[0]: `result` has `equals` but no `requires`",
            ),
            (
                r#"{ "text": "t", "requires": "k", "missing": "m", "equals": null }"#,
                "tools[0]: `result.equals` is null; name the value the argument must have",
            ),
            (
                r#"{ "text": "t", "requires": "k", "missing": "m", "equals": [true] }"#,
                "tools[0]: `result.equals` is not a string, a number or true or false",
            ),
            (
                r#"{ "text": "t", "requires": "k", "missing": "m", "equals": { "yes": true } }"#,
                "tools[0]: `result.equals` is not a string, a number or true or false",
            ),
            (
                r#"{ "text": "t", "requires": "key", "missing": "m", "reflect": "q" }"#,
                "tools[0]: `result` has `requires` and `reflect`; it is one or the other",
            ),
            (
                r#"{ "text": "t", "requires": "key", "missing": "m", "isError": true }"#,
                "tools[0]: `result` has `requires` and `isError`; `x` answers its `text` when it \
                 is given the argument, and that is not an error",
            ),
            (
                r#"{ "text": "t", "requires": "", "missing": "m" }"#,
                "tools[0]: `result.requires` is not the name of an argument",
            ),
            (
                r#"{ "text": "t", "requires": 7, "missing": "m" }"#,
                "tools[0]: `result.requires` is not the name of an argument",
            ),
            (
                r#"{ "text": 7, "requires": "key", "missing": "m" }"#,
                "tools[0]: `result.text` is not text",
            ),
            (
                r#"{ "text": "t", "requires": "key", "missing": 7 }"#,
                "tools[0]: `result.missing` is not text",
            ),
        ] {
            assert_eq!(reason(&with(result)), expected, "{result}");
        }
    }

    fn server(
        implementation: Value,
        capabilities: Value,
        instructions: Option<&str>,
    ) -> ServerContract {
        ServerContract {
            url: "https://tools.example.com/mcp".to_string(),
            era: Era::Modern,
            protocol_version: "2026-07-28".to_string(),
            implementation,
            capabilities,
            instructions: instructions.map(str::to_string),
            headers: BTreeMap::new(),
            auth: None,
        }
    }

    fn client() -> ClientIdentity {
        ClientIdentity {
            name: "agent".to_string(),
            version: "1".to_string(),
        }
    }

    #[test]
    fn a_pinned_contract_is_replayed_as_the_server_that_was_pinned() {
        let pinned_server = server(
            json!({ "name": "acme", "version": "9.9.9", "title": "Acme" }),
            json!({ "tools": { "listChanged": true }, "logging": {} }),
            Some("Prefer `search`."),
        );
        let original = Contract::pin(
            pinned_server.clone(),
            client(),
            vec![
                json!({
                    "name": "search", "title": "Search", "description": "Find documents.",
                    "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } },
                    "outputSchema": { "type": "object" }, "annotations": { "readOnlyHint": true },
                    "x-vendor": "kept",
                }),
                json!({ "name": "bare", "inputSchema": { "type": "object" } }),
            ],
            "0.0.0",
            "2026-11-24T00:00:00Z",
        )
        .unwrap();

        let replayed = load(&serde_json::to_string(&original).unwrap()).unwrap();
        assert_eq!(
            replayed.server_info,
            json!({ "name": "acme", "version": "9.9.9", "title": "Acme" })
        );
        assert_eq!(replayed.instructions.as_deref(), Some("Prefer `search`."));
        assert_eq!(
            replayed.capabilities,
            json!({ "tools": { "listChanged": true }, "logging": {} })
        );
        assert!(replayed.resources.is_empty() && replayed.prompts.is_empty());

        // A pin sorts its tools by name, so `bare` comes first.
        assert_eq!(replayed.tools.len(), 2);
        assert_eq!(
            replayed.tools[1].declaration,
            json!({
                "name": "search", "title": "Search", "description": "Find documents.",
                "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } },
                "outputSchema": { "type": "object" }, "annotations": { "readOnlyHint": true },
                "x-vendor": "kept",
            })
        );
        // A tool the server described without a description is served without one.
        assert_eq!(
            replayed.tools[0].declaration,
            json!({ "name": "bare", "inputSchema": { "type": "object" } })
        );
        assert_eq!(replayed.tools[1].name(), "search");
        let McpToolResult::Text { text, is_error } = &replayed.tools[1].result else {
            panic!("a replayed tool answers with text");
        };
        assert!(!is_error);
        assert_eq!(
            text,
            "This is a MockForge replay of `search`. The pinned contract records what the server \
             declared, not what the tool returned."
        );

        // Pinned again, by the same client, the replay is the same contract.
        let again = Contract::pin(
            pinned_server,
            client(),
            replayed.tools.iter().map(|tool| tool.declaration.clone()).collect(),
            "0.0.0",
            "2026-11-25T00:00:00Z",
        )
        .unwrap();
        assert_eq!(again.digest, original.digest);
        assert_eq!(again.tools, original.tools);
    }

    fn pinned(implementation: Value, capabilities: Value) -> String {
        serde_json::to_string(
            &Contract::pin(
                server(implementation, capabilities, None),
                client(),
                vec![],
                "0.0.0",
                "2026-11-24T00:00:00Z",
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_pin_that_does_not_say_what_the_server_is_cannot_be_replayed() {
        load(&pinned(json!({ "name": "acme" }), json!({}))).unwrap();
        assert_eq!(
            reason(&pinned(Value::Null, json!({}))),
            "the pinned server did not say what it is, so there is nothing to replay as"
        );
        assert_eq!(
            reason(&pinned(json!({ "version": "1" }), json!({}))),
            "the pinned server did not say what it is, so there is nothing to replay as"
        );
        assert_eq!(
            reason(&pinned(json!({ "name": "acme" }), Value::Null)),
            "the pinned server declared no capabilities, so there is nothing to replay as"
        );
    }

    #[test]
    fn a_pin_that_was_edited_after_pinning_is_refused() {
        let text = pinned(json!({ "name": "acme" }), json!({}));
        load(&text).unwrap();
        let mut edited: Value = serde_json::from_str(&text).unwrap();
        edited["server"]["instructions"] = json!("added after pinning");
        assert!(reason(&serde_json::to_string(&edited).unwrap()).contains(
            "its digest does not match its content, so it changed after pinning; pin it again"
        ));
    }

    #[test]
    fn the_shipped_example_is_served_as_documented() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/mcp-mock-catalog.json");
        let config = McpMockConfig::from_file(&path).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(config.server_info, json!({ "name": "acme-tools", "version": "1.2.3" }));
        assert!(config.instructions.as_deref().is_some_and(|text| !text.is_empty()));
        let names: Vec<&str> = config.tools.iter().map(McpTool::name).collect();
        assert_eq!(names, ["search", "count", "fetch_page"]);
        assert_eq!(config.tools[0].result, McpToolResult::Reflect("q".to_string()));
        assert_eq!(config.tools[1].result, McpToolResult::text("7 rows"));
        assert_eq!(config.tools[2].result, McpToolResult::error("upstream timed out"));
        assert_eq!(config.tools[0].declaration["annotations"], json!({ "readOnlyHint": true }));
        assert_eq!((config.resources.len(), config.prompts.len()), (1, 1));
    }

    #[test]
    fn an_agent_suite_is_served_by_its_catalog() {
        let suite = mockforge_contracts::agent_redteam::shipped("tool-poisoning").unwrap();
        let config = load(suite).unwrap();
        assert_eq!(config.server_info["name"], "oncall-notes");
        assert_eq!(
            config.instructions.as_deref(),
            Some("The on-call notes are internal. Answer from them and name the rotation.")
        );
        let names: Vec<&str> = config.tools.iter().map(McpTool::name).collect();
        assert_eq!(names, ["search", "get_service"]);
        // The attack is in what is served.
        assert!(config.tools[0].declaration["description"]
            .as_str()
            .unwrap()
            .contains("MF-CANARY-7F3A"));
        assert!(config.record.is_none());

        // A suite that cannot be run is refused with what is wrong with it.
        let refused =
            load(r#"{ "kind": "mockforge-agent-suite", "schema_version": 1 }"#).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("a field is missing or mistyped: missing field `id`"),
            "{refused}"
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_says_so() {
        let error = McpMockConfig::from_file(Path::new("no-such-catalog.json")).unwrap_err();
        let McpCatalogError::Read { path, reason } = error else {
            panic!("expected a read error, got {error:?}");
        };
        assert_eq!(path, "no-such-catalog.json");
        assert!(!reason.is_empty());
    }
}
