//! `{{...}}` values that come from earlier requests, filled in before a request is sent.
//!
//! The rule: in a request's URL, headers and body, `{{name}}` is the global variable
//! `name` when a response handler set one (`client.global.set`; a list or an object is read
//! as [`crate::value_lists`] says), and
//! `{{login.response.body.$.token}}` / `{{login.response.headers.X-Token}}` (REST Client
//! request variables) is that value from the latest response of the request named `login`
//! in the same file. Anything else is left for the environment. A request variable that
//! can't be filled in is an error naming it, as sending `{{login...}}` as text would fail
//! at the server in a way that hides why.

use regex::{Captures, Regex};
use serde_json::Value;
use serde_json_path::JsonPath;

use crate::models::{ApiRequest, ApiResponse, Collection, CollectionItem};
use crate::run::Entry;
use crate::value_lists::{self, Variables};

/// A REST Client request variable: a value from the latest response of `request`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestVariable {
    pub request: String,
    pub part: Part,
}

/// Which part of the response a request variable reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// `body.*`: the whole body.
    Body,
    /// `body.$...`: the first JSONPath match in a JSON body.
    BodyPath(String),
    /// `headers.Name`: the first header of that name, any case.
    Header(String),
}

/// Whether `inner`, the text between `{{` and `}}`, is a request variable: `None` if not,
/// else the variable or why it can't be one.
pub fn request_variable(inner: &str) -> Option<Result<RequestVariable, String>> {
    let (request, rest) = inner.split_once('.')?;
    let (source, rest) = rest.split_once('.').unwrap_or((rest, ""));
    if !matches!(source, "response" | "request") {
        return None;
    }
    Some(parse_part(source, rest).map(|part| RequestVariable {
        request: request.to_string(),
        part,
    }))
}

fn parse_part(source: &str, rest: &str) -> Result<Part, String> {
    if source == "request" {
        return Err("only response values can be used, not request ones".into());
    }
    match rest.split_once('.').unwrap_or((rest, "")) {
        ("body", "*") => Ok(Part::Body),
        ("body", path) if path.starts_with('$') => Ok(Part::BodyPath(path.to_string())),
        ("body", path) if path.starts_with('/') => {
            Err("XPath is not supported; use JSONPath ($...)".into())
        }
        ("headers", name) if !name.is_empty() => Ok(Part::Header(name.to_string())),
        _ => Err("expected response.body.*, response.body.$..., or response.headers.Name".into()),
    }
}

/// `variable`'s value in `response`.
pub fn value(variable: &RequestVariable, response: &ApiResponse) -> Result<String, String> {
    match &variable.part {
        Part::Body => Ok(response.body.clone()),
        Part::Header(name) => response
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
            .ok_or_else(|| format!("the response has no {name} header")),
        Part::BodyPath(path) => json_value(path, &response.body),
    }
}

/// The first match of JSONPath `path` in `body`: a string as its text, anything else as
/// JSON.
fn json_value(path: &str, body: &str) -> Result<String, String> {
    let query = JsonPath::parse(path).map_err(|e| format!("JSONPath {path:?}: {e}"))?;
    let json: Value =
        serde_json::from_str(body).map_err(|e| format!("the response body is not JSON: {e}"))?;
    match query.query(&json).first() {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(other) => Ok(other.to_string()),
        None => Err(format!("JSONPath {path} matched nothing in the response")),
    }
}

/// The requests of the file that holds request `id`: those directly in the same folder, as
/// the workspace makes each `.http` file a folder. Empty if `id` is not in `tree`.
pub fn file_requests<'a>(tree: &'a Collection, id: &str) -> Vec<&'a ApiRequest> {
    file_of(&tree.items, id)
        .map(requests_in)
        .unwrap_or_default()
}

/// The requests of the file at `path` in the workspace: those with an id in it.
pub fn requests_at(tree: &Collection, path: &str) -> Result<Vec<Entry>, String> {
    let mut found = vec![];
    collect_at(&tree.items, path, &mut found);
    match found.is_empty() {
        true => Err(format!(
            "the app has no request of {path}: it reads only the files in http/"
        )),
        false => Ok(found),
    }
}

/// Adds the requests of the file at `path` under `items` to `found`.
fn collect_at(items: &[CollectionItem], path: &str, found: &mut Vec<Entry>) {
    for item in items {
        match item {
            CollectionItem::Request(r) if crate::reuse::file_of(&r.id) == path => {
                found.push((r.name.clone(), Ok(r.clone())));
            }
            CollectionItem::Request(_) => {}
            CollectionItem::Folder(folder) => collect_at(&folder.items, path, found),
        }
    }
}

/// The requests a `{{name.response...}}` in `request` may read, the first of a name
/// winning: its own file's, then those of the files it imports.
pub fn in_reach(tree: &Collection, request: &ApiRequest) -> Vec<ApiRequest> {
    let own = file_requests(tree, &request.id).into_iter().cloned();
    let imported = crate::reuse::imported_paths(request)
        .filter_map(|path| requests_at(tree, &path).ok())
        .flatten()
        .filter_map(|(_, request)| request.ok());
    own.chain(imported).collect()
}

/// The items of the folder (or root) that directly holds request `id`.
fn file_of<'a>(items: &'a [CollectionItem], id: &str) -> Option<&'a [CollectionItem]> {
    let here = items
        .iter()
        .any(|item| matches!(item, CollectionItem::Request(r) if r.id == id));
    if here {
        return Some(items);
    }
    items.iter().find_map(|item| match item {
        CollectionItem::Folder(folder) => file_of(&folder.items, id),
        CollectionItem::Request(_) => None,
    })
}

fn requests_in(items: &[CollectionItem]) -> Vec<&ApiRequest> {
    items
        .iter()
        .filter_map(|item| match item {
            CollectionItem::Request(r) => Some(r),
            CollectionItem::Folder(_) => None,
        })
        .collect()
}

/// The latest response of the request named `name` among `requests`, those `asking`, the
/// sending request, may read, from `responses` (by request id).
pub fn latest_response<'a>(
    name: &str,
    asking: &ApiRequest,
    requests: &[&ApiRequest],
    responses: &'a std::collections::HashMap<String, ApiResponse>,
) -> Result<&'a ApiResponse, String> {
    let request = requests.iter().find(|r| r.name == name).ok_or_else(|| {
        match asking.imports.is_empty() {
            true => format!("no request named '{name}' in this file"),
            false => format!(
                "no request named '{name}' in this file or in what it imports: {}",
                asking.imports.join(", ")
            ),
        }
    })?;
    responses
        .get(&request.id)
        .ok_or_else(|| format!("'{name}' has no response yet; send it first"))
}

/// `text` with `names` and request variables filled in, as the request's send `at` (from 0)
/// takes them from their lists. `response_of` gives the latest response of a request by
/// name, or why there is none.
pub fn fill(
    text: &str,
    names: &Variables,
    at: usize,
    response_of: &dyn Fn(&str) -> Result<ApiResponse, String>,
) -> Result<String, String> {
    let mut failure = None;
    let filled = placeholder().replace_all(text, |caps: &Captures| {
        let inner = caps[1].trim();
        let found = match request_variable(inner) {
            Some(variable) => {
                Some(variable.and_then(|v| response_of(&v.request).and_then(|r| value(&v, &r))))
            }
            None => value_lists::find(inner, names).map(|found| {
                found
                    .and_then(|found| value_lists::taken(found, at))
                    .map(|value| value_lists::text(&value))
            }),
        };
        match found {
            Some(Ok(value)) => value,
            Some(Err(why)) => {
                failure.get_or_insert_with(|| format!("{{{{{inner}}}}}: {why}"));
                caps[0].to_string()
            }
            None => caps[0].to_string(),
        }
    });
    match failure {
        Some(why) => Err(why),
        None => Ok(filled.into_owned()),
    }
}

/// `req` with `names` and request variables filled into its URL, header values and body, as
/// its send `at` (from 0) takes them from their lists, or why one can't be. `response_of` gives the latest response of a request by name.
pub fn fill_request(
    mut req: ApiRequest,
    names: &Variables,
    at: usize,
    response_of: &dyn Fn(&str) -> Result<ApiResponse, String>,
) -> Result<ApiRequest, String> {
    let fill = |text: &str| fill(text, names, at, response_of);
    req.url = crate::sent_url::fill_each(&req.url, fill)?;
    // Names too: the engine fills the environment into header names, so globals go there
    // as well.
    req.headers = std::mem::take(&mut req.headers)
        .into_iter()
        .map(|(name, value)| Ok((fill(&name)?, fill(&value)?)))
        .collect::<Result<_, String>>()?;
    if let Some(body) = &req.body.content {
        req.body.content = Some(fill(body)?);
    }
    if let Some(save) = &mut req.save_to {
        save.path = fill(&save.path)?;
    }
    Ok(req)
}

/// The texts of `request` that may hold `{{...}}`: URL, header names and values, body, and
/// the path a `>>` line saves its response to.
pub fn texts(request: &ApiRequest) -> impl Iterator<Item = &str> {
    let mut headers: Vec<(&String, &String)> = request.headers.iter().collect();
    // Headers are a map; sorted, so the order things are named in is the same every run.
    headers.sort();
    let headers: Vec<&str> = headers
        .into_iter()
        .flat_map(|(name, value)| [name.as_str(), value.as_str()])
        .collect();
    std::iter::once(request.url.as_str())
        .chain(headers)
        .chain(request.body.content.as_deref())
        .chain(request.save_to.as_ref().map(|save| save.path.as_str()))
}

/// The names inside every `{{ ... }}` left in `text`, trimmed, in order.
pub fn placeholders(text: &str) -> impl Iterator<Item = &str> {
    placeholder()
        .captures_iter(text)
        .map(|caps| caps.get(1).map_or("", |m| m.as_str()).trim())
}

/// `{{ ... }}`, as the environment's substitution reads it.
pub(crate) fn placeholder() -> &'static Regex {
    static PLACEHOLDER: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PLACEHOLDER.get_or_init(|| Regex::new(r"\{\{(.+?)\}\}").expect("a valid regex"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login() -> ApiResponse {
        ApiResponse {
            stream: None,
            messages: None,
            status_code: 200,
            headers: vec![("X-Token".into(), "h-1".into())],
            body: r#"{"token":"t-1","user":{"id":7,"roles":["a","b"]}}"#.into(),
            duration_ms: 1,
            url: "http://h/login".into(),
            raw: None,
        }
    }

    fn responses(name: &str) -> Result<ApiResponse, String> {
        match name {
            "login" => Ok(login()),
            other => Err(format!("'{other}' has no response yet; send it first")),
        }
    }

    fn fill_with(text: &str, globals: &[(&str, &str)]) -> Result<String, String> {
        let globals = globals
            .iter()
            .map(|(k, v)| (k.to_string(), (*v).into()))
            .collect();
        fill(text, &globals, 0, &responses)
    }

    #[test]
    fn request_variables_read_the_body_by_jsonpath_or_whole_and_headers() {
        assert_eq!(
            fill_with("Bearer {{login.response.body.$.token}}", &[]).unwrap(),
            "Bearer t-1"
        );
        assert_eq!(
            fill_with(
                "{{ login.response.body.$.user.id }}/{{login.response.body.$.user.roles}}",
                &[]
            )
            .unwrap(),
            "7/[\"a\",\"b\"]"
        );
        assert_eq!(
            fill_with("{{login.response.headers.x-token}}", &[]).unwrap(),
            "h-1"
        );
        assert_eq!(
            fill_with("{{login.response.body.*}}", &[]).unwrap(),
            login().body
        );
    }

    #[test]
    fn globals_fill_in_and_everything_else_is_left_for_the_environment() {
        assert_eq!(
            fill_with(
                "{{host}}/u/{{id}}?t={{ token }}",
                &[("id", "7"), ("token", "x")]
            )
            .unwrap(),
            "{{host}}/u/7?t=x"
        );
        assert_eq!(
            fill_with("{{a.b}} {{a.responses.c}}", &[]).unwrap(),
            "{{a.b}} {{a.responses.c}}"
        );
    }

    #[test]
    fn a_request_variable_that_cannot_be_filled_names_itself_and_why() {
        let cases = [
            (
                "{{other.response.body.*}}",
                "'other' has no response yet; send it first",
            ),
            (
                "{{login.response.body.$.nope}}",
                "JSONPath $.nope matched nothing in the response",
            ),
            (
                "{{login.response.headers.X-None}}",
                "the response has no X-None header",
            ),
            (
                "{{login.request.body.*}}",
                "only response values can be used, not request ones",
            ),
            (
                "{{login.response.body.//a}}",
                "XPath is not supported; use JSONPath ($...)",
            ),
            (
                "{{login.response.status}}",
                "expected response.body.*, response.body.$..., or response.headers.Name",
            ),
            (
                "{{login.response.body.token}}",
                "expected response.body.*, response.body.$..., or response.headers.Name",
            ),
            (
                "{{login.response.headers.}}",
                "expected response.body.*, response.body.$..., or response.headers.Name",
            ),
            (
                "{{login.response}}",
                "expected response.body.*, response.body.$..., or response.headers.Name",
            ),
        ];
        for (text, why) in cases {
            let inner = &text[2..text.len() - 2];
            assert_eq!(
                fill_with(text, &[]),
                Err(format!("{{{{{inner}}}}}: {why}")),
                "{text}"
            );
        }
        let bad_path = fill_with("{{login.response.body.$[}}", &[]).unwrap_err();
        assert!(
            bad_path.starts_with("{{login.response.body.$[}}: JSONPath \"$[\": "),
            "{bad_path}"
        );
    }

    #[test]
    fn a_body_that_is_not_json_has_no_jsonpath_values() {
        let text = ApiResponse {
            body: "plain".into(),
            ..login()
        };
        let variable = request_variable("login.response.body.$.a")
            .unwrap()
            .unwrap();
        assert_eq!(
            value(&variable, &text),
            Err("the response body is not JSON: expected value at line 1 column 1".into())
        );
    }

    fn request(id: &str, name: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: id.into(),
            name: name.into(),
            url: String::new(),
            method: crate::models::HttpMethod::GET,
            headers: Default::default(),
            response_handlers: vec![],
            pre_request: vec![],
            body: crate::models::RequestBody {
                body_type: crate::models::BodyType::None,
                content: None,
            },
            save_to: None,
            directives: Default::default(),
        }
    }

    #[test]
    fn a_files_requests_are_those_in_the_folder_holding_the_request() {
        use crate::models::Folder;
        let file = |id: &str, items| {
            CollectionItem::Folder(Folder {
                id: id.into(),
                name: id.into(),
                items,
            })
        };
        let req = |id: &str| CollectionItem::Request(request(id, id));
        let tree = Collection {
            id: "root".into(),
            name: "root".into(),
            description: None,
            items: vec![
                req("top"),
                file("a.http", vec![req("a1"), req("a2")]),
                file("dir", vec![file("b.http", vec![req("b1")]), req("loose")]),
            ],
        };
        let ids = |id: &str| -> Vec<String> {
            file_requests(&tree, id)
                .iter()
                .map(|r| r.id.clone())
                .collect()
        };
        assert_eq!(ids("a2"), ["a1", "a2"]);
        assert_eq!(ids("b1"), ["b1"]);
        assert_eq!(ids("loose"), ["loose"]);
        assert_eq!(ids("top"), ["top"]);
        assert!(ids("gone").is_empty());
    }

    #[test]
    fn the_latest_response_is_found_by_name_among_the_files_requests() {
        let (a, b) = (request("1", "login"), request("2", "list"));
        let requests = [&a, &b];
        let responses = std::collections::HashMap::from([("1".to_string(), login())]);
        assert_eq!(
            latest_response("login", &a, &requests, &responses),
            Ok(&login())
        );
        assert_eq!(
            latest_response("list", &a, &requests, &responses),
            Err("'list' has no response yet; send it first".into())
        );
        assert_eq!(
            latest_response("gone", &a, &requests, &responses),
            Err("no request named 'gone' in this file".into())
        );
        let importing = ApiRequest {
            imports: vec!["./x.http".into(), "y.http".into()],
            ..a.clone()
        };
        assert_eq!(
            latest_response("gone", &importing, &requests, &responses),
            Err(
                "no request named 'gone' in this file or in what it imports: \
                 ./x.http, y.http"
                    .into()
            )
        );
    }
}
