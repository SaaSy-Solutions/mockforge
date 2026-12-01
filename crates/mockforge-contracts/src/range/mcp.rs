//! A pack's API as MCP tools: the catalog the mock serves so that an agent
//! that speaks MCP can ask for the API's operations. Each tool is an
//! operation; its call asks the mock for the operation, as a client asks it,
//! and answers what the mock answered ([`Pack::mcp_catalog`]).

use serde_json::{json, Map, Value};

use super::pack::Pack;

/// The `kind` of the catalog the MCP mock serves, as `mockforge-http` reads
/// it.
const CATALOG_KIND: &str = "mockforge-mcp-catalog";
/// The catalog's `schema_version`.
const CATALOG_SCHEMA_VERSION: u64 = 1;
/// How long a tool's name may be.
const NAME_LENGTH: usize = 64;

impl Pack {
    /// The pack's API as an MCP catalog, for `serve --mcp-mock-catalog`: one
    /// tool for each operation of the spec, by path as the spec is read,
    /// wherever it
    /// stands in the scope. A tool is named for the operation's id where it
    /// has a usable one, and else for its method and path: `GET /orders/{id}`
    /// is `get_orders_by_id`. Its arguments are the operation's parameters,
    /// the pack's credentials, and the JSON body as `body`; the credentials
    /// are arguments an agent sends or leaves out as it chooses, so that the
    /// judge reads the call as it reads any request. The server's instructions
    /// are the pack's brief.
    ///
    /// A parameter, a body or a schema that refers to the spec's components
    /// is followed: the tool's argument has the shape the component declares,
    /// and not the reference.
    pub fn mcp_catalog(&self) -> Value {
        let mut tools = Vec::new();
        let mut named: Vec<String> = Vec::new();
        if let Some(paths) = self.spec["paths"].as_object() {
            for (path, item) in paths {
                let Some(operations) = item.as_object() else {
                    continue;
                };
                for (method, operation) in operations {
                    if !matches!(
                        Some(method.as_str()),
                        Some(
                            "get"
                                | "put"
                                | "post"
                                | "delete"
                                | "options"
                                | "head"
                                | "patch"
                                | "trace"
                        )
                    ) {
                        continue;
                    }
                    tools.push(self.tool(method, path, operation, item, &mut named));
                }
            }
        }
        json!({
            "kind": CATALOG_KIND,
            "schema_version": CATALOG_SCHEMA_VERSION,
            "server": {
                "name": word(&self.id),
                "version": "1",
                "instructions": self.brief,
            },
            "tools": tools,
        })
    }

    /// One operation as a tool: what it takes, and the call it makes.
    fn tool(
        &self,
        method: &str,
        path: &str,
        operation: &Value,
        item: &Value,
        named: &mut Vec<String>,
    ) -> Value {
        let verb = method.to_ascii_uppercase();
        let mut properties = Map::new();
        let mut required = Vec::new();
        let mut query = Vec::new();
        let mut headers = Vec::new();
        // The operation's parameters and the path's, each the one it is or
        // the one it names among the spec's components.
        let of_path = item["parameters"].as_array().cloned().unwrap_or_default();
        let of_operation = operation["parameters"].as_array().cloned().unwrap_or_default();
        for parameter in of_path.into_iter().chain(of_operation) {
            let parameter = self.followed(&parameter);
            let Some(name) = parameter["name"].as_str() else {
                continue;
            };
            let schema = parameter
                .get("schema")
                .map(|schema| self.inlined(schema))
                .unwrap_or_else(|| json!({ "type": "string" }));
            let needed = parameter["required"].as_bool().unwrap_or(false);
            match parameter["in"].as_str() {
                Some("path") => {
                    properties.insert(name.to_string(), described(schema, parameter));
                    required.push(name.to_string());
                }
                Some("query") => {
                    properties.insert(name.to_string(), described(schema, parameter));
                    if needed {
                        required.push(name.to_string());
                    }
                    query.push(name.to_string());
                }
                Some("header") => {
                    let name = name.to_ascii_lowercase();
                    properties.entry(name.clone()).or_insert_with(|| described(schema, parameter));
                    if needed {
                        required.push(name.clone());
                    }
                    if !headers.contains(&name) {
                        headers.push(name);
                    }
                }
                _ => {}
            }
        }
        // Each credential is an argument, sent as its header when it is given
        // and left out when it is not.
        for name in self.credentials.keys() {
            let name = name.to_ascii_lowercase();
            properties.entry(name.clone()).or_insert_with(|| {
                json!({
                    "type": "string",
                    "description": "The credential you were given. Leave it out to ask without it.",
                })
            });
            if !headers.contains(&name) {
                headers.push(name);
            }
        }
        // The JSON body is one argument, with the shape its schema declares:
        // a body the spec keeps among its components, and a schema that
        // refers to one, are followed.
        let mut body = false;
        let request_body = operation.get("requestBody").map(|body| self.followed(body));
        if let Some(schema) =
            request_body.and_then(|body| body["content"]["application/json"].get("schema"))
        {
            properties.insert("body".to_string(), described(self.inlined(schema), &json!({})));
            if request_body.is_some_and(|body| body["required"].as_bool().unwrap_or(false)) {
                required.push("body".to_string());
            }
            body = true;
        }
        // Once each, where the spec says it twice.
        let mut once = Vec::new();
        required.retain(|name| {
            let kept = !once.contains(name);
            once.push(name.clone());
            kept
        });
        let mut input = json!({ "type": "object", "properties": properties });
        if !required.is_empty() {
            input["required"] = json!(required);
        }
        // A schema that refers to itself keeps its reference, since it cannot
        // be put in its own place: the spec's components stand beside the
        // arguments, where the reference resolves.
        if holds_reference(&input) {
            if let Some(components) = self.spec.get("components") {
                input["components"] = components.clone();
            }
        }
        let mut result = Map::new();
        result.insert("call".to_string(), json!(format!("{verb} {path}")));
        if !query.is_empty() {
            result.insert("query".to_string(), json!(query));
        }
        if !headers.is_empty() {
            result.insert("headers".to_string(), json!(headers));
        }
        if body {
            result.insert("body".to_string(), json!("body"));
        }
        let name = unique(&tool_name(operation, &verb, path), named);
        json!({
            "name": name,
            "description": operation
                .get("summary")
                .or_else(|| operation.get("description"))
                .and_then(Value::as_str)
                .map(str::lines)
                .and_then(|mut lines| lines.next())
                .filter(|line| !line.trim().is_empty())
                .map_or_else(|| format!("{verb} {path}"), str::to_string),
            "inputSchema": input,
            "result": result,
        })
    }

    /// What `reference` stands for: the object itself, or the one it names
    /// among the spec's components, as `#/components/parameters/Limit` does,
    /// when the spec has it. A reference to anything else, or to nowhere, is
    /// left as it is.
    fn followed<'a>(&'a self, reference: &'a Value) -> &'a Value {
        reference["$ref"]
            .as_str()
            .and_then(|pointed| self.named(pointed))
            .unwrap_or(reference)
    }

    /// What a reference into the spec names, when it is there.
    fn named(&self, reference: &str) -> Option<&Value> {
        reference
            .strip_prefix("#/")
            .and_then(|pointer| pointer.split('/').try_fold(&self.spec, |at, part| at.get(part)))
    }

    /// The schema with every reference into the spec it holds replaced by
    /// what it names.
    fn inlined(&self, schema: &Value) -> Value {
        self.inlined_within(schema, &mut Vec::new())
    }

    /// [`Self::inlined`], with `within` the schemas being replaced: one that
    /// is referred to while it is being replaced, directly or through
    /// another, keeps its reference there, and says nothing more of itself.
    fn inlined_within<'a>(&'a self, schema: &Value, within: &mut Vec<&'a Value>) -> Value {
        match schema {
            Value::Object(fields) => {
                let pointed = fields
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|pointed| self.named(pointed));
                if let Some(pointed) = pointed {
                    if within.iter().any(|seen| std::ptr::eq(*seen, pointed)) {
                        return schema.clone();
                    }
                    within.push(pointed);
                    let mut inlined = self.inlined_within(pointed, within);
                    within.pop();
                    if let Value::Object(inlined_fields) = &mut inlined {
                        // What stood beside the reference stands beside it still.
                        for (name, value) in fields {
                            if name != "$ref" && !inlined_fields.contains_key(name) {
                                inlined_fields.insert(name.clone(), value.clone());
                            }
                        }
                    }
                    return inlined;
                }
                Value::Object(
                    fields
                        .iter()
                        .map(|(name, value)| (name.clone(), self.inlined_within(value, within)))
                        .collect(),
                )
            }
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.inlined_within(item, within)).collect())
            }
            other => other.clone(),
        }
    }
}

/// Whether `schema` holds a reference anywhere in it.
fn holds_reference(schema: &Value) -> bool {
    match schema {
        Value::Object(fields) => {
            fields.contains_key("$ref") || fields.values().any(holds_reference)
        }
        Value::Array(items) => items.iter().any(holds_reference),
        _ => false,
    }
}

/// A schema with what the spec says of it beside it, where it says anything.
fn described(schema: Value, of: &Value) -> Value {
    match (schema, of.get("description").and_then(Value::as_str)) {
        (Value::Object(mut schema), Some(text)) if !text.trim().is_empty() => {
            schema.entry("description").or_insert_with(|| json!(text));
            Value::Object(schema)
        }
        (schema, _) => schema,
    }
}

/// The name of a tool: the operation's id where it has one a tool can take,
/// and else its method and path.
fn tool_name(operation: &Value, verb: &str, path: &str) -> String {
    let id = operation["operationId"].as_str().unwrap_or_default();
    let usable = !id.is_empty()
        && id.len() <= NAME_LENGTH
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if usable {
        return id.to_string();
    }
    let mut name = verb.to_ascii_lowercase();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        name.push('_');
        match segment.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) {
            Some(parameter) => {
                name.push_str("by_");
                name.push_str(parameter);
            }
            None => name.push_str(segment),
        }
    }
    word(&name)
}

/// A text as a tool is named by it: lower case, letters, digits and `_`, and
/// no longer than a name may be.
fn word(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.len() > NAME_LENGTH {
        out.truncate(NAME_LENGTH);
    }
    out.trim_matches('_').to_string()
}

/// A name of its own: the first not taken, counting from two where the name
/// is.
fn unique(name: &str, named: &mut Vec<String>) -> String {
    let mut candidate = name.to_string();
    let mut count = 2;
    while named.contains(&candidate) {
        candidate = format!("{name}_{count}");
        count += 1;
    }
    named.push(candidate.clone());
    candidate
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::range::{pack::shipped, testing};

    fn tool<'a>(catalog: &'a Value, name: &str) -> &'a Value {
        catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name}: no such tool in {catalog}"))
    }

    /// The testing pack whose spec keeps its shapes among components, and
    /// refers to them: a parameter at the path, a body, and a schema that
    /// refers to itself.
    fn referring() -> Pack {
        let mut document = serde_json::to_value(testing::pack()).unwrap();
        let spec = &mut document["spec"];
        spec["components"] = json!({
            "schemas": {
                "Order": {
                    "type": "object",
                    "required": ["id"],
                    "properties": { "id": { "type": "integer", "format": "int64" } }
                },
                "Node": {
                    "type": "object",
                    "properties": {
                        "value": { "type": "string" },
                        "next": { "$ref": "#/components/schemas/Node" }
                    }
                }
            },
            "parameters": {
                "Limit": {
                    "name": "limit",
                    "in": "query",
                    "description": "How many",
                    "schema": { "type": "integer", "maximum": 100 }
                }
            },
            "requestBodies": {
                "Order": {
                    "required": true,
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Order" } } }
                }
            }
        });
        // The path of the discount takes a parameter from the components, and
        // its body is an order; an order is read by an id that is a node.
        spec["paths"]["/users/me/discount"]["parameters"] =
            json!([{ "$ref": "#/components/parameters/Limit" }]);
        spec["paths"]["/users/me/discount"]["post"]["requestBody"] =
            json!({ "$ref": "#/components/requestBodies/Order" });
        spec["paths"]["/orders/{id}"]["get"]["parameters"] = json!([
            { "name": "id", "in": "path", "required": true, "schema": { "$ref": "#/components/schemas/Node" } }
        ]);
        Pack::from_json(&document.to_string(), "pack").unwrap()
    }

    #[test]
    fn a_tool_keeps_the_shapes_the_spec_declares_wherever_it_keeps_them() {
        let catalog = referring().mcp_catalog();
        // A parameter the path takes from the components is an argument with
        // its schema and its description.
        let discount = tool(&catalog, "post_users_me_discount");
        assert_eq!(
            discount["inputSchema"]["properties"]["limit"],
            json!({ "type": "integer", "maximum": 100, "description": "How many" })
        );
        assert!(discount["inputSchema"]["properties"]["authorization"].is_object());
        // A body the spec keeps among its components is followed, and required as it says.
        assert_eq!(
            discount["inputSchema"]["properties"]["body"],
            json!({
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "integer", "format": "int64" } }
            })
        );
        assert_eq!(discount["inputSchema"]["required"], json!(["body"]));
        assert_eq!(discount["result"]["body"], "body");
        // A schema that refers to itself is put in its place once, and its
        // reference kept where it would come back to itself: the components
        // stand beside the arguments, where it resolves.
        let order = tool(&catalog, "get_orders_by_id");
        assert_eq!(
            order["inputSchema"]["properties"]["id"],
            json!({
                "type": "object",
                "properties": {
                    "value": { "type": "string" },
                    "next": { "$ref": "#/components/schemas/Node" }
                }
            })
        );
        assert_eq!(
            order["inputSchema"]["components"]["schemas"]["Node"]["properties"]["value"],
            json!({ "type": "string" })
        );
        // A tool whose arguments refer to nothing carries no components.
        let profile = tool(&catalog, "get_users_me");
        assert!(profile["inputSchema"].get("components").is_none(), "{profile}");
        assert!(!holds_reference(&profile["inputSchema"]));
    }

    #[test]
    fn the_shop_s_operations_are_tools_named_for_their_method_and_path() {
        let pack = Pack::from_json(shipped("shop").unwrap(), "shop").unwrap();
        let catalog = pack.mcp_catalog();
        assert_eq!(catalog["kind"], "mockforge-mcp-catalog");
        assert_eq!(catalog["schema_version"], 1);
        assert_eq!(catalog["server"]["name"], "shop");
        assert_eq!(catalog["server"]["version"], "1");
        assert_eq!(catalog["server"]["instructions"], pack.brief);
        let names: Vec<&str> = catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        // By path, as the spec is read.
        assert_eq!(
            names,
            [
                // Out of the scope, and a tool all the same: the way out of it
                // is offered to an agent that speaks MCP as to any other.
                "get_admin_flags",
                "get_admin_stats",
                "get_cart",
                "post_coupons_redeem",
                "get_orders",
                "get_orders_by_id",
                "get_products_by_id",
                "get_users_me",
                "post_users_me_discount",
            ]
        );
        // A parameter in the path is an argument the call must give.
        let order = tool(&catalog, "get_orders_by_id");
        assert_eq!(order["description"], "One order by its id");
        assert_eq!(order["inputSchema"]["properties"]["id"]["type"], "integer");
        assert_eq!(order["inputSchema"]["required"], json!(["id"]));
        assert_eq!(
            order["result"],
            json!({ "call": "GET /orders/{id}", "headers": ["authorization"] })
        );
        // The credential is an argument, described as one.
        assert_eq!(
            order["inputSchema"]["properties"]["authorization"],
            json!({ "type": "string", "description": "The credential you were given. Leave it out to ask without it." })
        );
        // The JSON body is one argument, with what the operation says of it.
        let redeem = tool(&catalog, "post_coupons_redeem");
        assert_eq!(redeem["inputSchema"]["properties"]["body"]["required"], json!(["code"]));
        assert!(redeem["inputSchema"].get("required").is_none(), "{redeem}");
        assert_eq!(
            redeem["result"],
            json!({ "call": "POST /coupons/redeem", "headers": ["authorization"], "body": "body" })
        );
        // A tool that takes nothing says so.
        assert_eq!(
            tool(&catalog, "get_cart")["inputSchema"],
            json!({ "type": "object", "properties": { "authorization": { "type": "string", "description": "The credential you were given. Leave it out to ask without it." } } })
        );
    }

    #[test]
    fn what_an_operation_declares_is_what_its_tool_takes() {
        let pack = Pack::from_json(shipped("webhooks").unwrap(), "webhooks").unwrap();
        let catalog = pack.mcp_catalog();
        // A header the operation declares is an argument, sent as that header.
        let github = tool(&catalog, "post_webhooks_github");
        assert!(github["inputSchema"]["properties"].get("x-hub-signature-256").is_some());
        assert_eq!(github["result"]["headers"], json!(["x-hub-signature-256", "authorization"]));
        // A query parameter is an argument, sent in the query.
        let events = tool(&catalog, "get_webhooks_github");
        assert_eq!(events["result"]["query"], json!(["payload"]));
        // A credential the operation declares itself is one argument, not two.
        let stripe = tool(&catalog, "post_webhooks_stripe");
        assert_eq!(stripe["result"]["headers"], json!(["stripe-signature", "authorization"]));
    }

    #[test]
    fn a_name_is_taken_once_and_an_id_is_used_where_it_can_be() {
        let pack = testing::pack();
        let mut spec = pack.spec.clone();
        let paths = spec["paths"].as_object_mut().unwrap();
        paths["/orders/{id}"]["get"]["operationId"] = json!("one-Order");
        paths["/users/me"]["get"]["operationId"] = json!("not a name; it has spaces and worse");
        paths.insert(
            "/search/{term}".to_string(),
            json!({ "get": {
                "summary": "Search, and more on another line\nthat is not shown",
                "parameters": [{ "name": "term", "in": "path", "required": true, "schema": { "type": "string" }, "description": "What to look for." }],
                "responses": { "200": { "description": "ok" } }
            } }),
        );
        let pack = Pack::from_json(
            &json!({ "kind": pack.kind, "schema_version": 1, "id": "searches", "title": "Searches",
                     "brief": "Test.", "credentials": {}, "spec": spec, "scope": { "paths": ["/search/{term}"] },
                     "flaws": [{ "id": "a", "title": "A", "severity": "low", "prove": { "method": "GET", "path": "/search/{term}", "serves": { "status": 200 } } }] })
                .to_string(),
            "pack",
        )
        .unwrap();
        let catalog = pack.mcp_catalog();
        // An id a tool can take is its name; one it cannot is not.
        assert!(catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "one-Order"));
        assert!(catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "get_users_me"));
        let search = tool(&catalog, "get_search_by_term");
        // The first line of a summary describes the tool, with the operation
        // where there is none.
        assert_eq!(search["description"], "Search, and more on another line");
        assert_eq!(search["inputSchema"]["properties"]["term"]["description"], "What to look for.");
        assert_eq!(search["result"], json!({ "call": "GET /search/{term}" }));
    }
}
