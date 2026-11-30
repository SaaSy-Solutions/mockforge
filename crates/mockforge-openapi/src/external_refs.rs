//! A `$ref` that points to another file. A large API is often written in
//! several: `../common/schemas.yaml#/components/schemas/Order`. The mock, the
//! MCP tools and every other reader of a spec work on one document, so a spec
//! read from a file takes the others in as it is read ([`bundle`]). What an
//! external reference names among a file's components is copied into the
//! spec's own, under a name that says which file it came from, and the
//! reference is made local; a reference back to it, from any file, finds that
//! copy and never goes round again. What it names outside components, a path
//! item for instance, is put in the reference's place.
//!
//! A reference to an address is not followed, and one that cannot be read is
//! left as it stands and said: the spec reads as far as it can, as it did
//! before, and the reason is in what [`bundle`] returns.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Map, Value};

/// How many files one spec may take in. More is a reference that goes on to
/// another file, and another, by mistake.
const FILES: usize = 256;

/// The kinds of component an OpenAPI 3 document holds, by the key they are
/// under in `components`. A reference to one is taken into the spec's own
/// components; anything else a reference names is put in its place.
const KINDS: [&str; 9] = [
    "schemas",
    "responses",
    "parameters",
    "examples",
    "requestBodies",
    "headers",
    "securitySchemes",
    "links",
    "callbacks",
];

/// A reference that was followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Followed {
    /// The reference as it was written.
    pub reference: String,
    /// Where it stood, as a JSON pointer into the spec.
    pub at: String,
    /// What stands there now: the local reference it was made into, or
    /// `inlined`.
    pub now: String,
}

/// A reference left as it stood, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unresolved {
    /// The reference as it was written.
    pub reference: String,
    /// Where it stands, as a JSON pointer into the spec.
    pub at: String,
    /// Why it was not followed.
    pub why: String,
}

/// What became of the external references of a spec.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bundled {
    /// The files taken in, by their paths.
    pub files: Vec<PathBuf>,
    /// Each reference followed, in the order they were met, those inside
    /// what was taken in among them.
    pub followed: Vec<Followed>,
    /// Each reference left as it stands.
    pub unresolved: Vec<Unresolved>,
}

impl Unresolved {
    /// One line that says which reference, where, and why it was left.
    pub fn said(&self) -> String {
        format!("`{}` at {} was left as it stands: {}", self.reference, self.at, self.why)
    }
}

impl Bundled {
    /// Whether anything was taken in.
    pub fn anything(&self) -> bool {
        !self.followed.is_empty()
    }

    /// How much was taken in, in a line; nothing when nothing was.
    pub fn summary(&self) -> Option<String> {
        if self.followed.is_empty() {
            return None;
        }
        Some(format!(
            "{} reference(s) to other file(s) followed: {}",
            self.followed.len(),
            self.files
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// What the log says of it: how much was taken in, then one line for each
    /// reference left as it stands. Nothing when nothing was followed.
    pub fn said(&self) -> Vec<String> {
        let Some(summary) = self.summary() else {
            return Vec::new();
        };
        let mut said = vec![summary];
        said.extend(self.unresolved.iter().map(Unresolved::said));
        said
    }
}

/// Take in every reference of `document` that names another file. `file` is
/// the file `document` was read from: a reference is read relative to the
/// file it stands in, and the first of them relative to that file's
/// directory. A document that is not an object is left as it is.
pub fn bundle(document: &mut Value, file: &Path) -> Bundled {
    let Value::Object(map) = &*document else {
        return Bundled::default();
    };
    let base = file
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let existing: HashMap<String, BTreeSet<String>> = map
        .get("components")
        .and_then(Value::as_object)
        .map(|components| {
            components
                .iter()
                .filter_map(|(kind, names)| {
                    Some((kind.clone(), names.as_object()?.keys().cloned().collect()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut bundler = Bundler {
        files: vec![Loaded {
            path: None,
            dir: base.to_path_buf(),
        }],
        documents: HashMap::new(),
        hoisted: HashMap::new(),
        existing,
        taken: HashMap::new(),
        out: Bundled::default(),
    };
    let mut at = String::new();
    bundler.walk(document, 0, &mut at);
    // What was taken in is put among the spec's components only now, while
    // nothing of the spec is borrowed.
    if !bundler.taken.is_empty() {
        let Some(map) = document.as_object_mut() else {
            return bundler.out;
        };
        let components = match map.entry("components").or_insert_with(|| json!({})).as_object_mut()
        {
            Some(components) => components,
            None => return bundler.out,
        };
        for (kind, entries) in bundler.taken {
            if !components.get_mut(&kind).is_some_and(|value| value.is_object()) {
                components.insert(kind.clone(), json!({}));
            }
            if let Some(names) = components.get_mut(&kind).and_then(Value::as_object_mut) {
                names.extend(entries);
            }
        }
    }
    bundler.out
}

/// A file the spec took in, or the spec itself: what its references are read
/// against.
struct Loaded {
    /// The file's path; none for the spec itself.
    path: Option<PathBuf>,
    /// The directory its relative references are read from.
    dir: PathBuf,
}

/// One walk over a spec.
struct Bundler {
    /// The files met, the spec itself first.
    files: Vec<Loaded>,
    /// The documents read, by file, so that a file is read once.
    documents: HashMap<usize, Value>,
    /// What was taken into the spec's components, by the file and the place
    /// in it it came from, and the name it was given.
    hoisted: HashMap<(usize, String), String>,
    /// The names the spec's components had before, by kind.
    existing: HashMap<String, BTreeSet<String>>,
    /// What was taken in, by kind and the name it was given.
    taken: HashMap<String, Map<String, Value>>,
    out: Bundled,
}

/// What a reference names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Named {
    /// A place in the document it stands in: the pointer as written, or none
    /// for the whole of it.
    Local(Option<String>),
    /// A place in another file: the file, and the pointer in it as written.
    File(String, Option<String>),
    /// An address.
    Address,
}

impl Named {
    /// What `reference` names.
    fn parse(reference: &str) -> Self {
        if let Some(rest) = reference.strip_prefix('#') {
            return Self::Local(pointer(rest));
        }
        if reference.contains("://") {
            return Self::Address;
        }
        match reference.split_once('#') {
            Some((file, fragment)) => Self::File(file.to_string(), pointer(fragment)),
            None => Self::File(reference.to_string(), None),
        }
    }
}

/// A pointer as written, without its slash; none for an empty one.
fn pointer(fragment: &str) -> Option<String> {
    (!fragment.is_empty()).then(|| fragment.trim_start_matches('/').to_string())
}

/// One token of a pointer, as JSON writes it: `~0` is `~` and `~1` is `/`.
fn token(part: &str) -> String {
    part.replace("~1", "/").replace("~0", "~")
}

/// What `pointer` names in `document`, when it is there.
fn lookup<'a>(document: &'a Value, pointer: &str) -> Option<&'a Value> {
    pointer
        .split('/')
        .filter(|part| !part.is_empty())
        .try_fold(document, |at, part| at.get(token(part)))
}

/// Whether `pointer` names a component of `document`, and which: where it is
/// in that document, the kind of component it is in the spec's terms, and its
/// name. A Swagger 2.0 file's `definitions`, `parameters` and `responses` are
/// its components.
fn component(document: &Value, pointer: &str) -> Option<(String, &'static str, String)> {
    let swagger = document.get("swagger").is_some();
    let mut parts = pointer.split('/');
    let (kind, name) = match (parts.next(), parts.next()) {
        (Some("components"), Some(kind)) => {
            (*KINDS.iter().find(|known| **known == kind)?, parts.next()?)
        }
        (Some("definitions"), Some(name)) if swagger => ("schemas", name),
        (Some("parameters"), Some(name)) if swagger => ("parameters", name),
        (Some("responses"), Some(name)) if swagger => ("responses", name),
        _ => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((pointer.to_string(), kind, token(name)))
}

/// A name a file gives the components taken in from it: its file name without
/// its extension, as a word.
fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

impl Bundler {
    /// Follow every reference under `subtree`, which stands in the file
    /// `owner`: its references are read against that file, and the ones in
    /// its own components are taken in. `at` is where it stands in the spec.
    fn walk(&mut self, subtree: &mut Value, owner: usize, at: &mut String) {
        match subtree {
            Value::Object(map) => {
                let reference = map.get("$ref").and_then(Value::as_str).map(str::to_string);
                if let Some(reference) = reference {
                    self.reference(subtree, &reference, owner, at);
                    return;
                }
                for (key, child) in map.iter_mut() {
                    let mark = at.len();
                    at.push('/');
                    at.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    self.walk(child, owner, at);
                    at.truncate(mark);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    let mark = at.len();
                    at.push_str(&format!("/{index}"));
                    self.walk(item, owner, at);
                    at.truncate(mark);
                }
            }
            _ => {}
        }
    }

    /// Follow the reference that stands at `place`. A reference of the spec
    /// to its own components is left as it is; any other is followed, or left
    /// and said.
    fn reference(&mut self, place: &mut Value, reference: &str, owner: usize, at: &str) {
        let named = Named::parse(reference);
        // The file the reference is read from, and what it names in it.
        let (file, pointer) = match &named {
            // The spec's reference to its own components: nothing to do.
            Named::Local(_) if owner == 0 => return,
            Named::Local(Some(pointer)) => (owner, Some(pointer.clone())),
            Named::Local(None) => {
                self.left(
                    reference,
                    at,
                    "it names the whole of a file, which cannot be put in its place",
                );
                return;
            }
            Named::File(file, pointer) => match self.load(file, owner) {
                Ok(file) => (file, pointer.clone()),
                Err(why) => {
                    self.left(reference, at, &why);
                    return;
                }
            },
            Named::Address => {
                self.left(
                    reference,
                    at,
                    "a reference to an address is not followed: only files are read",
                );
                return;
            }
        };
        let Some(document) = self.read(file) else {
            self.left(reference, at, "the file could not be read again");
            return;
        };
        let named_there = pointer.as_deref().and_then(|pointer| component(&document, pointer));
        let Some((there, kind, name)) = named_there else {
            // Not a component: what the reference names is put in its place,
            // the whole file when it names no place in it.
            let Some(target) =
                pointer.as_deref().map_or(Some(&document), |pointer| lookup(&document, pointer))
            else {
                let why = missing(&self.files[file], &pointer);
                self.left(reference, at, &why);
                return;
            };
            let mut taken = target.clone();
            self.walk(&mut taken, file, &mut at.to_string());
            *place = beside(taken, place);
            self.out.followed.push(Followed {
                reference: reference.to_string(),
                at: at.to_string(),
                now: "inlined".to_string(),
            });
            return;
        };
        match self.hoist(file, &there, kind, &name, at) {
            Some(given) => {
                let now = format!("#/components/{kind}/{given}");
                *place = json!({ "$ref": now });
                self.out.followed.push(Followed {
                    reference: reference.to_string(),
                    at: at.to_string(),
                    now,
                });
            }
            None => {
                let why = missing(&self.files[file], &Some(there.to_string()));
                self.left(reference, at, &why);
            }
        }
    }

    /// Take the component at `there` of file `file` into the spec's
    /// components, if it is not there already, and name it: the file's name
    /// and its own, made distinct from what the spec already had. Its own
    /// references are followed first, so what is taken in stands whole; one
    /// that comes back to it finds the name and stops there.
    fn hoist(
        &mut self,
        file: usize,
        there: &str,
        kind: &str,
        name: &str,
        at: &str,
    ) -> Option<String> {
        let key = (file, there.to_string());
        if let Some(given) = self.hoisted.get(&key) {
            return Some(given.clone());
        }
        let target = lookup(&self.read(file)?, there)?.clone();
        let wanted = format!(
            "{}.{}",
            stem(self.files[file].path.as_deref().unwrap_or(Path::new("file"))),
            name
        );
        let taken = self.taken.get(kind);
        let existing = self.existing.get(kind);
        let mut given = wanted.clone();
        let mut next = 2;
        while existing.is_some_and(|names| names.contains(&given))
            || taken.is_some_and(|names| names.contains_key(&given))
        {
            given = format!("{wanted}-{next}");
            next += 1;
        }
        self.hoisted.insert(key, given.clone());
        let mut whole = target;
        self.walk(&mut whole, file, &mut at.to_string());
        self.taken.entry(kind.to_string()).or_default().insert(given.clone(), whole);
        Some(given)
    }

    /// The file `named`, read relative to the one whose references are being
    /// followed. A file met before is met again.
    fn load(&mut self, named: &str, owner: usize) -> Result<usize, String> {
        let path = Path::new(named);
        let path = if path.is_absolute() {
            normalize(path)
        } else {
            normalize(&self.files[owner].dir.join(path))
        };
        if let Some(met) = self.files.iter().position(|file| file.path.as_ref() == Some(&path)) {
            return Ok(met);
        }
        if self.files.len() >= FILES {
            return Err(format!(
                "more than {FILES} files are named, which is more a mistake than a design"
            ));
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("`{}` could not be read: {error}", path.display()))?;
        // Read once here, to say so now if it cannot be, and kept by [`Self::read`].
        read(&text, &path)
            .map_err(|error| format!("`{}` could not be read: {error}", path.display()))?;
        self.out.files.push(path.clone());
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        self.files.push(Loaded {
            path: Some(path),
            dir,
        });
        Ok(self.files.len() - 1)
    }

    /// A file's document, read once.
    fn read(&mut self, file: usize) -> Option<Value> {
        if let Some(document) = self.documents.get(&file) {
            return Some(document.clone());
        }
        let path = self.files[file].path.as_ref()?;
        let document = read(&std::fs::read_to_string(path).ok()?, path).ok()?;
        self.documents.insert(file, document.clone());
        Some(document)
    }

    fn left(&mut self, reference: &str, at: &str, why: &str) {
        self.out.unresolved.push(Unresolved {
            reference: reference.to_string(),
            at: at.to_string(),
            why: why.to_string(),
        });
    }
}

/// What is put in a reference's place: what it named, with whatever stood
/// beside the reference kept over it.
fn beside(taken: Value, place: &Value) -> Value {
    if !taken.is_object() {
        return taken;
    }
    let Some(beside) = place.as_object() else {
        return taken;
    };
    let Value::Object(mut taken) = taken else {
        unreachable!("an object a moment ago");
    };
    for (key, value) in beside {
        if key != "$ref" {
            taken.insert(key.clone(), value.clone());
        }
    }
    Value::Object(taken)
}

/// Why a reference names nothing: where it was looked for.
fn missing(file: &Loaded, pointer: &Option<String>) -> String {
    let named = file
        .path
        .as_ref()
        .map(|path| format!("`{}`", path.display()))
        .unwrap_or_else(|| "the spec".to_string());
    match pointer {
        Some(pointer) => format!("{named} has nothing at `{pointer}`"),
        None => format!("{named} is not an object, and could not be put in the reference's place"),
    }
}

/// A path without `.` in it and with `..` resolved, as far as it can be
/// without touching the disk: two spellings of one file are met as one.
fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    // How many names stand in the path: a `..` takes one away, and stays
    // when there is none to take.
    let mut names = 0usize;
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if names > 0 {
                    normalized.pop();
                    names -= 1;
                } else {
                    normalized.push(component);
                }
            }
            Component::Normal(_) => {
                normalized.push(component);
                names += 1;
            }
            other => normalized.push(other),
        }
    }
    normalized
}

/// A spec as JSON, from its text: JSON when the file says so, and YAML
/// otherwise, which reads JSON too.
fn read(text: &str, path: &Path) -> Result<Value, String> {
    if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
        serde_json::from_str(text).map_err(|error| error.to_string())
    } else {
        let yaml: serde_yaml::Value =
            serde_yaml::from_str(text).map_err(|error| error.to_string())?;
        serde_json::to_value(yaml).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A directory of files for one spec.
    fn files(contents: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in contents {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    /// The spec `text` (YAML), read from `dir` and bundled.
    fn bundled(text: &str, dir: &Path) -> (Value, Bundled) {
        let mut document = read(text, Path::new("spec.yaml")).unwrap();
        let bundled = bundle(&mut document, &dir.join("spec.yaml"));
        (document, bundled)
    }

    const ROOT: &str = r#"
openapi: 3.0.3
info: { title: Orders, version: "1" }
paths:
  /orders:
    parameters:
      - $ref: 'common/parameters.yaml#/components/parameters/PageSize'
    post:
      requestBody:
        $ref: 'common/bodies.yaml#/components/requestBodies/Order'
      responses:
        "200":
          $ref: '#/components/responses/OrderResponse'
        "400":
          $ref: 'common/responses.yaml#/components/responses/Rejected'
  /pets:
    $ref: 'pets.yaml#/paths/~1pets'
components:
  schemas:
    Order:
      $ref: 'common/schemas.yaml#/components/schemas/Order'
    Local:
      type: string
  responses:
    OrderResponse:
      description: ok
      content:
        application/json:
          schema:
            $ref: 'common/schemas.yaml#/components/schemas/Order'
"#;

    #[test]
    fn what_another_file_names_is_taken_in_and_the_reference_is_made_local() {
        let dir = files(&[
            (
                "common/schemas.yaml",
                "components:\n  schemas:\n    Order:\n      type: object\n      required: [id]\n      properties:\n        id: { type: integer }\n        item: { $ref: '#/components/schemas/Item' }\n    Item:\n      type: string\n",
            ),
            ("common/parameters.yaml", "components:\n  parameters:\n    PageSize:\n      name: limit\n      in: query\n      schema: { type: integer, maximum: 100 }\n"),
            ("common/bodies.yaml", "components:\n  requestBodies:\n    Order:\n      required: true\n      content:\n        application/json:\n          schema: { $ref: 'schemas.yaml#/components/schemas/Order' }\n"),
            ("common/responses.yaml", "components:\n  responses:\n    Rejected:\n      description: no\n"),
            ("pets.yaml", "paths:\n  /pets:\n    get:\n      responses:\n        \"200\": { description: ok }\n"),
        ]);
        let (document, bundled) = bundled(ROOT, dir.path());
        // Every reference is local now, and each file's component is in the
        // spec under the file's name.
        assert_eq!(
            document["paths"]["/orders"]["parameters"][0],
            json!({ "$ref": "#/components/parameters/parameters.PageSize" })
        );
        assert_eq!(
            document["paths"]["/orders"]["post"]["requestBody"],
            json!({ "$ref": "#/components/requestBodies/bodies.Order" })
        );
        assert_eq!(
            document["paths"]["/orders"]["post"]["responses"]["400"],
            json!({ "$ref": "#/components/responses/responses.Rejected" })
        );
        assert_eq!(
            document["paths"]["/orders"]["post"]["responses"]["200"],
            json!({ "$ref": "#/components/responses/OrderResponse" }),
            "the spec's own reference is left as it is"
        );
        assert_eq!(
            document["components"]["schemas"]["Order"],
            json!({ "$ref": "#/components/schemas/schemas.Order" })
        );
        // What was taken in keeps its shape, and its reference to its own
        // file is made local too.
        assert_eq!(
            document["components"]["schemas"]["schemas.Order"]["properties"]["item"],
            json!({ "$ref": "#/components/schemas/schemas.Item" })
        );
        assert_eq!(document["components"]["schemas"]["schemas.Order"]["required"], json!(["id"]));
        assert_eq!(
            document["components"]["requestBodies"]["bodies.Order"]["content"]["application/json"]
                ["schema"],
            json!({ "$ref": "#/components/schemas/schemas.Order" }),
            "a reference from one taken file to another is read relative to the file it stands in"
        );
        assert_eq!(
            document["components"]["parameters"]["parameters.PageSize"]["schema"],
            json!({ "type": "integer", "maximum": 100 })
        );
        // A path item is not a component: it is put in the reference's place, whole.
        assert_eq!(document["paths"]["/pets"]["get"]["responses"]["200"]["description"], "ok");
        assert!(document["paths"]["/pets"].get("$ref").is_none(), "{document}");
        // What the spec had stays.
        assert_eq!(document["components"]["schemas"]["Local"], json!({ "type": "string" }));
        // And it is said: six references in the spec, two inside what was taken in.
        assert_eq!(bundled.followed.len(), 8, "{:#?}", bundled.followed);
        assert!(bundled.unresolved.is_empty(), "{:?}", bundled.unresolved);
        assert_eq!(bundled.files.len(), 5);
        assert!(bundled.anything());
        let said = bundled.said();
        assert_eq!(said.len(), 1);
        assert!(said[0].starts_with("8 reference(s) to other file(s) followed: "), "{}", said[0]);
        assert!(said[0].ends_with("pets.yaml"), "{}", said[0]);
    }

    #[test]
    fn a_reference_that_comes_back_through_the_files_stops_at_what_was_taken_in() {
        let dir = files(&[
            ("a.yaml", "components:\n  schemas:\n    Node:\n      type: object\n      properties:\n        next: { $ref: 'b.yaml#/components/schemas/Branch' }\n"),
            ("b.yaml", "components:\n  schemas:\n    Branch:\n      type: object\n      properties:\n        back: { $ref: 'a.yaml#/components/schemas/Node' }\n"),
        ]);
        let (document, bundled) = bundled(
            "openapi: 3.0.3\ninfo: { title: T, version: '1' }\npaths: {}\ncomponents:\n  schemas:\n    Start: { $ref: 'a.yaml#/components/schemas/Node' }\n",
            dir.path(),
        );
        assert_eq!(
            document["components"]["schemas"]["Start"],
            json!({ "$ref": "#/components/schemas/a.Node" })
        );
        assert_eq!(
            document["components"]["schemas"]["a.Node"]["properties"]["next"],
            json!({ "$ref": "#/components/schemas/b.Branch" })
        );
        assert_eq!(
            document["components"]["schemas"]["b.Branch"]["properties"]["back"],
            json!({ "$ref": "#/components/schemas/a.Node" })
        );
        assert!(bundled.unresolved.is_empty(), "{:?}", bundled.unresolved);
        assert_eq!(bundled.followed.len(), 3);
    }

    #[test]
    fn a_component_is_taken_once_and_no_taken_name_writes_over_one_that_was_there() {
        let dir = files(&[
            ("types.yaml", "components:\n  schemas:\n    Item: { type: string }\n"),
            ("other/types.yaml", "components:\n  schemas:\n    Item: { type: integer }\n"),
        ]);
        let (document, bundled) = bundled(
            "openapi: 3.0.3\ninfo: { title: T, version: '1' }\npaths: {}\ncomponents:\n  schemas:\n    types.Item: { type: boolean }\n    One: { $ref: 'types.yaml#/components/schemas/Item' }\n    Two: { $ref: './types.yaml#/components/schemas/Item' }\n    Three: { $ref: 'other/../other/types.yaml#/components/schemas/Item' }\n",
            dir.path(),
        );
        // The spec's own `types.Item` is not written over.
        assert_eq!(document["components"]["schemas"]["types.Item"], json!({ "type": "boolean" }));
        assert_eq!(
            document["components"]["schemas"]["One"],
            json!({ "$ref": "#/components/schemas/types.Item-2" })
        );
        // A file met before is met again, however it is spelled.
        assert_eq!(
            document["components"]["schemas"]["Two"],
            json!({ "$ref": "#/components/schemas/types.Item-2" })
        );
        assert_eq!(
            document["components"]["schemas"]["Three"],
            json!({ "$ref": "#/components/schemas/types.Item-3" })
        );
        assert_eq!(document["components"]["schemas"]["types.Item-2"], json!({ "type": "string" }));
        assert_eq!(document["components"]["schemas"]["types.Item-3"], json!({ "type": "integer" }));
        assert_eq!(bundled.followed.len(), 3);
        assert_eq!(bundled.files.len(), 2);
    }

    #[test]
    fn what_cannot_be_followed_is_left_as_it_stands_and_said() {
        let dir = files(&[
            (
                "there.yaml",
                "info: { title: T }\ncomponents:\n  schemas:\n    Here: { type: string }\n",
            ),
            ("item.yaml", "get:\n  responses:\n    \"200\": { description: ok }\n"),
        ]);
        let (document, bundled) = bundled(
            "openapi: 3.0.3\ninfo: { title: T, version: '1' }\npaths:\n  /whole:\n    $ref: 'item.yaml'\ncomponents:\n  schemas:\n    Gone: { $ref: 'nowhere.yaml#/components/schemas/X' }\n    Web: { $ref: 'https://example.com/schemas.yaml#/components/schemas/X' }\n    NotThere: { $ref: 'there.yaml#/components/schemas/NotThere' }\n    NotAComponent: { $ref: 'there.yaml#/info/title' }\n    NotAPlace: { $ref: 'there.yaml#/nowhere' }\n    Fine: { $ref: 'there.yaml#/components/schemas/Here' }\n",
            dir.path(),
        );
        // Left as written.
        assert_eq!(
            document["components"]["schemas"]["Gone"]["$ref"],
            "nowhere.yaml#/components/schemas/X"
        );
        assert_eq!(
            document["components"]["schemas"]["Web"]["$ref"],
            "https://example.com/schemas.yaml#/components/schemas/X"
        );
        assert_eq!(
            document["components"]["schemas"]["NotThere"]["$ref"],
            "there.yaml#/components/schemas/NotThere"
        );
        assert_eq!(document["components"]["schemas"]["NotAPlace"]["$ref"], "there.yaml#/nowhere");
        // What a reference names outside components is put in its place.
        assert_eq!(document["components"]["schemas"]["NotAComponent"], json!("T"));
        assert_eq!(
            document["components"]["schemas"]["Fine"],
            json!({ "$ref": "#/components/schemas/there.Here" })
        );
        let said: Vec<String> = bundled
            .unresolved
            .iter()
            .map(|left| format!("{}: {}", left.at, left.why))
            .collect();
        assert_eq!(said.len(), 4, "{said:#?}");
        let any = |part: &str| said.iter().any(|line| line.contains(part));
        assert!(
            said.iter()
                .any(|line| line.contains("/components/schemas/Gone")
                    && line.contains("nowhere.yaml")),
            "{said:#?}"
        );
        assert!(any("an address"), "{said:#?}");
        assert!(any("has nothing at `components/schemas/NotThere`"), "{said:#?}");
        assert!(any("has nothing at `nowhere`"), "{said:#?}");
        // A reference to a whole file has the file put in its place.
        assert_eq!(document["paths"]["/whole"]["get"]["responses"]["200"]["description"], "ok");
        assert_eq!(bundled.followed.len(), 3);
        let lines = bundled.said();
        assert_eq!(lines.len(), 5);
        assert!(lines[1].starts_with("`nowhere.yaml#/components/schemas/X` at /components/schemas/Gone was left as it stands: "), "{}", lines[1]);
    }

    #[test]
    fn a_swagger_file_is_read_as_components_too_and_json_and_yaml_alike() {
        let dir = files(&[
            ("defs.json", r#"{"swagger": "2.0", "definitions": {"Pet": {"type": "object", "properties": {"name": {"type": "string"}}}}}"#),
            ("pars.yaml", "swagger: '2.0'\nparameters:\n  Limit:\n    name: limit\n    in: query\n    type: integer\n"),
        ]);
        let (document, bundled) = bundled(
            "openapi: 3.0.3\ninfo: { title: T, version: '1' }\npaths: {}\ncomponents:\n  schemas:\n    Pet: { $ref: 'defs.json#/definitions/Pet' }\n  parameters:\n    Limit: { $ref: 'pars.yaml#/parameters/Limit' }\n",
            dir.path(),
        );
        assert_eq!(
            document["components"]["schemas"]["Pet"],
            json!({ "$ref": "#/components/schemas/defs.Pet" })
        );
        assert_eq!(
            document["components"]["schemas"]["defs.Pet"]["properties"]["name"],
            json!({ "type": "string" })
        );
        assert_eq!(
            document["components"]["parameters"]["Limit"],
            json!({ "$ref": "#/components/parameters/pars.Limit" })
        );
        assert!(bundled.unresolved.is_empty(), "{:?}", bundled.unresolved);
    }

    #[test]
    fn a_spec_with_no_external_reference_is_left_as_it_is() {
        let dir = files(&[]);
        let text = "openapi: 3.0.3\ninfo: { title: T, version: '1' }\npaths: {}\ncomponents:\n  schemas:\n    Node:\n      type: object\n      properties:\n        next: { $ref: '#/components/schemas/Node' }\n";
        let (document, bundled) = bundled(text, dir.path());
        assert_eq!(document, read(text, Path::new("spec.yaml")).unwrap());
        assert_eq!(bundled, Bundled::default());
        assert!(!bundled.anything());
        assert!(bundled.said().is_empty());
        // A spec with no components at all gains none, and one that is no
        // object is left alone.
        let mut bare =
            json!({ "openapi": "3.0.3", "info": { "title": "T", "version": "1" }, "paths": {} });
        assert_eq!(bundle(&mut bare, &dir.path().join("spec.yaml")), Bundled::default());
        assert!(bare.get("components").is_none());
        let mut not_a_spec = json!("openapi");
        assert_eq!(bundle(&mut not_a_spec, &dir.path().join("spec.yaml")), Bundled::default());
        assert_eq!(not_a_spec, json!("openapi"));
    }

    #[test]
    fn what_stands_beside_a_reference_stands_beside_what_took_its_place() {
        let dir = files(&[(
            "items.yaml",
            "paths:\n  /items:\n    get:\n      responses:\n        \"200\": { description: ok }\n",
        )]);
        let (document, _) = bundled(
            "openapi: 3.0.3\ninfo: { title: T, version: '1' }\npaths:\n  /items:\n    $ref: 'items.yaml#/paths/~1items'\n    summary: The items\n",
            dir.path(),
        );
        assert_eq!(document["paths"]["/items"]["summary"], "The items");
        assert_eq!(document["paths"]["/items"]["get"]["responses"]["200"]["description"], "ok");
    }

    #[test]
    fn a_pointer_is_read_as_json_writes_it() {
        assert_eq!(
            Named::parse("#/components/schemas/Node"),
            Named::Local(Some("components/schemas/Node".to_string()))
        );
        assert_eq!(Named::parse("#"), Named::Local(None));
        assert_eq!(
            Named::parse("a.yaml#/paths/~1items"),
            Named::File("a.yaml".to_string(), Some("paths/~1items".to_string()))
        );
        assert_eq!(Named::parse("a.yaml"), Named::File("a.yaml".to_string(), None));
        assert_eq!(Named::parse("https://x/y.yaml#/a"), Named::Address);
        let document = json!({ "a": { "b/c": 1, "b": { "c": 2 }, "~": 3 } });
        assert_eq!(lookup(&document, "a/b~1c"), Some(&json!(1)));
        assert_eq!(lookup(&document, "a/b/c"), Some(&json!(2)));
        assert_eq!(lookup(&document, "a/~0"), Some(&json!(3)));
        assert_eq!(lookup(&document, "a/b/d"), None);
        assert_eq!(token("b~1c"), "b/c");
        assert_eq!(token("b~0c"), "b~c");
    }

    #[test]
    fn paths_are_met_by_what_they_are_and_not_by_how_they_are_written() {
        assert_eq!(normalize(Path::new("./a/../b/./c.yaml")), PathBuf::from("b/c.yaml"));
        assert_eq!(normalize(Path::new("../../x.yaml")), PathBuf::from("../../x.yaml"));
        assert_eq!(stem(Path::new("dir/My Schemas.v2.yaml")), "My_Schemas.v2");
    }
}
