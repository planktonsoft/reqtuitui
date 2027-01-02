//! Postman Collection v2.1 and environment exports, read as reqtuitui's tree and
//! environments.
//!
//! The rule: a collection becomes one folder named after it, its folders folders and its
//! requests requests, with method, URL (enabled query parameters, path variables filled
//! in), enabled headers, the body, and the auth the request has or inherits from the
//! nearest folder, as headers. An environment becomes an environment of the same name;
//! a variable Postman marks secret, or whose name says it is one, is private. Collection
//! variables join every environment, where the environment's own value wins. Anything that
//! has no place in a `.http` file (scripts, file bodies, other auth types, disabled
//! values) is left out and named in the report, never dropped without a word.

use std::collections::HashSet;
use std::fmt;

use base64::Engine;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::dynamic;
use crate::models::{
    ApiRequest, BodyType, CollectionItem, EnvVariable, Environment, Folder, HttpMethod, RequestBody,
};
use crate::variables;
use crate::workspace;

/// Something the import left out or changed, and where.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// The folder path to the item, `/`-separated, or an environment's name.
    pub at: String,
    pub what: String,
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.what)
    }
}

/// A collection as reqtuitui holds it.
#[derive(Debug, Clone)]
pub struct Imported {
    /// The collection as one folder.
    pub folder: Folder,
    /// The collection's own variables.
    pub variables: Vec<EnvVariable>,
    pub notes: Vec<Note>,
}

// -----------------------------------------
// Postman's JSON, as far as it is read
// -----------------------------------------

#[derive(Deserialize)]
struct PmCollection {
    info: Info,
    #[serde(default)]
    item: Vec<Item>,
    auth: Option<Auth>,
    #[serde(default)]
    event: Vec<Event>,
    #[serde(default)]
    variable: Vec<Pair>,
}

#[derive(Deserialize)]
struct Info {
    name: String,
    #[serde(default)]
    schema: String,
}

#[derive(Deserialize)]
struct Item {
    #[serde(default)]
    name: String,
    /// Present on a folder.
    item: Option<Vec<Item>>,
    /// Present on a request.
    request: Option<RequestDef>,
    auth: Option<Auth>,
    #[serde(default)]
    event: Vec<Event>,
    #[serde(default)]
    response: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RequestDef {
    Url(String),
    Full(Box<Request>),
}

#[derive(Deserialize)]
struct Request {
    method: Option<String>,
    url: Option<Url>,
    #[serde(default)]
    header: Headers,
    body: Option<Body>,
    auth: Option<Auth>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Headers {
    List(Vec<Pair>),
    /// `Name: value` lines.
    Text(String),
}

impl Default for Headers {
    fn default() -> Self {
        Self::List(vec![])
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Url {
    Text(String),
    Parts(UrlParts),
}

#[derive(Deserialize)]
struct UrlParts {
    #[serde(default)]
    raw: String,
    query: Option<Vec<Pair>>,
    #[serde(default)]
    variable: Vec<Pair>,
}

/// A key and value: a header, query parameter, form field or variable.
#[derive(Deserialize)]
struct Pair {
    #[serde(default)]
    key: String,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    disabled: bool,
    /// On a variable: `secret` marks one.
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    mode: String,
    raw: Option<String>,
    #[serde(default)]
    urlencoded: Vec<Pair>,
    graphql: Option<Graphql>,
    options: Option<Value>,
    #[serde(default)]
    disabled: bool,
}

#[derive(Deserialize)]
struct Graphql {
    #[serde(default)]
    query: String,
    variables: Option<String>,
}

#[derive(Deserialize, Clone)]
struct Auth {
    #[serde(rename = "type")]
    kind: String,
    /// The type's parameters under its own name, e.g. `"bearer": [{"key": "token", ...}]`.
    #[serde(flatten)]
    params: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(default)]
    listen: String,
    #[serde(default)]
    script: Value,
}

#[derive(Deserialize)]
struct PmEnvironment {
    name: String,
    #[serde(default)]
    values: Vec<EnvValue>,
}

#[derive(Deserialize)]
struct EnvValue {
    key: String,
    #[serde(default)]
    value: Value,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default = "enabled")]
    enabled: bool,
}

fn enabled() -> bool {
    true
}

// -----------------------------------------
// Collections
// -----------------------------------------

/// The collection in `json`, or why it can't be read.
pub fn collection(json: &str) -> Result<Imported, String> {
    let pm: PmCollection =
        serde_json::from_str(json).map_err(|e| format!("not a Postman collection: {e}"))?;
    if !pm.info.schema.contains("/v2.1") {
        return Err(format!(
            "only Postman Collection v2.1 can be imported (this one says {:?}); export it again as v2.1",
            pm.info.schema
        ));
    }
    let name = folder_name(&pm.info.name);
    let mut notes = scripts(&name, &pm.event);
    let (variables, var_notes) = collection_variables(&name, &pm.variable);
    notes.extend(var_notes);
    let mut read = Reader { notes };
    let items = read.items(&pm.item, &name, pm.auth.as_ref());
    Ok(Imported {
        folder: Folder {
            id: Uuid::new_v4().to_string(),
            name,
            items,
        },
        variables,
        notes: read.notes,
    })
}

/// The notes of one collection as it is read.
struct Reader {
    notes: Vec<Note>,
}

impl Reader {
    /// `items`, at the folder path `at`, under the auth `inherited` from the nearest folder.
    fn items(&mut self, items: &[Item], at: &str, inherited: Option<&Auth>) -> Vec<CollectionItem> {
        let mut taken = HashSet::new();
        let mut out = vec![];
        for item in items {
            let auth = item.auth.as_ref().or(inherited);
            match (&item.item, &item.request) {
                (Some(children), _) => {
                    let name = unique(folder_name(&item.name), &mut taken);
                    let path = format!("{at}/{name}");
                    self.notes.extend(scripts(&path, &item.event));
                    let items = self.items(children, &path, auth);
                    out.push(CollectionItem::Folder(Folder {
                        id: Uuid::new_v4().to_string(),
                        name,
                        items,
                    }));
                }
                (None, Some(request)) => out.extend(self.request(item, request, at, auth)),
                (None, None) => self.note(
                    at,
                    format!(
                        "{:?} is neither a request nor a folder; left out",
                        item.name
                    ),
                ),
            }
        }
        out
    }

    /// The request `item`, or `None` with a note if it can't be sent or written.
    fn request(
        &mut self,
        item: &Item,
        def: &RequestDef,
        dir: &str,
        auth: Option<&Auth>,
    ) -> Option<CollectionItem> {
        let name = one_line(&item.name);
        let at = format!("{dir}/{name}");
        self.notes.extend(scripts(&at, &item.event));
        if !item.response.is_empty() {
            self.note(
                &at,
                format!("{} saved example response(s) left out", item.response.len()),
            );
        }
        let (request, notes) = match from_def(&name, def, auth) {
            Ok((request, notes)) => checked(request, notes),
            Err(why) => (Err(why), vec![]),
        };
        for what in notes {
            self.note(&at, what);
        }
        request
            .map_err(|why| self.note(&at, why))
            .ok()
            .map(CollectionItem::Request)
    }

    fn note(&mut self, at: &str, what: String) {
        self.notes.push(Note {
            at: at.to_string(),
            what,
        });
    }
}

/// `request` if a `.http` file can hold it, else why not; with `notes` and a note per
/// dynamic variable it uses.
fn checked(request: ApiRequest, notes: Vec<String>) -> (Result<ApiRequest, String>, Vec<String>) {
    let notes = notes
        .into_iter()
        .chain(dynamic_variables(&request))
        .collect();
    let writable = workspace::check_writable(&request).map_err(|why| format!("left out: {why}"));
    (writable.map(|()| request), notes)
}

/// The request `def` describes, with the `auth` it inherits.
fn from_def(name: &str, def: &RequestDef, auth: Option<&Auth>) -> Built {
    match def {
        RequestDef::Url(url) => Ok(plain_get(name, url)),
        // The request's own auth wins over the one it inherits.
        RequestDef::Full(request) => build(name, request, request.auth.as_ref().or(auth)),
    }
}

/// A request Postman gives as just a URL: a GET with nothing else.
fn plain_get(name: &str, url: &str) -> (ApiRequest, Vec<String>) {
    let request = api_request(
        name,
        HttpMethod::GET,
        url.trim().to_string(),
        vec![],
        no_body(),
    );
    (request, vec![])
}

/// A request's parts as reqtuitui's request, and notes on what was left out.
type Built = Result<(ApiRequest, Vec<String>), String>;

/// `request` as reqtuitui's, with the `auth` that applies to it; or why it can't be.
fn build(name: &str, request: &Request, auth: Option<&Auth>) -> Built {
    let method = method(request.method.as_deref().unwrap_or("GET"))?;
    let mut notes = vec![];
    let method = graphql_method(method, request.body.as_ref(), &mut notes);
    let mut url = url(request.url.as_ref(), &mut notes);
    let mut headers = headers(&request.header, &mut notes);
    let body = body(request.body.as_ref(), &mut headers, &mut notes);
    if let Some(auth) = auth {
        apply_auth(auth, &mut headers, &mut url, &mut notes);
    }
    Ok((api_request(name, method, url, headers, body), notes))
}

fn api_request(
    name: &str,
    method: HttpMethod,
    url: String,
    headers: Vec<(String, String)>,
    body: RequestBody,
) -> ApiRequest {
    ApiRequest {
        in_place: Default::default(),
        imports: vec![],
        id: Uuid::new_v4().to_string(),
        name: name.to_string(),
        url,
        method,
        headers: crate::headers::merge(headers),
        body,
        response_handlers: vec![],
        pre_request: vec![],
        save_to: None,
        directives: Default::default(),
    }
}

/// The body of a request that sends none.
fn no_body() -> RequestBody {
    RequestBody {
        body_type: BodyType::None,
        content: None,
    }
}

/// The methods a `.http` file and the engine can send, by Postman's name.
const METHODS: [(&str, HttpMethod); 7] = [
    ("GET", HttpMethod::GET),
    ("POST", HttpMethod::POST),
    ("PUT", HttpMethod::PUT),
    ("PATCH", HttpMethod::PATCH),
    ("DELETE", HttpMethod::DELETE),
    ("HEAD", HttpMethod::HEAD),
    ("OPTIONS", HttpMethod::OPTIONS),
];

/// The method a request with `body` is written with: `GRAPHQL` for a GraphQL query, which
/// the engine sends as POST, as Postman does unless told to use GET; `method` otherwise.
fn graphql_method(method: HttpMethod, body: Option<&Body>, notes: &mut Vec<String>) -> HttpMethod {
    let has_query = body
        .filter(|b| !b.disabled && b.mode == "graphql")
        .and_then(|b| b.graphql.as_ref())
        .is_some_and(|g| !g.query.trim().is_empty());
    match (has_query, method) {
        (false, method) => method,
        (true, HttpMethod::POST) => HttpMethod::GRAPHQL,
        (true, other) => {
            notes.push(format!(
                "GraphQL over {other:?} written as GRAPHQL, sent as POST"
            ));
            HttpMethod::GRAPHQL
        }
    }
}

fn method(name: &str) -> Result<HttpMethod, String> {
    METHODS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, m)| m.clone())
        .ok_or(format!("left out: method {name} is not supported"))
}

/// The URL to write: Postman's raw URL with only enabled query parameters, and path
/// variables (`:id`) filled with their values, or made `{{id}}` when they have none.
fn url(url: Option<&Url>, notes: &mut Vec<String>) -> String {
    let parts = match url {
        None => return String::new(),
        Some(Url::Text(text)) => return text.trim().to_string(),
        Some(Url::Parts(parts)) => parts,
    };
    let raw = parts.raw.trim();
    let (base, raw_query) = raw.split_once('?').unwrap_or((raw, ""));
    let base = path_variables(base, &parts.variable, notes);
    let query = match &parts.query {
        Some(query) => enabled_query(query, notes),
        None => raw_query.to_string(),
    };
    with_query(base, &query)
}

fn with_query(base: String, query: &str) -> String {
    match query.is_empty() {
        true => base,
        false => format!("{base}?{query}"),
    }
}

fn enabled_query(query: &[Pair], notes: &mut Vec<String>) -> String {
    let mut out = vec![];
    for pair in query {
        if pair.disabled {
            notes.push(format!("disabled query parameter {:?} left out", pair.key));
            continue;
        }
        out.push(match text(&pair.value) {
            Some(value) => format!("{}={value}", pair.key),
            None => pair.key.clone(),
        });
    }
    out.join("&")
}

/// `base` with each `/:name` segment filled from `variables`.
fn path_variables(base: &str, variables: &[Pair], notes: &mut Vec<String>) -> String {
    let mut out = base.to_string();
    for var in variables {
        let segment = format!(":{}", var.key);
        let value = match text(&var.value).filter(|v| !v.is_empty()) {
            Some(value) => value,
            None => {
                notes.push(format!(
                    "path variable :{} has no value; written as {{{{{}}}}}",
                    var.key, var.key
                ));
                format!("{{{{{}}}}}", var.key)
            }
        };
        out = replace_segment(&out, &segment, &value);
    }
    out
}

/// `url` with the path segment `segment` (a whole segment, as `/:id/` or a trailing `/:id`)
/// replaced by `value`.
fn replace_segment(url: &str, segment: &str, value: &str) -> String {
    url.split('/')
        .map(|part| if part == segment { value } else { part })
        .collect::<Vec<_>>()
        .join("/")
}

fn headers(headers: &Headers, notes: &mut Vec<String>) -> Vec<(String, String)> {
    match headers {
        Headers::Text(text) => text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                let pair = line.split_once(':');
                if pair.is_none() {
                    notes.push(format!(
                        "header line {:?} left out: it has no `:`",
                        line.trim()
                    ));
                }
                pair
            })
            .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
            .collect(),
        Headers::List(list) => list
            .iter()
            .filter(|h| {
                if h.disabled {
                    notes.push(format!("disabled header {:?} left out", h.key));
                }
                !h.disabled
            })
            .map(|h| (h.key.clone(), text(&h.value).unwrap_or_default()))
            .collect(),
    }
}

/// `Content-Type` for a raw body by Postman's language, and how the app holds it.
const RAW_LANGUAGES: [(&str, &str, BodyType); 5] = [
    ("json", "application/json", BodyType::RawJson),
    ("xml", "application/xml", BodyType::RawText),
    ("html", "text/html", BodyType::RawText),
    ("javascript", "application/javascript", BodyType::RawText),
    ("text", "text/plain", BodyType::RawText),
];

/// The body to send; a `Content-Type` Postman would add goes into `headers` if none is set.
fn body(
    body: Option<&Body>,
    headers: &mut Vec<(String, String)>,
    notes: &mut Vec<String>,
) -> RequestBody {
    let Some(body) = body.filter(|b| !b.disabled) else {
        return no_body();
    };
    let made = match body.mode.as_str() {
        "raw" => Some(raw_body(body)),
        "urlencoded" => Some((
            form_body(&body.urlencoded, notes),
            Some("application/x-www-form-urlencoded"),
            BodyType::FormData,
        )),
        "graphql" => Some(graphql_body(body.graphql.as_ref(), notes)),
        "" => None,
        mode => {
            notes.push(format!(
                "{mode} body left out: a .http request can't hold it yet"
            ));
            None
        }
    };
    let Some((content, content_type, body_type)) = made.filter(|(c, _, _)| !c.is_empty()) else {
        return no_body();
    };
    let has_type = headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("content-type"));
    if let (false, Some(content_type)) = (has_type, content_type) {
        headers.push(("Content-Type".into(), content_type.into()));
    }
    RequestBody {
        body_type,
        content: Some(content),
    }
}

/// A raw body's text, with the `Content-Type` and body type its language implies (text
/// when Postman names none or one the table lacks).
fn raw_body(body: &Body) -> (String, Option<&'static str>, BodyType) {
    let language = body
        .options
        .as_ref()
        .and_then(|o| o.pointer("/raw/language"))
        .and_then(Value::as_str)
        .unwrap_or("text");
    let (_, content_type, body_type) = RAW_LANGUAGES
        .iter()
        .find(|(l, _, _)| *l == language)
        .unwrap_or(&RAW_LANGUAGES[4]);
    (
        body.raw.clone().unwrap_or_default(),
        Some(content_type),
        body_type.clone(),
    )
}

/// The enabled `fields` as a form-urlencoded body; a note for each disabled one.
fn form_body(fields: &[Pair], notes: &mut Vec<String>) -> String {
    let mut out = vec![];
    for field in fields {
        if field.disabled {
            notes.push(format!("disabled form field {:?} left out", field.key));
            continue;
        }
        let value = text(&field.value).unwrap_or_default();
        out.push(format!(
            "{}={}",
            form_encode(&field.key),
            form_encode(&value)
        ));
    }
    out.join("&")
}

/// `text` percent-encoded for a form body, leaving `{{name}}` placeholders as they are so
/// they are still filled in when sent.
pub(crate) fn form_encode(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let Some(len) = rest[start..].find("}}") else {
            break;
        };
        out.push_str(&encode(&rest[..start]));
        out.push_str(&rest[start..start + len + 2]);
        rest = &rest[start + len + 2..];
    }
    out.push_str(&encode(rest));
    out
}

/// `text` form-urlencoded: unreserved bytes as they are, space as `+`, others as `%XX`.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// A GraphQL body as a `GRAPHQL` request holds it: the query, then its variables as a
/// JSON object after a blank line when it has any. It needs no `Content-Type`: the engine
/// sends it as JSON.
fn graphql_body(
    graphql: Option<&Graphql>,
    notes: &mut Vec<String>,
) -> (String, Option<&'static str>, BodyType) {
    let Some(graphql) = graphql else {
        return (String::new(), None, BodyType::RawText);
    };
    let variables = match graphql.variables.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(vars)) if vars.is_empty() => None,
            Ok(vars @ Value::Object(_)) => Some(vars),
            _ => {
                notes.push("GraphQL variables are not a JSON object; left out".into());
                None
            }
        },
    };
    let query = graphql.query.trim_end();
    let text = match variables {
        None => query.to_string(),
        Some(vars) => {
            let vars = serde_json::to_string_pretty(&vars).expect("a JSON value always prints");
            format!("{query}\n\n{vars}")
        }
    };
    (text, None, BodyType::RawText)
}

/// Where an auth's value goes.
enum Placed {
    Header(String, String),
    Query(String, String),
}

/// Adds the header (or query parameter) `auth` sends. A header the request sets itself wins.
fn apply_auth(
    auth: &Auth,
    headers: &mut Vec<(String, String)>,
    url: &mut String,
    notes: &mut Vec<String>,
) {
    let (placed, credential) = match auth_place(auth) {
        Ok(Some(placed)) => placed,
        Ok(None) => return,
        Err(why) => return notes.push(why),
    };
    // Only a credential that was written needs moving out of the file.
    match place(placed, headers, url, &auth.kind) {
        Some(why) => notes.push(why),
        None => notes.extend(literal_credential(&auth.kind, &credential)),
    }
}

/// Writes `placed` into the request's query or headers; why not, if the request sets
/// that header itself.
fn place(
    placed: Placed,
    headers: &mut Vec<(String, String)>,
    url: &mut String,
    kind: &str,
) -> Option<String> {
    match placed {
        Placed::Query(key, value) => {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push_str(&format!("{sep}{key}={value}"));
            None
        }
        Placed::Header(name, value) => add_header(headers, name, value, kind),
    }
}

/// A note if `credential` is a literal value rather than a `{{variable}}`.
fn literal_credential(kind: &str, credential: &str) -> Option<String> {
    let literal = !credential.is_empty() && !credential.contains("{{");
    literal.then(|| {
        format!("{kind} auth holds a literal credential, now in the .http file; move it to a private env variable")
    })
}

/// Adds the auth header `name`, unless the request sets it itself: then a note.
fn add_header(
    headers: &mut Vec<(String, String)>,
    name: String,
    value: String,
    kind: &str,
) -> Option<String> {
    if headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
        return Some(format!(
            "{kind} auth left out: the request sets {name} itself"
        ));
    }
    headers.push((name, value));
    None
}

/// Where `auth`'s value goes and the credential in it; `None` for no auth; or why it is
/// left out.
fn auth_place(auth: &Auth) -> Result<Option<(Placed, String)>, String> {
    let param = |key: &str| auth_param(auth, key).unwrap_or_default();
    let authorization = |value: String| Placed::Header("Authorization".into(), value);
    Ok(Some(match auth.kind.as_str() {
        "noauth" => return Ok(None),
        "bearer" => (
            authorization(format!("Bearer {}", param("token"))),
            param("token"),
        ),
        "basic" => {
            let value = basic(&param("username"), &param("password")).ok_or(
                "basic auth uses variables, which can't be encoded ahead of time; left out (set an Authorization header)",
            )?;
            (authorization(value), param("password"))
        }
        "apikey" if param("in") == "query" => {
            (Placed::Query(param("key"), param("value")), param("value"))
        }
        "apikey" => (Placed::Header(param("key"), param("value")), param("value")),
        kind => {
            return Err(format!(
                "{kind} auth left out: it can't be written as a header"
            ));
        }
    }))
}

/// `Basic` and the base64 of `user:password`, unless either is a variable the app fills
/// only when sending.
fn basic(user: &str, password: &str) -> Option<String> {
    let pair = format!("{user}:{password}");
    if pair.contains("{{") {
        return None;
    }
    Some(format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(pair)
    ))
}

/// The parameter `key` of `auth`, from the list under its type's name.
fn auth_param(auth: &Auth, key: &str) -> Option<String> {
    auth.params
        .get(&auth.kind)?
        .as_array()?
        .iter()
        .find(|p| p.get("key").and_then(Value::as_str) == Some(key))
        .and_then(|p| text(p.get("value")?))
}

/// Notes for the `{{$name}}` dynamic variables `request` uses that reqtuitui can't draw.
fn dynamic_variables(request: &ApiRequest) -> Vec<String> {
    let texts = std::iter::once(request.url.as_str())
        .chain(
            request
                .headers
                .iter()
                .flat_map(|(n, v)| [n.as_str(), v.as_str()]),
        )
        .chain(request.body.content.as_deref());
    let mut seen = vec![];
    for name in texts.flat_map(variables::placeholders) {
        let drawn = matches!(dynamic::parse(name), Some(Ok(_)));
        if name.starts_with('$') && !drawn && !seen.iter().any(|s: &String| s == name) {
            seen.push(name.to_string());
        }
    }
    seen.into_iter()
        .map(|name| format!("uses {{{{{name}}}}}, a dynamic variable reqtuitui doesn't fill yet"))
        .collect()
}

/// Notes for the scripts in `events`.
fn scripts(at: &str, events: &[Event]) -> Vec<Note> {
    events
        .iter()
        .filter(|e| has_code(&e.script))
        .map(|e| Note {
            at: at.to_string(),
            what: format!(
                "{} script left out: Postman scripts can't run here",
                script_kind(&e.listen)
            ),
        })
        .collect()
}

/// The words a note uses for Postman's script event `listen`.
fn script_kind(listen: &str) -> &str {
    match listen {
        "prerequest" => "pre-request",
        "test" => "test",
        other => other,
    }
}

/// Whether `script` holds a line that isn't blank, so leaving it out loses something.
fn has_code(script: &Value) -> bool {
    match script.get("exec") {
        Some(Value::Array(lines)) => lines
            .iter()
            .any(|l| l.as_str().is_some_and(|l| !l.trim().is_empty())),
        Some(Value::String(code)) => !code.trim().is_empty(),
        _ => false,
    }
}

/// The collection's enabled variables as env variables; a note for each disabled one.
fn collection_variables(at: &str, pairs: &[Pair]) -> (Vec<EnvVariable>, Vec<Note>) {
    let mut notes = vec![];
    let variables = pairs
        .iter()
        .filter(|p| {
            if p.disabled {
                notes.push(Note {
                    at: at.to_string(),
                    what: format!("disabled collection variable {:?} left out", p.key),
                });
            }
            !p.disabled
        })
        .map(|p| variable(&p.key, &p.value, &p.kind))
        .collect();
    (variables, notes)
}

// -----------------------------------------
// Environments
// -----------------------------------------

/// The environment in `json`, with notes on what was left out; or why it can't be read.
pub fn environment(json: &str) -> Result<(Environment, Vec<Note>), String> {
    let pm: PmEnvironment =
        serde_json::from_str(json).map_err(|e| format!("not a Postman environment: {e}"))?;
    let mut notes = vec![];
    let variables = pm
        .values
        .iter()
        .filter(|v| {
            if !v.enabled {
                notes.push(Note {
                    at: pm.name.clone(),
                    what: format!(
                        "disabled variable {:?} left out: env files have no off switch",
                        v.key
                    ),
                });
            }
            v.enabled
        })
        .map(|v| variable(&v.key, &v.value, &v.kind))
        .collect();
    Ok((named_environment(&pm.name, variables), notes))
}

/// An environment called `name` holding `variables`, with certificate checks on.
fn named_environment(name: &str, variables: Vec<EnvVariable>) -> Environment {
    Environment {
        client_certificate: None,
        structured: Default::default(),
        id: name.to_string(),
        name: name.to_string(),
        variables,
        accept_invalid_certs: false,
        auth: Default::default(),
    }
}

/// The environments to write: each of `envs` with the collection's `variables` it doesn't
/// set itself; with no environment, one named `collection` holding them.
pub fn with_collection_variables(
    envs: Vec<Environment>,
    variables: &[EnvVariable],
    collection: &str,
) -> Vec<Environment> {
    if envs.is_empty() {
        return match variables.is_empty() {
            true => vec![],
            false => vec![named_environment(collection, variables.to_vec())],
        };
    }
    envs.into_iter()
        .map(|mut env| {
            let missing: Vec<EnvVariable> = variables
                .iter()
                .filter(|v| !env.variables.iter().any(|own| own.key == v.key))
                .cloned()
                .collect();
            env.variables.extend(missing);
            env
        })
        .collect()
}

/// Words in a variable name that mark a secret Postman wasn't told about.
const SECRET_WORDS: [&str; 8] = [
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "credential",
];

/// A variable, private when Postman marks it secret or its name says it is one.
fn variable(key: &str, value: &Value, kind: &str) -> EnvVariable {
    let lower = key.to_ascii_lowercase();
    EnvVariable {
        key: key.to_string(),
        value: text(value).unwrap_or_default(),
        enabled: true,
        private: kind == "secret" || SECRET_WORDS.iter().any(|w| lower.contains(w)),
    }
}

// -----------------------------------------
// Placing the import
// -----------------------------------------

/// Why the import would overwrite something: a folder of `tree_items` with the imported
/// folder's name, or an environment in `existing` with one of `new`'s names. Nothing is
/// written then. `source` names where to rename things: "Postman", "the spec".
pub fn clash(
    tree_items: &[CollectionItem],
    folder: &str,
    existing: &[Environment],
    new: &[Environment],
    source: &str,
) -> Option<String> {
    let folder_taken = tree_items.iter().any(|item| match item {
        CollectionItem::Folder(f) => f.name == folder,
        CollectionItem::Request(_) => false,
    });
    if folder_taken {
        return Some(format!(
            "a folder named {folder:?} is already in ./http; rename or move it first"
        ));
    }
    let twice = repeated_names(new);
    if !twice.is_empty() {
        return Some(format!(
            "environment(s) {} given more than once; each would overwrite the last, so rename them in {source} first",
            twice.join(", ")
        ));
    }
    let taken: Vec<&str> = new
        .iter()
        .filter(|env| existing.iter().any(|old| old.name == env.name))
        .map(|env| env.name.as_str())
        .collect();
    (!taken.is_empty()).then(|| {
        format!(
            "environment(s) {} already in ./http's env files; rename them in {source} or here first",
            taken.join(", ")
        )
    })
}

/// The names more than one of `envs` has, each once, in the order they first repeat.
fn repeated_names(envs: &[Environment]) -> Vec<&str> {
    let mut seen = std::collections::HashSet::new();
    let mut twice = vec![];
    for env in envs {
        if !seen.insert(env.name.as_str()) && !twice.contains(&env.name.as_str()) {
            twice.push(env.name.as_str());
        }
    }
    twice
}

/// How many requests and folders `items` holds, nested ones included.
pub fn counts(items: &[CollectionItem]) -> (usize, usize) {
    items
        .iter()
        .fold((0, 0), |(requests, folders), item| match item {
            CollectionItem::Request(_) => (requests + 1, folders),
            CollectionItem::Folder(f) => {
                let (r, d) = counts(&f.items);
                (requests + r, folders + 1 + d)
            }
        })
}

/// The report of an import: what was written, then what was left out, one line each.
pub fn report(folder: &Folder, envs: &[Environment], notes: &[Note]) -> String {
    let (requests, folders) = counts(&folder.items);
    let mut lines = vec![format!(
        "Imported {requests} request(s) in {folders} folder(s) into http/{}",
        folder.name
    )];
    for env in envs {
        let private = env.variables.iter().filter(|v| v.private).count();
        lines.push(format!(
            "Imported environment {}: {} variable(s), {private} of them private",
            env.name,
            env.variables.len()
        ));
    }
    if !notes.is_empty() {
        lines.push(format!("Not imported as-is ({}):", notes.len()));
        lines.extend(notes.iter().map(|n| format!("  {n}")));
    }
    lines.join("\n")
}

// -----------------------------------------
// Names and values
// -----------------------------------------

/// `name` as a folder name a `.http` workspace can hold: no `/`, `\`, line breaks or
/// leading dot.
pub(crate) fn folder_name(name: &str) -> String {
    let cleaned: String = one_line(name)
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end()
        .to_string();
    match cleaned.is_empty() {
        true => "Untitled".to_string(),
        false => cleaned,
    }
}

/// `name` on one line.
pub(crate) fn one_line(name: &str) -> String {
    name.split(['\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `name`, or `name 2`, `name 3`... if a sibling folder already has it.
fn unique(name: String, taken: &mut HashSet<String>) -> String {
    // One of `taken.len() + 1` names must be free, so the search is bounded.
    let candidate = std::iter::once(name.clone())
        .chain((2..).map(|n| format!("{name} {n}")))
        .take(taken.len() + 1)
        .find(|candidate| !taken.contains(candidate))
        .expect("one of taken.len() + 1 names is free");
    taken.insert(candidate.clone());
    candidate
}

/// A JSON scalar as text; `null` and anything else is `None`.
pub(crate) fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    const V21: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

    fn import(collection: Value) -> Imported {
        let mut collection = collection;
        collection["info"] = json!({"name": "Shop", "schema": V21});
        super::collection(&collection.to_string()).unwrap()
    }

    fn items(items: Value) -> Imported {
        import(json!({ "item": items }))
    }

    /// The requests of `items`, nested ones included, in order.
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
        assert_eq!(all.len(), 1, "{:?}", imported.notes);
        all[0]
    }

    fn notes(imported: &Imported) -> Vec<String> {
        imported.notes.iter().map(Note::to_string).collect()
    }

    fn header<'a>(request: &'a ApiRequest, name: &str) -> Option<&'a str> {
        request.headers.get(name).map(String::as_str)
    }

    fn shape(items: &[CollectionItem]) -> Vec<String> {
        items
            .iter()
            .flat_map(|item| match item {
                CollectionItem::Request(r) => vec![r.name.clone()],
                CollectionItem::Folder(f) => std::iter::once(format!("{}/", f.name))
                    .chain(shape(&f.items).into_iter().map(|s| format!("  {s}")))
                    .collect(),
            })
            .collect()
    }

    #[test]
    fn folders_and_requests_keep_their_order_and_names_a_workspace_can_hold() {
        let imported = items(json!([
            {"name": "Login", "request": "http://h/login"},
            {"name": "Users / Admin", "item": [{"name": "List\nall", "request": "http://h/u"}]},
            {"name": "Users / Admin", "item": []},
            {"name": "Users / Admin", "item": []},
            {"name": ".hidden", "item": []},
            {"name": "", "item": []},
            {"name": "Ghost"}
        ]));
        assert_eq!(imported.folder.name, "Shop");
        assert_eq!(
            shape(&imported.folder.items),
            [
                "Login",
                "Users - Admin/",
                "  List all",
                "Users - Admin 2/",
                "Users - Admin 3/",
                "hidden/",
                "Untitled/"
            ]
        );
        assert_eq!(counts(&imported.folder.items), (2, 5));
        assert_eq!(
            notes(&imported),
            ["Shop: \"Ghost\" is neither a request nor a folder; left out"]
        );
        let login = &requests(&imported.folder.items)[0];
        assert_eq!(
            (login.method.clone(), login.url.as_str()),
            (HttpMethod::GET, "http://h/login")
        );
    }

    #[test]
    fn only_v2_1_collections_are_read() {
        let v20 = json!({"info": {"name": "x", "schema": "https://schema.getpostman.com/json/collection/v2.0.0/collection.json"}});
        let err = collection(&v20.to_string()).unwrap_err();
        assert!(
            err.starts_with("only Postman Collection v2.1 can be imported"),
            "{err}"
        );
        let err = collection(r#"{"name": "dev", "values": []}"#).unwrap_err();
        assert!(err.starts_with("not a Postman collection: "), "{err}");
    }

    #[test]
    fn the_url_keeps_enabled_query_parameters_and_fills_path_variables() {
        let imported = items(json!([{"name": "r", "request": {"method": "get", "url": {
            "raw": "{{base}}/shops/:shop/items/:item?a=1&off=0&b",
            "query": [{"key": "a", "value": "1"}, {"key": "off", "value": "0", "disabled": true}, {"key": "b", "value": null}],
            "variable": [{"key": "shop", "value": 7}, {"key": "item", "value": ""}]
        }}}]));
        assert_eq!(only(&imported).url, "{{base}}/shops/7/items/{{item}}?a=1&b");
        assert_eq!(
            notes(&imported),
            [
                "Shop/r: path variable :item has no value; written as {{item}}",
                "Shop/r: disabled query parameter \"off\" left out",
            ]
        );
        let raw_query =
            items(json!([{"name": "r", "request": {"url": {"raw": " http://h/?x=1 "}}}]));
        assert_eq!(only(&raw_query).url, "http://h/?x=1");
        let none = items(json!([{"name": "r", "request": {"method": "GET"}}]));
        assert_eq!(only(&none).url, "");
    }

    #[test]
    fn auth_is_inherited_from_the_nearest_folder_and_a_requests_own_wins() {
        let imported = import(json!({
            "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{token}}"}]},
            "item": [
                {"name": "top", "request": {"url": "http://h/"}},
                {"name": "open", "request": {"url": "http://h/", "auth": {"type": "noauth"}}},
                {"name": "ops", "auth": {"type": "basic", "basic": [{"key": "username", "value": "admin"}, {"key": "password", "value": "pw"}]},
                 "item": [
                    {"name": "basic", "request": {"url": "http://h/"}},
                    {"name": "own", "request": {"url": "http://h/", "header": [{"key": "authorization", "value": "Token x"}]}},
                    {"name": "key", "request": {"url": "http://h/?a=1", "auth": {"type": "apikey", "apikey": [{"key": "key", "value": "k"}, {"key": "value", "value": "{{k}}"}, {"key": "in", "value": "query"}]}}},
                    {"name": "keyh", "request": {"url": "http://h/", "auth": {"type": "apikey", "apikey": [{"key": "key", "value": "X-Key"}, {"key": "value", "value": "{{k}}"}]}}},
                    {"name": "vars", "request": {"url": "http://h/", "auth": {"type": "basic", "basic": [{"key": "username", "value": "{{user}}"}]}}},
                    {"name": "aws", "request": {"url": "http://h/", "auth": {"type": "awsv4", "awsv4": []}}}
                 ]}
            ]
        }));
        let all = requests(&imported.folder.items);
        let auth: Vec<(&str, Option<&str>)> = all
            .iter()
            .map(|r| {
                (
                    r.name.as_str(),
                    header(r, "Authorization").or(header(r, "authorization")),
                )
            })
            .collect();
        assert_eq!(
            auth,
            [
                ("top", Some("Bearer {{token}}")),
                ("open", None),
                ("basic", Some("Basic YWRtaW46cHc=")),
                ("own", Some("Token x")),
                ("key", None),
                ("keyh", None),
                ("vars", None),
                ("aws", None),
            ]
        );
        assert_eq!(all[4].url, "http://h/?a=1&k={{k}}");
        assert_eq!(header(all[5], "X-Key"), Some("{{k}}"));
        assert_eq!(
            notes(&imported),
            [
                "Shop/ops/basic: basic auth holds a literal credential, now in the .http file; move it to a private env variable",
                "Shop/ops/own: basic auth left out: the request sets Authorization itself",
                "Shop/ops/vars: basic auth uses variables, which can't be encoded ahead of time; left out (set an Authorization header)",
                "Shop/ops/aws: awsv4 auth left out: it can't be written as a header",
            ]
        );
    }

    fn with_body(body: Value, header: Value) -> Imported {
        items(
            json!([{"name": "r", "request": {"method": "POST", "url": "http://h/", "header": header, "body": body}}]),
        )
    }

    #[test]
    fn a_raw_body_gets_the_content_type_postman_would_send_unless_one_is_set() {
        let json_body = with_body(
            json!({"mode": "raw", "raw": "{\"a\": 1}", "options": {"raw": {"language": "json"}}}),
            json!([]),
        );
        let r = only(&json_body);
        assert_eq!(
            (r.body.body_type.clone(), r.body.content.as_deref()),
            (BodyType::RawJson, Some("{\"a\": 1}"))
        );
        assert_eq!(header(r, "Content-Type"), Some("application/json"));

        let xml = with_body(
            json!({"mode": "raw", "raw": "<a/>", "options": {"raw": {"language": "xml"}}}),
            json!([]),
        );
        assert_eq!(header(only(&xml), "Content-Type"), Some("application/xml"));
        let text = with_body(json!({"mode": "raw", "raw": "hi"}), json!([]));
        assert_eq!(only(&text).body.body_type, BodyType::RawText);
        assert_eq!(header(only(&text), "Content-Type"), Some("text/plain"));

        let own = with_body(
            json!({"mode": "raw", "raw": "{}", "options": {"raw": {"language": "json"}}}),
            json!([{"key": "content-type", "value": "application/vnd.x+json"}]),
        );
        assert_eq!(
            only(&own).headers.len(),
            1,
            "the request's own Content-Type stays alone"
        );
        for empty in [
            json!({"mode": "raw", "raw": ""}),
            json!({"mode": "raw", "raw": "x", "disabled": true}),
            json!({}),
        ] {
            let none = with_body(empty, json!([]));
            assert_eq!(only(&none).body.body_type, BodyType::None);
            assert!(only(&none).headers.is_empty());
        }
    }

    #[test]
    fn form_and_graphql_bodies_are_written_as_postman_sends_them() {
        let form = with_body(
            json!({"mode": "urlencoded", "urlencoded": [
                {"key": "name", "value": "Ada L/ove"}, {"key": "pass", "value": "{{pw}}&"}, {"key": "x", "value": "1", "disabled": true}
            ]}),
            json!([]),
        );
        let r = only(&form);
        assert_eq!(
            r.body.content.as_deref(),
            Some("name=Ada+L%2Fove&pass={{pw}}%26")
        );
        assert_eq!(
            (r.body.body_type.clone(), header(r, "Content-Type")),
            (
                BodyType::FormData,
                Some("application/x-www-form-urlencoded")
            )
        );
        assert_eq!(notes(&form), ["Shop/r: disabled form field \"x\" left out"]);

        let graphql =
            |graphql: Value| with_body(json!({"mode": "graphql", "graphql": graphql}), json!([]));
        let written = |imported: &Imported| {
            let r = only(imported);
            (
                r.method.clone(),
                r.body.body_type.clone(),
                r.body.content.clone(),
                r.headers.is_empty(),
            )
        };
        assert_eq!(
            written(&graphql(
                json!({"query": "query ($n: Int) { a(n: $n) }\n", "variables": "{\"n\": 1}"})
            )),
            (
                HttpMethod::GRAPHQL,
                BodyType::RawText,
                Some("query ($n: Int) { a(n: $n) }\n\n{\n  \"n\": 1\n}".into()),
                true
            )
        );
        for variables in [json!(null), json!(""), json!(" {} ")] {
            let none = graphql(json!({"query": "{ a }", "variables": variables}));
            assert_eq!(
                written(&none),
                (
                    HttpMethod::GRAPHQL,
                    BodyType::RawText,
                    Some("{ a }".into()),
                    true
                ),
                "{variables}"
            );
            assert!(notes(&none).is_empty(), "{variables}");
        }
        for variables in ["{{vars}}", "[1]"] {
            let bad = graphql(json!({"query": "{ a }", "variables": variables}));
            assert_eq!(written(&bad).2.as_deref(), Some("{ a }"));
            assert_eq!(
                notes(&bad),
                ["Shop/r: GraphQL variables are not a JSON object; left out"]
            );
        }
        let none = with_body(json!({"mode": "graphql"}), json!([]));
        assert_eq!(only(&none).body.body_type, BodyType::None);
        assert_eq!(only(&none).method, HttpMethod::POST);
        let blank = graphql(json!({"query": "  "}));
        assert_eq!(
            only(&blank).method,
            HttpMethod::POST,
            "no query: no GraphQL request"
        );
        let over_get = items(
            json!([{"name": "r", "request": {"method": "GET", "url": "http://h/",
            "body": {"mode": "graphql", "graphql": {"query": "{ a }"}}}}]),
        );
        assert_eq!(only(&over_get).method, HttpMethod::GRAPHQL);
        assert_eq!(
            notes(&over_get),
            ["Shop/r: GraphQL over GET written as GRAPHQL, sent as POST"]
        );
        let disabled = items(
            json!([{"name": "r", "request": {"method": "POST", "url": "http://h/",
            "body": {"mode": "graphql", "disabled": true, "graphql": {"query": "{ a }"}}}}]),
        );
        assert_eq!(only(&disabled).method, HttpMethod::POST);

        let file = with_body(json!({"mode": "formdata", "formdata": []}), json!([]));
        assert_eq!(only(&file).body.body_type, BodyType::None);
        assert_eq!(
            notes(&file),
            ["Shop/r: formdata body left out: a .http request can't hold it yet"]
        );
    }

    #[test]
    fn what_has_no_place_in_a_http_file_is_named_in_the_notes() {
        let imported = import(json!({
            "event": [{"listen": "prerequest", "script": {"exec": ["pm.x()"]}}, {"listen": "test", "script": {"exec": ["", " "]}}],
            "item": [
                {"name": "f", "event": [{"listen": "test", "script": {"exec": "pm.y()"}}], "item": [
                    {"name": "r", "event": [{"listen": "other", "script": {"exec": ["z"]}}], "response": [{}, {}],
                     "request": {"method": "GET", "url": "http://h/{{$randomCity}}", "header": "X-A: {{$randomCity}}\n \nX-B: {{$timestamp}}\nX-C: {{$randomFirstName}}\nnot a header"}},
                    {"name": "purge", "request": {"method": "PURGE", "url": "http://h/"}},
                    {"name": "cut", "request": {"method": "POST", "url": "http://h/", "body": {"mode": "raw", "raw": "a\n### b"}}},
                    {"name": "off", "request": {"url": "http://h/", "header": [{"key": "X-Off", "value": "1", "disabled": true}]}}
                ]}
            ]
        }));
        assert_eq!(
            notes(&imported),
            [
                "Shop: pre-request script left out: Postman scripts can't run here",
                "Shop/f: test script left out: Postman scripts can't run here",
                "Shop/f/r: other script left out: Postman scripts can't run here",
                "Shop/f/r: 2 saved example response(s) left out",
                "Shop/f/r: header line \"not a header\" left out: it has no `:`",
                "Shop/f/r: uses {{$randomCity}}, a dynamic variable reqtuitui doesn't fill yet",
                "Shop/f/r: uses {{$randomFirstName}}, a dynamic variable reqtuitui doesn't fill yet",
                "Shop/f/purge: left out: method PURGE is not supported",
                "Shop/f/cut: left out: a body line starts with `###` or `>`, which would end the request",
                "Shop/f/off: disabled header \"X-Off\" left out",
            ]
        );
        let names: Vec<&str> = requests(&imported.folder.items)
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, ["r", "off"]);
        assert_eq!(requests(&imported.folder.items)[0].headers.len(), 3);
    }

    #[test]
    fn collection_variables_go_into_every_environment_where_it_has_no_value_of_its_own() {
        let imported = import(json!({"item": [], "variable": [
            {"key": "base", "value": "http://h"}, {"key": "apiKey", "value": "k"}, {"key": "off", "value": "x", "disabled": true}
        ]}));
        assert_eq!(
            notes(&imported),
            ["Shop: disabled collection variable \"off\" left out"]
        );
        let dev = named_environment("dev", vec![variable("base", &json!("http://dev"), "")]);
        let envs = with_collection_variables(vec![dev], &imported.variables, "Shop");
        let values: Vec<(&str, &str, bool)> = envs[0]
            .variables
            .iter()
            .map(|v| (v.key.as_str(), v.value.as_str(), v.private))
            .collect();
        assert_eq!(
            values,
            [("base", "http://dev", false), ("apiKey", "k", true)]
        );

        let alone = with_collection_variables(vec![], &imported.variables, "Shop");
        assert_eq!(
            (
                alone.len(),
                alone[0].name.as_str(),
                alone[0].variables.len()
            ),
            (1, "Shop", 2)
        );
        assert!(with_collection_variables(vec![], &[], "Shop").is_empty());
    }

    #[test]
    fn an_environment_keeps_its_secrets_private_and_names_what_it_left_out() {
        let (env, notes) = environment(
            &json!({"name": "dev", "values": [
                {"key": "host", "value": "h", "type": "default", "enabled": true},
                {"key": "pin", "value": 1234, "type": "secret"},
                {"key": "AuthToken", "value": "t"},
            {"key": "debug", "value": true},
                {"key": "old", "value": "x", "enabled": false}
            ]})
            .to_string(),
        )
        .unwrap();
        let values: Vec<(&str, &str, bool)> = env
            .variables
            .iter()
            .map(|v| (v.key.as_str(), v.value.as_str(), v.private))
            .collect();
        assert_eq!(
            values,
            [
                ("host", "h", false),
                ("pin", "1234", true),
                ("AuthToken", "t", true),
                ("debug", "true", false)
            ]
        );
        assert_eq!((env.id.as_str(), env.name.as_str()), ("dev", "dev"));
        assert_eq!(
            notes.iter().map(Note::to_string).collect::<Vec<_>>(),
            ["dev: disabled variable \"old\" left out: env files have no off switch"]
        );
        let err = environment("{}").unwrap_err();
        assert!(err.starts_with("not a Postman environment: "), "{err}");
    }

    #[test]
    fn an_import_never_takes_a_folder_or_environment_name_already_in_use() {
        let tree =
            items(json!([{"name": "Shop", "item": []}, {"name": "r", "request": "http://h/"}]))
                .folder
                .items;
        let dev = || named_environment("dev", vec![]);
        let qa = || named_environment("qa", vec![]);
        assert_eq!(
            clash(&tree, "Shop", &[], &[], "Postman").as_deref(),
            Some("a folder named \"Shop\" is already in ./http; rename or move it first")
        );
        assert_eq!(
            clash(&tree, "r", &[dev()], &[qa()], "Postman"),
            None,
            "a request is not a folder"
        );
        assert_eq!(
            clash(&tree, "New", &[dev(), qa()], &[qa(), dev()], "Postman").as_deref(),
            Some(
                "environment(s) qa, dev already in ./http's env files; rename them in Postman or here first"
            )
        );
    }

    #[test]
    fn an_import_never_writes_two_environments_with_one_name() {
        let env = |name: &str| named_environment(name, vec![]);
        let given = [env("dev"), env("qa"), env("dev"), env("dev"), env("qa")];
        assert_eq!(
            clash(&[], "New", &[env("dev")], &given, "Postman").as_deref(),
            Some(
                "environment(s) dev, qa given more than once; each would overwrite the last, so rename them in Postman first"
            )
        );
        assert_eq!(
            clash(&[], "New", &[], &[env("dev"), env("qa")], "Postman"),
            None
        );
    }

    #[test]
    fn the_report_says_what_was_written_then_what_was_left_out() {
        let imported = items(
            json!([{"name": "f", "item": [{"name": "r", "request": "http://h/"}]}, {"name": "x"}]),
        );
        let env = named_environment(
            "dev",
            vec![
                variable("a", &json!("1"), ""),
                variable("b", &json!("2"), "secret"),
            ],
        );
        assert_eq!(
            report(&imported.folder, &[env], &imported.notes),
            "Imported 1 request(s) in 1 folder(s) into http/Shop\n\
             Imported environment dev: 2 variable(s), 1 of them private\n\
             Not imported as-is (1):\n  Shop: \"x\" is neither a request nor a folder; left out"
        );
        assert_eq!(
            report(&imported.folder, &[], &[]),
            "Imported 1 request(s) in 1 folder(s) into http/Shop"
        );
    }

    /// A form body decoded as a server would.
    fn decode(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = vec![];
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => out.push(b' '),
                b'%' => {
                    out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                    i += 2;
                }
                b => out.push(b),
            }
            i += 1;
        }
        String::from_utf8(out).unwrap()
    }

    proptest! {
        #[test]
        fn form_encoding_decodes_back_and_leaves_only_safe_characters(text in "\\PC*") {
            let encoded = form_encode(&text.replace("{{", ""));
            prop_assert_eq!(decode(&encoded), text.replace("{{", ""));
            prop_assert!(encoded.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~+%".contains(&b)));
        }

        #[test]
        fn placeholders_survive_form_encoding(name in "[a-z$.]{1,8}", before in "[ &=a]{0,3}") {
            let text = format!("{before}{{{{{name}}}}}");
            let encoded = form_encode(&text);
            let expected = format!("{{{{{}}}}}", name);
            prop_assert!(encoded.ends_with(&expected));
        }

        #[test]
        fn any_name_becomes_a_folder_name_a_workspace_can_hold(name in "\\PC*|[./\\\\\n ]{0,6}") {
            let folder = folder_name(&name);
            prop_assert!(!folder.is_empty());
            prop_assert!(!folder.starts_with('.'));
            prop_assert!(!folder.contains(['/', '\\', '\n', '\r', '\0']));
        }
    }
}
