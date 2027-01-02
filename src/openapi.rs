//! OpenAPI 3.0 and 3.1 descriptions, read as reqtuitui's tree and environments.
//!
//! The rule: a description becomes one folder named after the API, holding a `.http` file
//! per tag; each operation is a request in the file of its first tag, or directly in the
//! API's folder when it has none. A request is `{{baseUrl}}` and the path, with path
//! parameters as `{{name}}` variables, required query and header parameters filled with
//! their example (else a `{{name}}` variable), a JSON body from the spec's example (else a
//! sample built from its schema), and the Bearer, Basic or API-key auth it asks for as a
//! header or query parameter holding a variable. Each server becomes an environment holding
//! `baseUrl`; the auth variables join every environment as private, empty values. Anything
//! a `.http` file can't hold (other auth, non-JSON bodies, cookies, callbacks, webhooks,
//! external `$ref`s) is left out and named in the report, never dropped without a word.

use std::collections::HashSet;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::models::{
    ApiRequest, BodyType, CollectionItem, EnvVariable, Environment, Folder, HttpMethod, RequestBody,
};
use crate::postman::{Note, folder_name, form_encode, one_line, text};
use crate::workspace;

/// A description as reqtuitui holds it.
#[derive(Debug, Clone)]
pub struct Imported {
    /// The API as one folder.
    pub folder: Folder,
    /// The ids of the folders to write as one `.http` file each: the tags.
    pub file_folders: Vec<String>,
    /// An environment per server.
    pub environments: Vec<Environment>,
    pub notes: Vec<Note>,
}

/// The description in `text`, JSON or YAML, or why it can't be read.
pub fn spec(text: &str) -> Result<Imported, String> {
    let doc = document(text)?;
    version(&doc)?;
    let title = folder_name(
        doc.pointer("/info/title")
            .and_then(Value::as_str)
            .unwrap_or("API"),
    );
    let mut read = Reader::new(&doc);
    let schemes = read.schemes();
    let operations = read.operations(&schemes);
    read.document_notes();
    let (items, file_folders) = grouped(&title, operations);
    let environments = read.environments(&title, &schemes);
    Ok(Imported {
        folder: Folder {
            id: Uuid::new_v4().to_string(),
            name: title,
            items,
        },
        file_folders,
        environments,
        notes: read.into_notes(),
    })
}

/// `text` as a JSON value: JSON when it opens with `{`, else YAML.
fn document(text: &str) -> Result<Value, String> {
    if text.trim_start().starts_with('{') {
        serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))
    } else {
        serde_saphyr::from_str(text).map_err(|e| format!("not valid YAML: {e}"))
    }
}

/// `Ok` for an OpenAPI 3.0 or 3.1 description, else why it can't be imported.
fn version(doc: &Value) -> Result<(), String> {
    if doc.get("swagger").is_some() {
        return Err("this is a Swagger 2.0 description; convert it to OpenAPI 3 first (with swagger2openapi, or editor.swagger.io's Edit → Convert to OpenAPI 3)".into());
    }
    match doc.get("openapi").and_then(Value::as_str) {
        Some(v) if v.starts_with("3.0") || v.starts_with("3.1") => Ok(()),
        Some(v) => Err(format!("OpenAPI {v} can't be imported; only 3.0 and 3.1")),
        None => Err("not an OpenAPI description: it has no \"openapi\" version".into()),
    }
}

// -----------------------------------------
// Operations
// -----------------------------------------

/// The methods a `.http` file and the engine can send, by OpenAPI's name for them.
const METHODS: [(&str, HttpMethod); 7] = [
    ("get", HttpMethod::GET),
    ("put", HttpMethod::PUT),
    ("post", HttpMethod::POST),
    ("delete", HttpMethod::DELETE),
    ("options", HttpMethod::OPTIONS),
    ("head", HttpMethod::HEAD),
    ("patch", HttpMethod::PATCH),
];

/// An operation read: the tag whose file it goes in (none for the API's own), and the
/// request.
type Operation = (Option<String>, ApiRequest);

/// Name–value pairs a request carries: query parameters or headers.
type Pairs = Vec<(String, String)>;

/// What one description's reading has noted so far, and what it needs to keep.
struct Reader<'a> {
    doc: &'a Value,
    notes: Vec<Note>,
    /// Optional query, header and cookie parameters, left out and counted for one note.
    optional: usize,
    /// The security schemes some request uses, so their variables join the environments.
    used: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(doc: &'a Value) -> Self {
        Self {
            doc,
            notes: vec![],
            optional: 0,
            used: vec![],
        }
    }

    fn note(&mut self, at: &str, what: impl Into<String>) {
        self.notes.push(Note {
            at: at.to_string(),
            what: what.into(),
        });
    }

    /// The notes, with the count of optional parameters left out as the last one.
    fn into_notes(mut self) -> Vec<Note> {
        if self.optional > 0 {
            let what = format!(
                "{} optional parameter(s) left out; add the ones you need to the URL or headers",
                self.optional
            );
            self.note("parameters", what);
        }
        self.notes
    }

    /// Every operation in `paths`, in the spec's order, with the notes on each.
    fn operations(&mut self, schemes: &[(String, Scheme)]) -> Vec<Operation> {
        let paths = self.doc.get("paths").and_then(Value::as_object);
        let mut out = vec![];
        for (path, item) in paths.into_iter().flatten() {
            out.extend(self.path_item(path, item, schemes));
        }
        out
    }

    /// The operations of the path `path`.
    fn path_item(
        &mut self,
        path: &str,
        item: &Value,
        schemes: &[(String, Scheme)],
    ) -> Vec<Operation> {
        let item = match resolve(self.doc, item) {
            Ok(item) => item,
            Err(why) => {
                self.note(path, format!("{why}; its operations are left out"));
                return vec![];
            }
        };
        if item.get("trace").is_some() {
            self.note(
                &format!("TRACE {path}"),
                "left out: a .http file can't send TRACE",
            );
        }
        if item.get("servers").is_some() {
            self.note(
                path,
                "its own servers are left out; its requests use {{baseUrl}}",
            );
        }
        let shared = item.get("parameters");
        METHODS
            .iter()
            .filter_map(|(name, method)| Some((item.get(*name)?, method)))
            .filter_map(|(op, method)| self.operation(path, method, shared, op, schemes))
            .collect()
    }

    /// The operation `op` at `path` as a request, or `None` with a note if a `.http` file
    /// can't hold it.
    fn operation(
        &mut self,
        path: &str,
        method: &HttpMethod,
        shared: Option<&Value>,
        op: &Value,
        schemes: &[(String, Scheme)],
    ) -> Option<Operation> {
        let at = format!("{method:?} {path}");
        let name = op
            .get("operationId")
            .and_then(Value::as_str)
            .map(one_line)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| at.clone());
        let params = self.parameters(&at, shared, op.get("parameters"));
        let (query, mut headers) = self.placed(&at, &params);
        let body = self.body(&at, op.get("requestBody"));
        let (auth_headers, auth_query) = self.security(&at, op, schemes);
        headers.extend(auth_headers);
        if let Some(content_type) = &body.1 {
            headers.push(("Content-Type".to_string(), content_type.clone()));
        }
        self.operation_notes(&at, op);
        let url = with_query(base_url(path), query.into_iter().chain(auth_query));
        let request = ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: Uuid::new_v4().to_string(),
            name,
            url,
            method: method.clone(),
            headers: crate::headers::merge(headers),
            body: body.0,
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        };
        match workspace::check_writable(&request) {
            Ok(()) => Some((first_tag(op), request)),
            Err(why) => {
                self.note(&at, format!("left out: {why}"));
                None
            }
        }
    }

    /// Notes on the parts of `op` a request can't hold.
    fn operation_notes(&mut self, at: &str, op: &Value) {
        if op
            .get("callbacks")
            .and_then(Value::as_object)
            .is_some_and(|c| !c.is_empty())
        {
            self.note(
                at,
                "callbacks left out: they are requests the API sends, not ones to send it",
            );
        }
        if op.get("servers").is_some() {
            self.note(at, "its own servers are left out; it uses {{baseUrl}}");
        }
    }

    // -----------------------------------------
    // Parameters
    // -----------------------------------------

    /// The parameters of an operation: the path item's `shared` ones, replaced by the
    /// operation's `own` ones of the same name and place.
    fn parameters(&mut self, at: &str, shared: Option<&Value>, own: Option<&Value>) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        for param in self
            .listed(at, shared)
            .into_iter()
            .chain(self.listed(at, own))
        {
            out.retain(|p| !same_parameter(p, &param));
            out.push(param);
        }
        out
    }

    /// The parameters in the list `list`, `$ref`s followed.
    fn listed(&mut self, at: &str, list: Option<&Value>) -> Vec<Value> {
        let mut out = vec![];
        for param in list.and_then(Value::as_array).into_iter().flatten() {
            match resolve(self.doc, param) {
                Ok(param) => out.push(param.clone()),
                Err(why) => self.note(at, format!("a parameter is left out: {why}")),
            }
        }
        out
    }

    /// The query pairs and headers `params` put on a request. Path parameters are already
    /// `{{name}}` in the path; optional ones are counted, not sent.
    fn placed(&mut self, at: &str, params: &[Value]) -> (Pairs, Pairs) {
        let mut query = vec![];
        let mut headers = vec![];
        for param in params {
            match placement(param) {
                Placement::Query(pair) => query.push(pair),
                Placement::Header(pair) => headers.push(pair),
                Placement::Optional => self.optional += 1,
                Placement::Skipped => {}
                Placement::Noted(why) => self.note(at, why),
            }
        }
        (query, headers)
    }

    // -----------------------------------------
    // Bodies
    // -----------------------------------------

    /// The body `request_body` asks for, with its `Content-Type`; no body when there is
    /// none or it isn't JSON (with a note).
    fn body(&mut self, at: &str, request_body: Option<&Value>) -> (RequestBody, Option<String>) {
        let Some(request_body) = request_body else {
            return (no_body(), None);
        };
        let content = match resolve(self.doc, request_body) {
            Ok(body) => body.get("content").and_then(Value::as_object),
            Err(why) => {
                self.note(at, format!("the body is left out: {why}"));
                return (no_body(), None);
            }
        };
        let Some((media_type, media)) = content.into_iter().flatten().find(|(t, _)| is_json(t))
        else {
            let types: Vec<&str> = content
                .into_iter()
                .flatten()
                .map(|(t, _)| t.as_str())
                .collect();
            self.note(
                at,
                format!(
                    "the body is left out: only JSON bodies are imported, this one is {}",
                    types.join(", ")
                ),
            );
            return (no_body(), None);
        };
        let value = media_example(media).unwrap_or_else(|| {
            let mut sampler = Sampler::new(self.doc);
            let sample = sampler.sample(media.get("schema").unwrap_or(&Value::Null), 0);
            for why in sampler.notes {
                self.note(at, why);
            }
            sample
        });
        let content = serde_json::to_string_pretty(&value).expect("a JSON value prints");
        (
            RequestBody {
                body_type: BodyType::RawJson,
                content: Some(content),
            },
            Some(media_type.clone()),
        )
    }

    // -----------------------------------------
    // Security
    // -----------------------------------------

    /// The security schemes in `components.securitySchemes`, by their name in the spec.
    fn schemes(&self) -> Vec<(String, Scheme)> {
        let schemes = self
            .doc
            .pointer("/components/securitySchemes")
            .and_then(Value::as_object);
        schemes
            .into_iter()
            .flatten()
            .map(|(name, scheme)| {
                let scheme = resolve(self.doc, scheme)
                    .map(|s| scheme_of(name, s))
                    .unwrap_or_else(Scheme::Not);
                (name.clone(), scheme)
            })
            .collect()
    }

    /// The headers and query pairs the auth of `op` adds: its own `security`, else the
    /// spec's. The first requirement whose schemes can all be written is used; with none,
    /// a note names why.
    fn security(&mut self, at: &str, op: &Value, schemes: &[(String, Scheme)]) -> (Pairs, Pairs) {
        let required = op
            .get("security")
            .or_else(|| self.doc.get("security"))
            .and_then(Value::as_array);
        let requirements: Vec<Vec<&String>> = required
            .into_iter()
            .flatten()
            .map(|r| {
                r.as_object()
                    .map(|r| r.keys().collect())
                    .unwrap_or_default()
            })
            .collect();
        if requirements.is_empty() {
            return (vec![], vec![]);
        }
        let usable = requirements
            .iter()
            .find(|names| names.iter().all(|n| writable(schemes, n)));
        let Some(names) = usable else {
            let why = requirements[0]
                .iter()
                .map(|n| unusable_why(schemes, n))
                .collect::<Vec<_>>()
                .join("; ");
            self.note(at, format!("its auth is left out: {why}"));
            return (vec![], vec![]);
        };
        let mut headers = vec![];
        let mut query = vec![];
        for name in names {
            match lookup(schemes, name) {
                Some(Scheme::Header(header, value)) => {
                    headers.push((header.clone(), value.clone()))
                }
                Some(Scheme::Query(param, value)) => query.push((param.clone(), value.clone())),
                _ => unreachable!("only writable schemes are used"),
            }
            if !self.used.contains(name) {
                self.used.push((*name).clone());
            }
        }
        (headers, query)
    }

    // -----------------------------------------
    // Environments
    // -----------------------------------------

    /// An environment per server holding `baseUrl`, and the variables of the auth used,
    /// private and empty. With no server, one named after the API.
    fn environments(&mut self, title: &str, schemes: &[(String, Scheme)]) -> Vec<Environment> {
        let servers: Vec<&Value> = self
            .doc
            .get("servers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        let auth: Vec<EnvVariable> = self
            .used
            .iter()
            .flat_map(|name| scheme_variables(name, lookup(schemes, name)))
            .map(|key| variable(&key, "", true))
            .collect();
        if servers.is_empty() {
            self.note(
                title,
                "the spec names no server; set baseUrl in its environment",
            );
            return vec![environment(title, NO_SERVER, auth)];
        }
        let mut taken = HashSet::new();
        servers
            .into_iter()
            .map(|server| {
                let url = server_url(server);
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    self.note(
                        title,
                        format!(
                            "server URL {url:?} is relative; set baseUrl to where the API runs"
                        ),
                    );
                }
                let name = server
                    .get("description")
                    .and_then(Value::as_str)
                    .map(one_line)
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| url.clone());
                environment(&unique(name, &mut taken), &url, auth.clone())
            })
            .collect()
    }

    /// Notes on the parts of the whole description that have no place in `.http` files.
    fn document_notes(&mut self) {
        let webhooks = self
            .doc
            .get("webhooks")
            .and_then(Value::as_object)
            .map_or(0, Map::len);
        if webhooks > 0 {
            self.note(
                "webhooks",
                format!("{webhooks} webhook(s) left out: they are requests the API sends, not ones to send it"),
            );
        }
    }
}

/// Header parameters OpenAPI says to ignore: the request's body and auth set them.
const IGNORED_HEADERS: [&str; 3] = ["accept", "content-type", "authorization"];

/// The `baseUrl` of the environment made when the spec names no server.
const NO_SERVER: &str = "http://localhost";

/// Whether `a` and `b` are the same parameter: same name and place.
fn same_parameter(a: &Value, b: &Value) -> bool {
    a.get("name") == b.get("name") && a.get("in") == b.get("in")
}

/// Where one parameter goes on a request.
#[derive(Debug, PartialEq)]
enum Placement {
    Query((String, String)),
    Header((String, String)),
    /// Not required: counted, not sent.
    Optional,
    /// Already in the path, or a header the request sets itself.
    Skipped,
    /// Required, but nowhere a `.http` request can carry it.
    Noted(String),
}

/// Where `param` goes: required query and header parameters are sent, path ones are already
/// in the path, optional ones are counted, and required ones elsewhere are noted.
fn placement(param: &Value) -> Placement {
    let name = param
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let place = param.get("in").and_then(Value::as_str).unwrap_or_default();
    let required = param
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pair = || (name.to_string(), parameter_value(param));
    match (place, required) {
        ("path", _) => Placement::Skipped,
        (_, false) => Placement::Optional,
        ("query", true) => Placement::Query(pair()),
        ("header", true) if IGNORED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) => {
            Placement::Skipped
        }
        ("header", true) => Placement::Header(pair()),
        (place, true) => Placement::Noted(format!("required {place} parameter {name:?} left out")),
    }
}

/// A parameter's value: its example, else its schema's example, default or first enum
/// value, else a `{{name}}` variable.
fn parameter_value(param: &Value) -> String {
    let schema = param.get("schema");
    let candidates = [
        param.get("example"),
        first_example(param),
        schema.and_then(|s| s.get("example")),
        schema.and_then(|s| s.get("default")),
        schema.and_then(|s| s.pointer("/enum/0")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find_map(text)
        .unwrap_or_else(|| {
            let name = param
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("{{{{{name}}}}}")
        })
}

/// The value of the first of the named `examples` of `holder`.
fn first_example(holder: &Value) -> Option<&Value> {
    holder
        .get("examples")
        .and_then(Value::as_object)
        .and_then(|e| e.values().next())
        .and_then(|e| e.get("value"))
}

/// A media type's own example, or the first of its named ones.
fn media_example(media: &Value) -> Option<Value> {
    media
        .get("example")
        .or_else(|| first_example(media))
        .cloned()
}

/// Whether `media_type` is JSON: `application/json`, or a `+json` type like
/// `application/problem+json`.
fn is_json(media_type: &str) -> bool {
    let essence = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence == "application/json" || essence.ends_with("+json")
}

/// `{{baseUrl}}` and `path`, its `{name}` parameters as `{{name}}` variables.
fn base_url(path: &str) -> String {
    format!(
        "{{{{baseUrl}}}}{}",
        path.replace('{', "{{").replace('}', "}}")
    )
}

/// `url` with the `pairs` as its query, form-encoded except for `{{variables}}`.
fn with_query(url: String, pairs: impl IntoIterator<Item = (String, String)>) -> String {
    let query: Vec<String> = pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", form_encode(&k), form_encode(&v)))
        .collect();
    match query.is_empty() {
        true => url,
        false => format!("{url}?{}", query.join("&")),
    }
}

/// The first of `op`'s tags.
fn first_tag(op: &Value) -> Option<String> {
    op.pointer("/tags/0")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The body of a request that sends none.
fn no_body() -> RequestBody {
    RequestBody {
        body_type: BodyType::None,
        content: None,
    }
}

/// `value`, or what its local `$ref` points at, following `$ref`s until a value has none.
/// A `$ref` into another document, or one that points nowhere, is an error.
fn resolve<'v>(doc: &'v Value, value: &'v Value) -> Result<&'v Value, String> {
    let mut seen = vec![];
    let mut value = value;
    while let Some(reference) = value.get("$ref").and_then(Value::as_str) {
        if seen.contains(&reference) {
            return Err(format!("$ref {reference:?} refers to itself"));
        }
        seen.push(reference);
        value = pointed(doc, reference)?;
    }
    Ok(value)
}

/// What the local `$ref` `reference` points at in `doc`.
fn pointed<'v>(doc: &'v Value, reference: &str) -> Result<&'v Value, String> {
    let pointer = reference
        .strip_prefix('#')
        .ok_or_else(|| format!("$ref {reference:?} is in another document"))?;
    doc.pointer(pointer)
        .ok_or_else(|| format!("$ref {reference:?} points at nothing in the spec"))
}

// -----------------------------------------
// Security schemes
// -----------------------------------------

/// A security scheme as a request holds it: a header or query parameter and its value with
/// variables, or why it can't be written.
#[derive(Debug, Clone, PartialEq)]
enum Scheme {
    Header(String, String),
    Query(String, String),
    Not(String),
}

/// The scheme `scheme`, named `name` in the spec, as a request holds it.
fn scheme_of(name: &str, scheme: &Value) -> Scheme {
    let field = |key: &str| scheme.get(key).and_then(Value::as_str).unwrap_or_default();
    let var = variable_name(name);
    match (
        field("type"),
        field("scheme").to_ascii_lowercase().as_str(),
        field("in"),
    ) {
        ("http", "bearer", _) => {
            Scheme::Header("Authorization".into(), format!("Bearer {{{{{var}}}}}"))
        }
        ("http", "basic", _) => Scheme::Header(
            "Authorization".into(),
            format!("Basic {{{{{var}User}}}} {{{{{var}Password}}}}"),
        ),
        ("apiKey", _, "header") => Scheme::Header(field("name").into(), format!("{{{{{var}}}}}")),
        ("apiKey", _, "query") => Scheme::Query(field("name").into(), format!("{{{{{var}}}}}")),
        ("apiKey", _, place) => Scheme::Not(format!(
            "{name} sends its key in a {place}, which isn't imported"
        )),
        ("http", other, _) => {
            Scheme::Not(format!("{name} is HTTP {other} auth, which isn't imported"))
        }
        (kind, _, _) => Scheme::Not(format!("{name} is {kind} auth, which isn't imported")),
    }
}

/// The variables the scheme named `name` reads.
fn scheme_variables(name: &str, scheme: Option<&Scheme>) -> Vec<String> {
    let var = variable_name(name);
    match scheme {
        Some(Scheme::Header(_, value)) if value.starts_with("Basic ") => {
            vec![format!("{var}User"), format!("{var}Password")]
        }
        Some(Scheme::Header(..) | Scheme::Query(..)) => vec![var],
        _ => vec![],
    }
}

/// `name` as a variable name: letters, digits and `_`, others dropped.
fn variable_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    match cleaned.is_empty() {
        true => "auth".to_string(),
        false => cleaned,
    }
}

fn lookup<'s>(schemes: &'s [(String, Scheme)], name: &str) -> Option<&'s Scheme> {
    schemes.iter().find(|(n, _)| n == name).map(|(_, s)| s)
}

/// Whether the scheme `name` is defined and a request can hold it.
fn writable(schemes: &[(String, Scheme)], name: &str) -> bool {
    matches!(
        lookup(schemes, name),
        Some(Scheme::Header(..) | Scheme::Query(..))
    )
}

/// Why the scheme `name` can't be used.
fn unusable_why(schemes: &[(String, Scheme)], name: &str) -> String {
    match lookup(schemes, name) {
        Some(Scheme::Not(why)) => why.clone(),
        Some(_) => format!("{name} goes with a scheme that isn't imported"),
        None => format!("{name} is not in components.securitySchemes"),
    }
}

// -----------------------------------------
// Environments
// -----------------------------------------

/// A server's URL with its variables at their defaults.
fn server_url(server: &Value) -> String {
    let url = server
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let variables = server.get("variables").and_then(Value::as_object);
    variables
        .into_iter()
        .flatten()
        .fold(url.to_string(), |url, (name, var)| {
            let default = var.get("default").and_then(text).unwrap_or_default();
            url.replace(&format!("{{{name}}}"), &default)
        })
}

fn environment(name: &str, base_url: &str, auth: Vec<EnvVariable>) -> Environment {
    Environment {
        client_certificate: None,
        structured: Default::default(),
        id: name.to_string(),
        name: name.to_string(),
        variables: std::iter::once(variable("baseUrl", base_url, false))
            .chain(auth)
            .collect(),
        accept_invalid_certs: false,
        auth: Default::default(),
    }
}

fn variable(key: &str, value: &str, private: bool) -> EnvVariable {
    EnvVariable {
        key: key.to_string(),
        value: value.to_string(),
        enabled: true,
        private,
    }
}

// -----------------------------------------
// Files
// -----------------------------------------

/// The API folder's items: untagged requests directly in it (its own file), then a file
/// folder per tag, in the order tags first appear; and the ids of those file folders.
fn grouped(title: &str, operations: Vec<Operation>) -> (Vec<CollectionItem>, Vec<String>) {
    // The API folder's own file is `<title>/<title>.http`, so a tag can't take that name.
    let mut taken_files = HashSet::from([title.to_lowercase()]);
    let mut own = vec![];
    let mut tags: Vec<(String, Folder)> = vec![];
    for (tag, request) in operations {
        let Some(tag) = tag else {
            own.push(request);
            continue;
        };
        let at = match tags.iter().position(|(t, _)| *t == tag) {
            Some(at) => at,
            None => {
                let name = unique_file(folder_name(&tag), &mut taken_files);
                tags.push((
                    tag,
                    Folder {
                        id: Uuid::new_v4().to_string(),
                        name,
                        items: vec![],
                    },
                ));
                tags.len() - 1
            }
        };
        tags[at].1.items.push(CollectionItem::Request(request));
    }
    let ids = tags.iter().map(|(_, f)| f.id.clone()).collect();
    let items = with_unique_names(own)
        .into_iter()
        .map(CollectionItem::Request)
        .chain(tags.into_iter().map(|(_, mut folder)| {
            folder.items = renamed_in_file(folder.items);
            CollectionItem::Folder(folder)
        }))
        .collect();
    (items, ids)
}

/// `requests` with every name unique in their file: later ones get ` 2`, ` 3`...
fn with_unique_names(requests: Vec<ApiRequest>) -> Vec<ApiRequest> {
    let mut taken = HashSet::new();
    requests
        .into_iter()
        .map(|mut r| {
            r.name = unique(r.name, &mut taken);
            r
        })
        .collect()
}

fn renamed_in_file(items: Vec<CollectionItem>) -> Vec<CollectionItem> {
    let requests = items
        .into_iter()
        .filter_map(|item| match item {
            CollectionItem::Request(r) => Some(r),
            CollectionItem::Folder(_) => None,
        })
        .collect();
    with_unique_names(requests)
        .into_iter()
        .map(CollectionItem::Request)
        .collect()
}

/// `name`, or `name 2`, `name 3`... if `taken` already has it.
fn unique(name: String, taken: &mut HashSet<String>) -> String {
    let free = candidates(&name, taken.len())
        .find(|c| !taken.contains(c))
        .expect("one of taken.len() + 1 names is free");
    taken.insert(free.clone());
    free
}

/// `name` as a file name not in `taken`, compared without case: two files whose names
/// differ only in case are one file on macOS and Windows.
fn unique_file(name: String, taken: &mut HashSet<String>) -> String {
    let free = candidates(&name, taken.len())
        .find(|c| !taken.contains(&c.to_lowercase()))
        .expect("one of taken.len() + 1 names is free");
    taken.insert(free.to_lowercase());
    free
}

/// `name`, `name 2`, `name 3`... as many as `taken` names plus one: one of them must be
/// free, so a search through them ends.
fn candidates(name: &str, taken: usize) -> impl Iterator<Item = String> + '_ {
    std::iter::once(name.to_string())
        .chain((2..).map(move |n| format!("{name} {n}")))
        .take(taken + 1)
}

// -----------------------------------------
// Sample bodies
// -----------------------------------------

/// Sample strings by `format`, for a schema that gives no example.
const FORMATS: [(&str, &str); 10] = [
    ("date-time", "2024-01-01T00:00:00Z"),
    ("date", "2024-01-01"),
    ("time", "12:00:00"),
    ("email", "user@example.com"),
    ("uuid", "00000000-0000-0000-0000-000000000000"),
    ("uri", "https://example.com"),
    ("url", "https://example.com"),
    ("hostname", "example.com"),
    ("ipv4", "192.0.2.1"),
    ("ipv6", "2001:db8::1"),
];

/// How deep a sample goes; deeper schemas sample as `null`. Recursive schemas that don't
/// repeat a `$ref` can still nest without end, and samples are for a person to edit.
const MAX_DEPTH: usize = 12;

/// Builds samples of schemas in one document, noting what it can't follow.
struct Sampler<'a> {
    doc: &'a Value,
    /// The `$ref`s being sampled, outermost first: one met again is a cycle.
    refs: Vec<String>,
    notes: Vec<String>,
}

impl<'a> Sampler<'a> {
    fn new(doc: &'a Value) -> Self {
        Self {
            doc,
            refs: vec![],
            notes: vec![],
        }
    }

    /// A value `schema` allows: its example, default, const or first enum value, else one
    /// built from its type, every property included.
    fn sample(&mut self, schema: &Value, depth: usize) -> Value {
        if depth > MAX_DEPTH {
            return Value::Null;
        }
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            return self.referenced(reference, depth);
        }
        let given = ["example", "default", "const"]
            .iter()
            .find_map(|k| schema.get(*k))
            .or_else(|| schema.pointer("/enum/0"))
            .or_else(|| schema.pointer("/examples/0"));
        if let Some(given) = given {
            return given.clone();
        }
        if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
            return self.merged(parts, depth);
        }
        if let Some(first) = ["oneOf", "anyOf"]
            .iter()
            .find_map(|k| schema.pointer(&format!("/{k}/0")))
        {
            return self.sample(first, depth + 1);
        }
        self.typed(schema, depth)
    }

    /// The sample of what `reference` points at; `null` for a cycle or a `$ref` that
    /// can't be followed (noted).
    fn referenced(&mut self, reference: &str, depth: usize) -> Value {
        if self.refs.iter().any(|r| r == reference) {
            return Value::Null;
        }
        match pointed(self.doc, reference) {
            Ok(schema) => {
                self.refs.push(reference.to_string());
                let sample = self.sample(schema, depth + 1);
                self.refs.pop();
                sample
            }
            Err(why) => {
                self.notes
                    .push(format!("part of the sample body is null: {why}"));
                Value::Null
            }
        }
    }

    /// The samples of `parts` merged into one object.
    fn merged(&mut self, parts: &[Value], depth: usize) -> Value {
        let mut out = Map::new();
        for part in parts {
            if let Value::Object(fields) = self.sample(part, depth + 1) {
                out.extend(fields);
            }
        }
        Value::Object(out)
    }

    /// A sample of `schema` by its type.
    fn typed(&mut self, schema: &Value, depth: usize) -> Value {
        match schema_type(schema) {
            "object" => self.object(schema, depth),
            "array" => {
                let items = schema.get("items").unwrap_or(&Value::Null);
                Value::Array(vec![self.sample(items, depth + 1)])
            }
            "string" => Value::from(string_sample(schema)),
            "integer" | "number" => Value::from(0),
            "boolean" => Value::Bool(false),
            _ => Value::Null,
        }
    }

    fn object(&mut self, schema: &Value, depth: usize) -> Value {
        let properties = schema.get("properties").and_then(Value::as_object);
        let fields = properties
            .into_iter()
            .flatten()
            .map(|(name, property)| (name.clone(), self.sample(property, depth + 1)))
            .collect();
        Value::Object(fields)
    }
}

/// The type a schema samples as: its `type` (the first that isn't `null`, as 3.1 allows a
/// list), else `object` when it has properties, `array` when it has items.
fn schema_type(schema: &Value) -> &str {
    let named = match schema.get("type") {
        Some(Value::String(t)) => Some(t.as_str()),
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null"),
        _ => None,
    };
    named.unwrap_or_else(|| match (schema.get("properties"), schema.get("items")) {
        (Some(_), _) => "object",
        (None, Some(_)) => "array",
        (None, None) => "",
    })
}

/// A sample string for `schema`'s format, else `"string"`.
fn string_sample(schema: &Value) -> &'static str {
    let format = schema
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or_default();
    FORMATS
        .iter()
        .find(|(f, _)| *f == format)
        .map_or("string", |(_, sample)| sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn import(doc: Value) -> Imported {
        spec(&doc.to_string()).unwrap()
    }

    /// A 3.0 description with `paths` and `extra` fields merged in.
    fn api(paths: Value, extra: Value) -> Imported {
        let mut doc = json!({"openapi": "3.0.3", "info": {"title": "Pet Store", "version": "1"}, "paths": paths});
        for (k, v) in extra.as_object().unwrap() {
            doc[k] = v.clone();
        }
        import(doc)
    }

    fn requests(items: &[CollectionItem]) -> Vec<&ApiRequest> {
        items
            .iter()
            .flat_map(|item| match item {
                CollectionItem::Request(r) => vec![r],
                CollectionItem::Folder(f) => requests(&f.items),
            })
            .collect()
    }

    fn only(imported: &Imported) -> &ApiRequest {
        let all = requests(&imported.folder.items);
        assert_eq!(all.len(), 1, "{all:?}");
        all[0]
    }

    fn notes(imported: &Imported) -> Vec<String> {
        imported.notes.iter().map(ToString::to_string).collect()
    }

    fn header<'r>(request: &'r ApiRequest, name: &str) -> Option<&'r str> {
        request.headers.get(name).map(String::as_str)
    }

    #[test]
    fn each_parameter_has_one_placement() {
        let pair = |n: &str, v: &str| (n.to_string(), v.to_string());
        let cases = [
            (
                json!({"name": "id", "in": "path", "required": true}),
                Placement::Skipped,
            ),
            (json!({"name": "q", "in": "query"}), Placement::Optional),
            (
                json!({"name": "c", "in": "cookie", "required": false}),
                Placement::Optional,
            ),
            (
                json!({"name": "q", "in": "query", "required": true, "example": "x"}),
                Placement::Query(pair("q", "x")),
            ),
            (
                json!({"name": "X-Id", "in": "header", "required": true, "example": "7"}),
                Placement::Header(pair("X-Id", "7")),
            ),
            (
                json!({"name": "Accept", "in": "header", "required": true}),
                Placement::Skipped,
            ),
            (
                json!({"name": "s", "in": "cookie", "required": true}),
                Placement::Noted("required cookie parameter \"s\" left out".into()),
            ),
        ];
        for (param, expected) in cases {
            assert_eq!(placement(&param), expected, "{param}");
        }
    }

    #[test]
    fn json_and_yaml_read_the_same() {
        let yaml = "openapi: 3.1.0\ninfo:\n  title: Pets\npaths:\n  /pets:\n    get:\n      operationId: listPets\n      responses:\n        200: {description: ok}\n";
        let from_yaml = spec(yaml).unwrap();
        let from_json = spec(&serde_saphyr::from_str::<Value>(yaml).unwrap().to_string()).unwrap();
        assert_eq!(only(&from_yaml).url, only(&from_json).url);
        assert_eq!(only(&from_yaml).name, "listPets");
        assert_eq!(from_yaml.folder.name, "Pets");
    }

    #[test]
    fn only_openapi_3_0_and_3_1_are_read() {
        let err = |doc: Value| spec(&doc.to_string()).unwrap_err();
        assert!(err(json!({"swagger": "2.0"})).contains("convert it to OpenAPI 3"));
        assert!(err(json!({"openapi": "2.5.0"})).contains("only 3.0 and 3.1"));
        assert!(err(json!({"info": {}})).contains("no \"openapi\" version"));
        assert!(
            spec("{ not json")
                .unwrap_err()
                .starts_with("not valid JSON")
        );
        assert!(spec("a: [b").unwrap_err().starts_with("not valid YAML"));
        assert!(spec(&json!({"openapi": "3.0.0", "paths": {}}).to_string()).is_ok());
    }

    #[test]
    fn an_operation_is_base_url_and_path_with_path_parameters_as_variables() {
        let imported = api(
            json!({"/pets/{petId}/toys/{toyId}": {"delete": {}}}),
            json!({}),
        );
        let request = only(&imported);
        assert_eq!(request.url, "{{baseUrl}}/pets/{{petId}}/toys/{{toyId}}");
        assert_eq!(request.method, HttpMethod::DELETE);
        assert_eq!(
            request.name, "DELETE /pets/{petId}/toys/{toyId}",
            "no operationId: method and path"
        );
    }

    #[test]
    fn every_method_a_http_file_sends_is_read_and_trace_is_noted() {
        let op = json!({});
        let item: Map<String, Value> = [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ]
        .iter()
        .map(|m| (m.to_string(), op.clone()))
        .collect();
        let imported = api(json!({ "/x": item }), json!({}));
        let methods: Vec<HttpMethod> = requests(&imported.folder.items)
            .iter()
            .map(|r| r.method.clone())
            .collect();
        assert_eq!(
            methods,
            METHODS.iter().map(|(_, m)| m.clone()).collect::<Vec<_>>()
        );
        assert!(
            notes(&imported)
                .iter()
                .any(|n| n.contains("TRACE /x") && n.contains("can't send TRACE"))
        );
    }

    #[test]
    fn required_query_and_header_parameters_carry_their_example_or_a_variable() {
        let imported = api(
            json!({"/pets": {
                "parameters": [{"name": "limit", "in": "query", "required": true, "schema": {"type": "integer", "default": 20}}],
                "get": {"parameters": [
                    {"name": "q", "in": "query", "required": true, "example": "red cat"},
                    {"name": "kind", "in": "query", "required": true, "schema": {"enum": ["dog", "cat"]}},
                    {"name": "tag", "in": "query", "required": true, "examples": {"one": {"value": "x&y"}}},
                    {"name": "token", "in": "query", "required": true, "schema": {"example": "abc"}},
                    {"name": "page", "in": "query", "required": true},
                    {"name": "X-Trace", "in": "header", "required": true},
                    {"name": "Accept", "in": "header", "required": true},
                    {"name": "sort", "in": "query"},
                    {"name": "debug", "in": "header", "required": false},
                    {"name": "session", "in": "cookie", "required": true},
                    {"name": "limit", "in": "query", "required": true, "example": 5}
                ]}
            }}),
            json!({}),
        );
        let request = only(&imported);
        assert_eq!(
            request.url,
            "{{baseUrl}}/pets?q=red+cat&kind=dog&tag=x%26y&token=abc&page={{page}}&limit=5",
            "the operation's limit replaces the path's"
        );
        assert_eq!(header(request, "X-Trace"), Some("{{X-Trace}}"));
        assert_eq!(
            header(request, "Accept"),
            None,
            "OpenAPI ignores Accept, Content-Type and Authorization parameters"
        );
        let notes = notes(&imported);
        assert!(
            notes
                .iter()
                .any(|n| n.contains("required cookie parameter \"session\" left out")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("parameters: 2 optional parameter(s) left out")),
            "{notes:?}"
        );
    }

    #[test]
    fn parameters_are_followed_through_refs_and_a_broken_one_is_noted() {
        let imported = api(
            json!({"/pets": {"get": {"parameters": [
                {"$ref": "#/components/parameters/Limit"},
                {"$ref": "#/components/parameters/Missing"},
                {"$ref": "other.yaml#/Limit"}
            ]}}}),
            json!({"components": {"parameters": {"Limit": {"name": "limit", "in": "query", "required": true, "example": 3}}}}),
        );
        assert_eq!(only(&imported).url, "{{baseUrl}}/pets?limit=3");
        let notes = notes(&imported);
        assert!(
            notes
                .iter()
                .any(|n| n.contains("\"#/components/parameters/Missing\" points at nothing")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("\"other.yaml#/Limit\" is in another document")),
            "{notes:?}"
        );
    }

    #[test]
    fn a_json_body_is_the_example_else_a_sample_of_its_schema() {
        let body = |content: Value| {
            let imported = api(
                json!({"/pets": {"post": {"requestBody": {"content": content}}}}),
                json!({}),
            );
            let request = only(&imported).clone();
            (request, notes(&imported))
        };
        let (request, _) = body(json!({"application/json": {"example": {"name": "Rex"}}}));
        assert_eq!(request.body.body_type, BodyType::RawJson);
        assert_eq!(
            request.body.content.as_deref(),
            Some("{\n  \"name\": \"Rex\"\n}")
        );
        assert_eq!(header(&request, "Content-Type"), Some("application/json"));

        let (request, _) = body(
            json!({"application/problem+json; charset=utf-8": {"examples": {"a": {"value": [1]}}}}),
        );
        assert_eq!(request.body.content.as_deref(), Some("[\n  1\n]"));
        assert_eq!(
            header(&request, "Content-Type"),
            Some("application/problem+json; charset=utf-8")
        );

        let (request, _) = body(
            json!({"text/plain": {}, "application/json": {"schema": {"type": "object", "properties": {"age": {"type": "integer"}}}}}),
        );
        assert_eq!(request.body.content.as_deref(), Some("{\n  \"age\": 0\n}"));

        let (request, notes) = body(json!({"application/xml": {}, "multipart/form-data": {}}));
        assert_eq!(request.body.body_type, BodyType::None);
        assert!(
            notes.iter().any(|n| n.contains(
                "only JSON bodies are imported, this one is application/xml, multipart/form-data"
            )),
            "{notes:?}"
        );
    }

    #[test]
    fn a_body_through_a_ref_is_followed_and_a_broken_one_is_noted() {
        let imported = api(
            json!({
                "/a": {"post": {"requestBody": {"$ref": "#/components/requestBodies/Pet"}}},
                "/b": {"post": {"requestBody": {"$ref": "#/components/requestBodies/Nope"}}}
            }),
            json!({"components": {"requestBodies": {"Pet": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Pet"}}}}},
                    "schemas": {"Pet": {"type": "object", "properties": {"name": {"type": "string"}, "parent": {"$ref": "#/components/schemas/Pet"}}}}}}),
        );
        let all = requests(&imported.folder.items);
        assert_eq!(
            all[0].body.content.as_deref(),
            Some("{\n  \"name\": \"string\",\n  \"parent\": null\n}"),
            "a cycle stops at null"
        );
        assert_eq!(all[1].body.body_type, BodyType::None);
        assert!(
            notes(&imported)
                .iter()
                .any(|n| n.starts_with("POST /b: the body is left out"))
        );
    }

    #[test]
    fn samples_follow_the_schema() {
        let doc = json!({"components": {"schemas": {"Id": {"type": "string", "format": "uuid"}}}});
        let sample = |schema: Value| Sampler::new(&doc).sample(&schema, 0);
        assert_eq!(
            sample(json!({"type": "string", "format": "date-time"})),
            json!("2024-01-01T00:00:00Z")
        );
        assert_eq!(
            sample(json!({"type": "string", "format": "password"})),
            json!("string")
        );
        assert_eq!(sample(json!({"type": ["null", "boolean"]})), json!(false));
        assert_eq!(sample(json!({"type": "number"})), json!(0));
        assert_eq!(sample(json!({"type": "null"})), Value::Null);
        assert_eq!(
            sample(json!({"items": {"$ref": "#/components/schemas/Id"}})),
            json!(["00000000-0000-0000-0000-000000000000"])
        );
        assert_eq!(
            sample(json!({"enum": ["b", "a"], "type": "string"})),
            json!("b")
        );
        assert_eq!(sample(json!({"const": 7})), json!(7));
        assert_eq!(
            sample(json!({"examples": [3]})),
            json!(3),
            "3.1's examples list"
        );
        assert_eq!(
            sample(json!({"default": "d", "example": "e"})),
            json!("e"),
            "an example wins over a default"
        );
        assert_eq!(
            sample(
                json!({"allOf": [{"properties": {"a": {"type": "integer"}}}, {"properties": {"b": {"type": "boolean"}}}, {"type": "string"}]})
            ),
            json!({"a": 0, "b": false})
        );
        assert_eq!(
            sample(json!({"oneOf": [{"type": "boolean"}, {"type": "string"}]})),
            json!(false)
        );
        assert_eq!(sample(json!({"anyOf": [{"type": "integer"}]})), json!(0));
        let mut sampler = Sampler::new(&doc);
        assert_eq!(
            sampler.sample(&json!({"$ref": "x.json#/A"}), 0),
            Value::Null
        );
        assert_eq!(
            sampler.notes,
            ["part of the sample body is null: $ref \"x.json#/A\" is in another document"]
        );
    }

    #[test]
    fn a_deep_schema_stops_sampling_at_the_depth_limit() {
        let mut schema = json!({"type": "integer"});
        for _ in 0..(MAX_DEPTH + 5) {
            schema = json!({"type": "array", "items": schema});
        }
        let sample = Sampler::new(&Value::Null).sample(&schema, 0);
        let mut depth = 0;
        let mut at = &sample;
        while let Value::Array(items) = at {
            depth += 1;
            at = &items[0];
        }
        assert_eq!(*at, Value::Null);
        assert_eq!(depth, MAX_DEPTH + 1);
    }

    /// How many objects deep `sample` goes through the field `a`.
    fn levels(sample: &Value) -> usize {
        match sample.get("a") {
            Some(inner) => 1 + levels(inner),
            None => 0,
        }
    }

    #[test]
    fn every_way_of_nesting_counts_toward_the_depth_limit() {
        let nest = |wrap: &dyn Fn(Value) -> Value| {
            let mut schema = json!({"type": "integer"});
            for _ in 0..(2 * MAX_DEPTH) {
                schema = wrap(schema);
            }
            schema
        };
        let property = |inner: Value| json!({"properties": {"a": inner}});
        let sample = |doc: &Value, schema: &Value| levels(&Sampler::new(doc).sample(schema, 0));
        assert_eq!(
            sample(&Value::Null, &nest(&property)),
            MAX_DEPTH + 1,
            "a level per property"
        );
        let all_of = nest(&|inner| json!({"allOf": [property(inner)]}));
        assert_eq!(
            sample(&Value::Null, &all_of),
            MAX_DEPTH.div_ceil(2),
            "allOf is a level too"
        );
        let one_of = nest(&|inner| json!({"oneOf": [property(inner)]}));
        assert_eq!(
            sample(&Value::Null, &one_of),
            MAX_DEPTH.div_ceil(2),
            "so is oneOf"
        );
        let chain: Map<String, Value> = (0..2 * MAX_DEPTH)
            .map(|n| {
                (
                    format!("R{n}"),
                    property(json!({"$ref": format!("#/R{}", n + 1)})),
                )
            })
            .collect();
        let doc = Value::Object(chain);
        assert_eq!(
            sample(&doc, &json!({"$ref": "#/R0"})),
            MAX_DEPTH.div_ceil(2),
            "and a $ref"
        );
    }

    #[test]
    fn bearer_basic_and_api_key_auth_become_headers_or_query_with_private_variables() {
        let schemes = json!({"components": {"securitySchemes": {
            "bearer-auth": {"type": "http", "scheme": "Bearer"},
            "basic": {"type": "http", "scheme": "basic"},
            "key": {"type": "apiKey", "in": "header", "name": "X-Api-Key"},
            "q": {"type": "apiKey", "in": "query", "name": "api_key"},
            "unused": {"type": "apiKey", "in": "header", "name": "X-Unused"}
        }}, "security": [{"bearer-auth": []}], "servers": [{"url": "https://api.example.com"}]});
        let imported = api(
            json!({
                "/a": {"get": {}},
                "/b": {"get": {"security": [{"basic": []}]}},
                "/c": {"get": {"security": [{"key": [], "q": []}]}},
                "/d": {"get": {"security": []}}
            }),
            schemes,
        );
        let all = requests(&imported.folder.items);
        assert_eq!(
            header(all[0], "Authorization"),
            Some("Bearer {{bearerauth}}")
        );
        assert_eq!(
            header(all[1], "Authorization"),
            Some("Basic {{basicUser}} {{basicPassword}}")
        );
        assert_eq!(header(all[2], "X-Api-Key"), Some("{{key}}"));
        assert_eq!(all[2].url, "{{baseUrl}}/c?api_key={{q}}");
        assert_eq!(
            header(all[3], "Authorization"),
            None,
            "an empty security list means none"
        );
        let env = &imported.environments[0];
        let vars: Vec<(&str, bool)> = env
            .variables
            .iter()
            .map(|v| (v.key.as_str(), v.private))
            .collect();
        assert_eq!(
            vars,
            [
                ("baseUrl", false),
                ("bearerauth", true),
                ("basicUser", true),
                ("basicPassword", true),
                ("key", true),
                ("q", true)
            ],
            "only the schemes used, private and empty"
        );
        assert!(env.variables.iter().skip(1).all(|v| v.value.is_empty()));
    }

    #[test]
    fn auth_that_cant_be_written_is_noted_and_an_alternative_is_taken() {
        let imported = api(
            json!({
                "/a": {"get": {"security": [{"oauth": ["read"]}, {"key": []}]}},
                "/b": {"get": {"security": [{"oauth": []}, {"digest": []}]}},
                "/c": {"get": {"security": [{"cookie": []}, {"missing": []}]}},
                "/d": {"get": {"security": [{"missing": []}]}},
                "/e": {"get": {"security": [{}]}}
            }),
            json!({"components": {"securitySchemes": {
                "oauth": {"type": "oauth2", "flows": {}},
                "digest": {"type": "http", "scheme": "digest"},
                "cookie": {"type": "apiKey", "in": "cookie", "name": "sid"},
                "key": {"type": "apiKey", "in": "header", "name": "X-Key"}
            }}}),
        );
        let all = requests(&imported.folder.items);
        assert_eq!(
            header(all[0], "X-Key"),
            Some("{{key}}"),
            "the first requirement that can be written"
        );
        assert_eq!(all[4].headers.len(), 0, "{{}} allows no auth");
        let notes = notes(&imported);
        assert!(
            notes.contains(
                &"GET /b: its auth is left out: oauth is oauth2 auth, which isn't imported"
                    .to_string()
            ),
            "{notes:?}"
        );
        assert!(notes.contains(&"GET /c: its auth is left out: cookie sends its key in a cookie, which isn't imported".to_string()), "{notes:?}");
        assert!(
            notes.contains(
                &"GET /d: its auth is left out: missing is not in components.securitySchemes"
                    .to_string()
            ),
            "{notes:?}"
        );
        assert!(
            !notes
                .iter()
                .any(|n| n.starts_with("GET /a") || n.starts_with("GET /e")),
            "{notes:?}"
        );
    }

    #[test]
    fn each_server_is_an_environment_with_its_variables_at_their_defaults() {
        let imported = api(
            json!({"/a": {"get": {}}}),
            json!({"servers": [
                {"url": "https://{region}.example.com/{v}", "description": "Production\nEU", "variables": {"region": {"default": "eu"}, "v": {"default": 2}}},
                {"url": "https://staging.example.com"},
                {"url": "https://other.example.com", "description": "Production EU"},
                {"url": "/v1"}
            ]}),
        );
        let envs: Vec<(&str, &str)> = imported
            .environments
            .iter()
            .map(|e| (e.name.as_str(), e.variables[0].value.as_str()))
            .collect();
        assert_eq!(
            envs,
            [
                ("Production EU", "https://eu.example.com/2"),
                ("https://staging.example.com", "https://staging.example.com"),
                ("Production EU 2", "https://other.example.com"),
                ("/v1", "/v1"),
            ]
        );
        assert!(
            notes(&imported).contains(
                &"Pet Store: server URL \"/v1\" is relative; set baseUrl to where the API runs"
                    .to_string()
            )
        );
    }

    #[test]
    fn with_no_server_one_environment_is_named_after_the_api() {
        let imported = api(json!({}), json!({}));
        assert_eq!(imported.environments.len(), 1);
        assert_eq!(imported.environments[0].name, "Pet Store");
        assert_eq!(imported.environments[0].variables[0].value, NO_SERVER);
        assert!(
            notes(&imported)
                .iter()
                .any(|n| n.contains("names no server"))
        );
    }

    #[test]
    fn operations_go_in_a_file_per_first_tag_and_untagged_ones_in_the_api_folder() {
        let imported = api(
            json!({
                "/pets": {"get": {"operationId": "list", "tags": ["pets", "store"]}, "post": {"operationId": "add", "tags": ["Pets"]}},
                "/store": {"get": {"operationId": "inventory", "tags": ["store"]}},
                "/health": {"get": {"operationId": "health"}},
                "/me": {"get": {"operationId": "me", "tags": ["Pet Store"]}},
                "/again": {"get": {"operationId": "list", "tags": ["pets"]}}
            }),
            json!({}),
        );
        let layout: Vec<String> = imported
            .folder
            .items
            .iter()
            .map(|item| match item {
                CollectionItem::Request(r) => r.name.clone(),
                CollectionItem::Folder(f) => format!(
                    "{}: {}",
                    f.name,
                    requests(&f.items)
                        .iter()
                        .map(|r| r.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            })
            .collect();
        assert_eq!(
            layout,
            [
                "health",
                "pets: list, list 2",
                "Pets 2: add",
                "store: inventory",
                "Pet Store 2: me"
            ],
            "files differing only in case, or named like the API's own file, get a number"
        );
        let folder_ids: Vec<&String> = imported
            .folder
            .items
            .iter()
            .filter_map(|i| match i {
                CollectionItem::Folder(f) => Some(&f.id),
                _ => None,
            })
            .collect();
        assert_eq!(imported.file_folders.iter().collect::<Vec<_>>(), folder_ids);
    }

    #[test]
    fn parts_a_http_file_cant_hold_are_noted() {
        let imported = api(
            json!({
                "/a": {"servers": [{"url": "https://x"}], "get": {"callbacks": {"onEvent": {}}, "servers": []}},
                "/b": {"$ref": "#/nowhere"},
                "/c": {"get": {"operationId": "two\nlines ok"}}
            }),
            json!({"webhooks": {"newPet": {}, "gone": {}}}),
        );
        let notes = notes(&imported);
        for expected in [
            "/a: its own servers are left out; its requests use {{baseUrl}}",
            "GET /a: callbacks left out: they are requests the API sends, not ones to send it",
            "GET /a: its own servers are left out; it uses {{baseUrl}}",
            "/b: $ref \"#/nowhere\" points at nothing in the spec; its operations are left out",
            "webhooks: 2 webhook(s) left out: they are requests the API sends, not ones to send it",
        ] {
            assert!(
                notes.contains(&expected.to_string()),
                "{expected:?} in {notes:?}"
            );
        }
        assert_eq!(
            requests(&imported.folder.items)
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["GET /a", "two lines ok"]
        );
    }

    #[test]
    fn a_request_a_http_file_cant_hold_is_left_out_with_why() {
        let imported = api(
            json!({"/a": {"get": {"parameters": [{"name": "X-Bad", "in": "header", "required": true, "example": "line\nbreak"}]}}}),
            json!({}),
        );
        assert!(requests(&imported.folder.items).is_empty());
        assert!(
            notes(&imported)
                .iter()
                .any(|n| n.starts_with("GET /a: left out:")),
            "{:?}",
            notes(&imported)
        );
    }

    #[test]
    fn a_ref_cycle_between_refs_is_an_error_not_a_loop() {
        let doc = json!({"a": {"$ref": "#/b"}, "b": {"$ref": "#/a"}});
        let err = resolve(&doc, &doc["a"]).unwrap_err();
        assert!(err.contains("refers to itself"), "{err}");
    }

    /// A random schema: scalars, objects, arrays, compositions and `$ref`s to the
    /// document's `S0`..`S3`, which may refer to each other.
    fn schema() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(json!({"type": "string"})),
            Just(json!({"type": "integer"})),
            Just(json!({"type": "boolean"})),
            Just(json!({"type": "null"})),
            (0..4u8).prop_map(|n| json!({"$ref": format!("#/components/schemas/S{n}")})),
        ];
        leaf.prop_recursive(4, 24, 3, |inner| {
            prop_oneof![
                prop::collection::btree_map("[a-z]{1,3}", inner.clone(), 0..3)
                    .prop_map(|p| json!({"type": "object", "properties": p})),
                inner
                    .clone()
                    .prop_map(|i| json!({"type": "array", "items": i})),
                prop::collection::vec(inner.clone(), 1..3).prop_map(|v| json!({"allOf": v})),
                prop::collection::vec(inner, 1..3).prop_map(|v| json!({"oneOf": v})),
            ]
        })
    }

    proptest! {
        /// Any schema, cycles through `$ref`s included, samples to a value: sampling ends.
        #[test]
        fn every_schema_samples_and_sampling_ends(schemas in prop::collection::vec(schema(), 4), root in schema()) {
            let named: Map<String, Value> = schemas.into_iter().enumerate().map(|(n, s)| (format!("S{n}"), s)).collect();
            let doc = json!({"components": {"schemas": named}});
            let mut sampler = Sampler::new(&doc);
            sampler.sample(&root, 0);
            prop_assert!(sampler.refs.is_empty(), "every $ref left is popped");
            prop_assert!(sampler.notes.is_empty(), "local refs that exist are always followed");
        }

        /// Every operation becomes a request or a note saying why not, and every request
        /// name is unique in its file.
        #[test]
        fn every_operation_is_a_request_or_a_note_and_names_are_unique_per_file(
            ops in prop::collection::vec(("[a-c]{1,2}", prop::option::of("[A-Ca-c]{1,2}"), 0..8usize), 1..16)
        ) {
            let mut paths = Map::new();
            for (n, (id, tag, method)) in ops.iter().enumerate() {
                let methods = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];
                let mut op = json!({"operationId": id});
                if let Some(tag) = tag {
                    op["tags"] = json!([tag]);
                }
                paths.insert(format!("/p{n}"), json!({ methods[*method]: op }));
            }
            let imported = api(Value::Object(paths), json!({}));
            let made = requests(&imported.folder.items).len();
            let traced = notes(&imported).iter().filter(|n| n.contains("can't send TRACE")).count();
            prop_assert_eq!(made + traced, ops.len());
            let mut files: Vec<Vec<&str>> = vec![];
            files.push(imported.folder.items.iter().filter_map(|i| match i {
                CollectionItem::Request(r) => Some(r.name.as_str()),
                _ => None,
            }).collect());
            for item in &imported.folder.items {
                if let CollectionItem::Folder(f) = item {
                    files.push(requests(&f.items).iter().map(|r| r.name.as_str()).collect());
                }
            }
            for names in files {
                let distinct: HashSet<&&str> = names.iter().collect();
                prop_assert_eq!(distinct.len(), names.len(), "{:?}", names);
            }
            let lower: HashSet<String> = imported.folder.items.iter().filter_map(|i| match i {
                CollectionItem::Folder(f) => Some(f.name.to_lowercase()),
                _ => None,
            }).collect();
            prop_assert_eq!(lower.len(), imported.file_folders.len(), "file names differ in more than case");
            prop_assert!(!lower.contains("pet store"), "no tag file is the API folder's own file");
        }
    }
}
