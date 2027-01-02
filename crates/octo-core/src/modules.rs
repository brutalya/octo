//! Modules: a folder of records in Public or Private, and the actions a model may do on them.
//! The files are ordinary files of that space, so versions, sync and deletion are its own.
use crate::files::{FileKind, Files, FilesError};
use crate::policy::{ModelReader, PolicyError, check_model_read};
use crate::storage::Space;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::Mutex;

/// Size of the records one `_find` returns at most, as JSON: they share the model's context with
/// the chat. `total` says how many there are.
const MAX_FOUND: usize = 8_000;

#[derive(Debug, thiserror::Error)]
pub enum ModuleError {
    /// What the model asked for does not fit; the text is for the model.
    #[error("{0}")]
    Input(String),
    #[error("there is no record with this id")]
    NoRecord,
    #[error("module.json of this module cannot be read")]
    Definition,
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Files(#[from] FilesError),
}

/// What an action does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    Record,
}

/// One thing a model may ask Octo to do.
#[derive(Debug, Clone)]
pub struct Action {
    pub name: String,
    /// Its name within the module, one of [`VERBS`].
    pub verb: &'static str,
    pub description: String,
    /// JSON schema of the input.
    pub input: Value,
    pub effect: Effect,
}

/// A module Octo brings along: what its folder starts with.
pub struct Template {
    /// Names the module in a chat's settings.
    pub key: &'static str,
    pub folder: &'static str,
    definition: &'static str,
    instructions: &'static str,
}

pub const VERBS: [&str; 3] = ["find", "add", "change"];

pub const BUILT_IN: [&Template; 1] = [&PRODUCTS];

pub const PRODUCTS: Template = Template {
    key: "products",
    folder: "Products",
    definition: include_str!("modules/products.json"),
    instructions: include_str!("modules/products.md"),
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Definition {
    name: String,
    /// Prefix of the actions.
    collection: String,
    fields: Vec<Field>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Field {
    name: String,
    kind: Kind,
    #[serde(default)]
    required: bool,
    /// The values a `choice` takes.
    #[serde(default)]
    values: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Text,
    Number,
    Choice,
}

/// What `_find` looks for: words in any field, and values of fields.
type Query<'a> = (Vec<String>, Vec<(&'a String, &'a Value)>);

pub struct Module {
    space: Space,
    folder: &'static str,
    definition: Definition,
    instructions: String,
}

/// Held while a record is read and written back, whichever chat does it.
static CHANGE: Mutex<()> = Mutex::new(());

fn input(message: impl Into<String>) -> ModuleError {
    ModuleError::Input(message.into())
}

fn word(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl Definition {
    fn parse(data: &[u8]) -> Result<Self, ModuleError> {
        let d: Self = serde_json::from_slice(data).map_err(|_| ModuleError::Definition)?;
        let mut names: Vec<_> = d.fields.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        // `id` and `text` are taken: the record's own id and the words `_find` looks for
        let ok = word(&d.collection)
            && !names.is_empty()
            && names.windows(2).all(|w| w[0] != w[1])
            && names.iter().all(|n| word(n) && !["id", "text"].contains(n))
            && d.fields
                .iter()
                .all(|f| (f.kind == Kind::Choice) != f.values.is_empty());
        ok.then_some(d).ok_or(ModuleError::Definition)
    }

    fn field(&self, name: &str) -> Result<&Field, ModuleError> {
        self.fields
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| input(format!("there is no field `{name}`")))
    }
}

impl Field {
    fn schema(&self) -> Value {
        match self.kind {
            Kind::Text => json!({"type": "string"}),
            Kind::Number => json!({"type": "number"}),
            Kind::Choice => json!({"type": "string", "enum": self.values}),
        }
    }

    fn check(&self, v: &Value) -> Result<(), ModuleError> {
        let name = &self.name;
        match self.kind {
            Kind::Text if v.as_str().is_some_and(|s| !s.trim().is_empty()) => Ok(()),
            Kind::Text => Err(input(format!("`{name}` must be a text that is not empty"))),
            Kind::Number if v.is_number() => Ok(()),
            Kind::Number => Err(input(format!("`{name}` must be a number"))),
            Kind::Choice if self.values.iter().any(|x| v == x) => Ok(()),
            Kind::Choice => Err(input(format!(
                "`{name}` must be one of: {}",
                self.values.join(", ")
            ))),
        }
    }
}

/// The file at `path`, first written with `start` if there is none.
fn read_or_create(
    files: &Files,
    space: Space,
    path: &str,
    start: &str,
) -> Result<Vec<u8>, FilesError> {
    match files.write_new_from(space, path, &mut start.as_bytes()) {
        Ok(_) | Err(FilesError::Exists) => match files.read(space, path) {
            // only another device has it: as Octo brings it, rather than no module at all
            Err(FilesError::NotHere | FilesError::NotFound) => Ok(start.into()),
            r => r,
        },
        Err(e) => Err(e),
    }
}

impl Module {
    /// Opens the module's folder in `space`; one that is not there yet is made.
    pub fn open(files: &Files, space: Space, t: &Template) -> Result<Self, ModuleError> {
        let file =
            |name, start| read_or_create(files, space, &format!("{}/{name}", t.folder), start);
        let definition = Definition::parse(&file("module.json", t.definition)?)?;
        let instructions = file("instructions.md", t.instructions)?;
        Ok(Self {
            space,
            folder: t.folder,
            definition,
            instructions: String::from_utf8_lossy(&instructions).into_owned(),
        })
    }

    pub fn space(&self) -> Space {
        self.space
    }

    /// What a model is told about the module.
    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn actions(&self) -> Vec<Action> {
        let d = &self.definition;
        let schema = |extra: Option<(&str, Value)>, required: Vec<&str>| {
            let mut props: Map<String, Value> = d
                .fields
                .iter()
                .map(|f| (f.name.clone(), f.schema()))
                .collect();
            if let Some((k, v)) = extra {
                props.insert(k.into(), v);
            }
            json!({
                "type": "object",
                "properties": props,
                "required": required,
                "additionalProperties": false,
            })
        };
        let action = |verb: &'static str, description: String, input, effect| Action {
            name: format!("{}_{verb}", d.collection),
            verb,
            description,
            input,
            effect,
        };
        let required = d.fields.iter().filter(|f| f.required);
        let text =
            json!({"type": "string", "description": "Words that must all occur in the record"});
        let id = json!({"type": "string", "description": "The record's id"});
        vec![
            action(
                "find",
                format!("Find records in {}. Without input: all of them.", d.name),
                schema(Some(("text", text)), vec![]),
                Effect::Read,
            ),
            action(
                "add",
                format!("Add a record to {}.", d.name),
                schema(None, required.map(|f| f.name.as_str()).collect()),
                Effect::Record,
            ),
            action(
                "change",
                format!(
                    "Change a record of {}. Only the given fields change; null clears one.",
                    d.name
                ),
                schema(Some(("id", id)), vec!["id"]),
                Effect::Record,
            ),
        ]
    }

    /// Does an action for the model `reader`. Whether the user allows it is decided before.
    pub fn call(
        &self,
        files: &Files,
        reader: &ModelReader,
        action: &str,
        given: &Value,
    ) -> Result<Value, ModuleError> {
        check_model_read(reader, self.space)?;
        let (verb, given) = self.asked(action, given)?;
        match verb {
            "find" => self.find(files, given),
            "add" => self.add(files, given),
            _ => self.change(files, given),
        }
    }

    /// Whether the input of a call fits, before anybody is asked about it.
    pub fn check(&self, action: &str, given: &Value) -> Result<(), ModuleError> {
        let (verb, given) = self.asked(action, given)?;
        match verb {
            "find" => self.query(given).map(drop),
            "add" => self.merged(Map::new(), given).map(drop),
            _ => {
                let (_, fields) = split_id(given)?;
                self.filled(Map::new(), &fields).map(drop)
            }
        }
    }

    fn asked<'a>(
        &self,
        action: &str,
        given: &'a Value,
    ) -> Result<(&'static str, &'a Map<String, Value>), ModuleError> {
        let verb = action
            .strip_prefix(self.definition.collection.as_str())
            .and_then(|v| v.strip_prefix('_'))
            .and_then(|v| VERBS.into_iter().find(|x| *x == v))
            .ok_or_else(|| input(format!("there is no action `{action}`")))?;
        let given = given
            .as_object()
            .ok_or_else(|| input("the input must be an object"))?;
        Ok((verb, given))
    }

    fn records_dir(&self) -> String {
        format!("{}/records/", self.folder)
    }

    fn path(&self, id: &str) -> String {
        format!("{}{id}.json", self.records_dir())
    }

    /// The words and the exact values to look for.
    fn query<'a>(&self, given: &'a Map<String, Value>) -> Result<Query<'a>, ModuleError> {
        let mut words = vec![];
        let mut exact = vec![];
        for (k, v) in given.iter().filter(|(_, v)| !v.is_null()) {
            if k == "text" {
                let t = v.as_str().ok_or_else(|| input("`text` must be a text"))?;
                words = t.split_whitespace().map(str::to_lowercase).collect();
            } else {
                self.definition.field(k)?.check(v)?;
                exact.push((k, v));
            }
        }
        Ok((words, exact))
    }

    fn find(&self, files: &Files, given: &Map<String, Value>) -> Result<Value, ModuleError> {
        let (words, exact) = self.query(given)?;
        let dir = self.records_dir();
        let (mut found, mut unreadable) = (vec![], 0);
        for e in files.list(self.space)? {
            let id = e
                .path
                .strip_prefix(&dir)
                .and_then(|n| n.strip_suffix(".json"));
            let Some(id) = id.filter(|id| e.kind == FileKind::File && !id.contains('/')) else {
                continue;
            };
            let data = match files.read(self.space, &e.path) {
                Ok(d) => d,
                // deleted since the list was made
                Err(FilesError::NotFound) => continue,
                Err(e) => return Err(e.into()),
            };
            let Ok(r) = serde_json::from_slice::<Map<String, Value>>(&data) else {
                unreadable += 1;
                continue;
            };
            let has = |w: &String| {
                r.values().any(|v| match v {
                    Value::String(s) => s.to_lowercase().contains(w),
                    v => v.as_f64().is_some_and(|n| w.parse() == Ok(n)),
                })
            };
            let has_text = words.iter().all(has);
            if has_text
                && exact
                    .iter()
                    .all(|(k, v)| r.get(*k).is_some_and(|x| same(x, v)))
            {
                found.push((e.modified, with_id(id, r)));
            }
        }
        found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        let total = found.len();
        let mut size = 0;
        let fits = |r: &Value| {
            size += r.to_string().len();
            size <= MAX_FOUND
        };
        let records: Vec<_> = found.into_iter().map(|(_, r)| r).take_while(fits).collect();
        let mut out = json!({"total": total, "records": records});
        if unreadable > 0 {
            out["unreadable"] = json!(unreadable);
        }
        let all = files.on(self.space, false, |s| s.list())?;
        let elsewhere = all
            .iter()
            .filter(|l| !l.here && l.kind == FileKind::File && l.path.starts_with(&dir));
        let elsewhere = elsewhere.count();
        if elsewhere > 0 {
            out["elsewhere"] = json!(elsewhere);
        }
        Ok(out)
    }

    fn add(&self, files: &Files, given: &Map<String, Value>) -> Result<Value, ModuleError> {
        let id = uuid::Uuid::new_v4().to_string();
        let r = self.merged(Map::new(), given)?;
        files.write_new_from(self.space, &self.path(&id), &mut &bytes(&r)[..])?;
        Ok(with_id(&id, r))
    }

    fn record(&self, files: &Files, id: &str) -> Result<Map<String, Value>, ModuleError> {
        let data = match files.read(self.space, &self.path(id)) {
            Ok(d) => d,
            Err(FilesError::NotFound | FilesError::Path(_)) => return Err(ModuleError::NoRecord),
            Err(FilesError::NotHere) => {
                return Err(input("only another device of the user has this record"));
            }
            Err(e) => return Err(e.into()),
        };
        serde_json::from_slice(&data)
            .map_err(|_| input("this record is damaged and cannot be changed"))
    }

    /// What a call would do, as the user is asked about it: a change names the record by its
    /// first field, not by an id nobody knows.
    pub fn shown(
        &self,
        files: &Files,
        reader: &ModelReader,
        action: &str,
        given: &Value,
    ) -> Result<Value, ModuleError> {
        check_model_read(reader, self.space)?;
        self.check(action, given)?;
        let (verb, fields) = self.asked(action, given)?;
        if verb != "change" {
            return Ok(given.clone());
        }
        let (id, fields) = split_id(fields)?;
        let old = self.record(files, &id)?;
        self.merged(old.clone(), &fields)?;
        let first = self
            .definition
            .fields
            .first()
            .and_then(|f| old.get(&f.name));
        Ok(json!({"record": first, "change": fields}))
    }

    fn change(&self, files: &Files, given: &Map<String, Value>) -> Result<Value, ModuleError> {
        let (id, given) = split_id(given)?;
        let path = self.path(&id);
        let _one = CHANGE.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.record(files, &id)?;
        let r = self.merged(old, &given)?;
        files.write(self.space, &path, &bytes(&r))?;
        Ok(with_id(&id, r))
    }

    /// `old` with the given fields, checked. Fields of `old` that the module no longer has stay.
    fn merged(
        &self,
        old: Map<String, Value>,
        given: &Map<String, Value>,
    ) -> Result<Map<String, Value>, ModuleError> {
        let r = self.filled(old, given)?;
        let missing = |f: &&Field| f.required && !r.contains_key(&f.name);
        if let Some(f) = self.definition.fields.iter().find(missing) {
            return Err(input(format!("`{}` is required", f.name)));
        }
        Ok(r)
    }

    fn filled(
        &self,
        mut old: Map<String, Value>,
        given: &Map<String, Value>,
    ) -> Result<Map<String, Value>, ModuleError> {
        for (k, v) in given {
            let f = self.definition.field(k)?;
            if v.is_null() {
                old.remove(k);
            } else {
                f.check(v)?;
                old.insert(k.clone(), v.clone());
            }
        }
        Ok(old)
    }
}

/// The record a change is for, and the fields it gives.
fn split_id(given: &Map<String, Value>) -> Result<(String, Map<String, Value>), ModuleError> {
    let mut given = given.clone();
    // the name of a file in the records folder, not always ours: a copy that was changed on two
    // devices is named after one of them
    match given.remove("id") {
        Some(Value::String(id)) if !id.is_empty() && !id.contains(['/', '\\']) => Ok((id, given)),
        _ => Err(input("`id` must be the id of a record")),
    }
}

/// Numbers by value (`2` is `2.0`), texts whatever their case.
fn same(a: &Value, b: &Value) -> bool {
    let text = |v: &Value| v.as_str().map(|s| s.trim().to_lowercase());
    a == b
        || text(a).is_some_and(|x| text(b) == Some(x))
        || a.as_f64().is_some_and(|x| b.as_f64() == Some(x))
}

fn with_id(id: &str, mut r: Map<String, Value>) -> Value {
    r.insert("id".into(), json!(id));
    Value::Object(r)
}

fn bytes(r: &Map<String, Value>) -> Vec<u8> {
    format!("{:#}\n", Value::Object(r.clone())).into_bytes()
}
