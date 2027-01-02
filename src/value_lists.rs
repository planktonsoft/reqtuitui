//! One request sent once per value of a list, as JetBrains' ijhttp sends it.
//!
//! The rule: a variable can hold a list or an object (`request.variables.set("users",
//! [...])`, `client.global.set`, or an array in the environment file). `{{users}}`,
//! `{{users[0].name}}` and `{{$.users..name}}`, a JSONPath over all the variables, read it.
//! One that names a list (an array, or a path that can match more than once) makes its
//! request go out once per value, in order, each send taking the next value of every list
//! it uses; any other is the same value in each send. Lists used together go out in pairs,
//! so they must be the same length.
//!
//! Unlike ijhttp, which sends the `{{...}}` itself where a list has run out, a request whose
//! lists differ in length, are empty, or match nothing is refused before anything is sent.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use serde_json_path::JsonPath;

use crate::models::ApiRequest;
use crate::variables;

/// Variables by name. Text is a JSON string; lists and objects keep their structure.
pub type Variables = BTreeMap<String, Value>;

/// What a `{{...}}` stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// The same value in every send.
    One(Value),
    /// A list: each send takes the next value.
    Each(Vec<Value>),
}

/// Which send of a list this is, e.g. the first (`at` 0) of 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Turn {
    pub at: usize,
    pub of: usize,
}

impl fmt::Display for Turn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} of {}", self.at + 1, self.of)
    }
}

/// What response handlers can read of the request they answer, as JetBrains' `request`.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Sent {
    /// Which send of a list it was, from 0; none when the request uses no list.
    pub iteration: Option<usize>,
    /// For each `{{...}}` in the URL, the headers (by name) and the body, in that order, the
    /// value it took from its list; null for one that names no list.
    pub templates: Vec<Value>,
    /// The request variables its pre-request scripts set.
    pub variables: Variables,
}

/// `value` as a request sends it: a string as its text, a list or object laid out as
/// ijhttp does, anything else as JSON.
pub fn text(value: &Value) -> String {
    laid_out(value, 0)
}

/// [`text`], for a value inside `depth` objects.
fn laid_out(value: &Value, depth: usize) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) if items.is_empty() => "[ ]".into(),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(|item| nested(item, depth)).collect();
            format!("[ {} ]", items.join(", "))
        }
        Value::Object(fields) if fields.is_empty() => "{ }".into(),
        Value::Object(fields) => {
            let indent = "  ".repeat(depth + 1);
            let fields: Vec<String> = fields
                .iter()
                .map(|(name, value)| {
                    let name = Value::from(name.as_str());
                    format!("{indent}{name} : {}", nested(value, depth + 1))
                })
                .collect();
            format!("{{\n{}\n{}}}", fields.join(",\n"), "  ".repeat(depth))
        }
        other => other.to_string(),
    }
}

/// `value` inside a list or object, where a string keeps its quotes.
fn nested(value: &Value, depth: usize) -> String {
    match value {
        Value::String(_) => value.to_string(),
        _ => laid_out(value, depth),
    }
}

/// What `inner`, the text between `{{` and `}}`, stands for among `names`; `None` when it
/// names none of them, and why not when it is a path that can't be followed.
pub fn find(inner: &str, names: &Variables) -> Option<Result<Found, String>> {
    if is_path(inner) {
        let all = Value::Object(names.clone().into_iter().collect());
        return Some(follow(inner, &all));
    }
    let named = || names.get(inner).map(one_or_each);
    let root = root(inner);
    let Some(value) = names.get(root).filter(|v| v.is_array() || v.is_object()) else {
        return named().map(Ok);
    };
    // A field wins over a variable whose own name has a dot in it, as in ijhttp.
    match follow(&format!("${}", &inner[root.len()..]), value) {
        Ok(found) => Some(Ok(found)),
        Err(why) => Some(named().ok_or(why)),
    }
}

/// The name of the variable `inner` reads: `users` in `{{users[0].name}}` and in
/// `{{$.users..name}}`; empty for a path that names none first, like `$..name`.
pub fn root(inner: &str) -> &str {
    let inner = inner.strip_prefix("$.").unwrap_or(inner);
    &inner[..inner.find(['.', '[']).unwrap_or(inner.len())]
}

/// Whether `inner` is a JSONPath over the variables; `$uuid` and `$random.integer()` are
/// dynamic variables.
pub fn is_path(inner: &str) -> bool {
    inner.starts_with("$.") || inner.starts_with("$[")
}

/// What JSONPath `path` finds in `value`.
fn follow(path: &str, value: &Value) -> Result<Found, String> {
    let query = JsonPath::parse(path).map_err(|e| format!("JSONPath {path:?}: {e}"))?;
    let nodes = query.query(value);
    match (is_singular(path), nodes.first()) {
        (_, None) => Err("matches nothing in the variables that are set".into()),
        (true, Some(node)) => Ok(one_or_each(node)),
        (false, Some(_)) => Ok(Found::Each(
            nodes.iter().map(|&node| node.clone()).collect(),
        )),
    }
}

/// What a name that holds `value` stands for: an array is a list, whatever its length.
fn one_or_each(value: &Value) -> Found {
    match value {
        Value::Array(items) => Found::Each(items.clone()),
        other => Found::One(other.clone()),
    }
}

/// Whether the valid JSONPath `path` matches at most once whatever it is used on: it has
/// no wildcard, slice, filter, union or `..` outside a quoted name.
fn is_singular(path: &str) -> bool {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"'(\\.|[^'\\])*'|"(\\.|[^"\\])*""#).expect("a valid regex"));
    let unquoted = QUOTED.replace_all(path, "");
    !unquoted.contains(['*', ':', '?', ',']) && !unquoted.contains("..")
}

/// The value `found` gives send `at`, or why it has none for it.
pub fn taken(found: Found, at: usize) -> Result<Value, String> {
    match found {
        Found::One(value) => Ok(value),
        Found::Each(mut values) if at < values.len() => Ok(values.swap_remove(at)),
        Found::Each(values) => Err(format!(
            "the list has {}, so none for send {}",
            counted(values.len()),
            at + 1
        )),
    }
}

/// How many times `request` goes out with `names`: once per value of the lists it uses,
/// `None` when it uses none; or why its lists can't go out. Lists used together pair up by
/// position, so they must be the same length; an empty list is refused rather than read as
/// "send nothing", and a list of one value is still a list.
pub fn sends(request: &ApiRequest, names: &Variables) -> Result<Option<usize>, String> {
    let mut lists: Vec<(&str, usize)> = vec![];
    for inner in variables::texts(request).flat_map(variables::placeholders) {
        if let Some(values) = list(inner, names)?
            && !lists.iter().any(|(known, _)| *known == inner)
        {
            lists.push((inner, values.len()));
        }
    }
    if let Some((empty, _)) = lists.iter().find(|(_, len)| *len == 0) {
        return Err(format!("{{{{{empty}}}}}: the list is empty"));
    }
    match lists.first() {
        Some((_, first)) if lists.iter().any(|(_, len)| len != first) => Err(unequal(&lists)),
        first => Ok(first.map(|(_, len)| *len)),
    }
}

/// The values of the list `inner` names; `None` when it names none.
fn list(inner: &str, names: &Variables) -> Result<Option<Vec<Value>>, String> {
    // A value of an earlier response is one value, whatever it holds.
    if variables::request_variable(inner).is_some() {
        return Ok(None);
    }
    match find(inner, names).transpose() {
        Ok(Some(Found::Each(values))) => Ok(Some(values)),
        Ok(_) => Ok(None),
        Err(why) => Err(format!("{{{{{inner}}}}}: {why}")),
    }
}

/// Why `lists`, each with its number of values, can't go out together.
fn unequal(lists: &[(&str, usize)]) -> String {
    let each: Vec<String> = lists
        .iter()
        .map(|(inner, len)| format!("{{{{{inner}}}}} has {}", counted(*len)))
        .collect();
    format!(
        "lists used together must be the same length: {}",
        each.join(", ")
    )
}

/// `values` in words: "1 value", "3 values".
fn counted(values: usize) -> String {
    match values {
        1 => "1 value".into(),
        n => format!("{n} values"),
    }
}

/// What the handlers of `request`'s send `at` can read of it: `lists` is what [`sends`]
/// gave, `names` what fills it, and `set` the request variables its scripts set.
pub fn sent(
    request: &ApiRequest,
    lists: Option<usize>,
    names: &Variables,
    set: Variables,
    at: usize,
) -> Sent {
    let value = |inner: &str| {
        let values = list(inner, names).ok().flatten();
        values.and_then(|values| values.get(at).cloned())
    };
    Sent {
        iteration: lists.map(|_| at),
        templates: variables::texts(request)
            .flat_map(variables::placeholders)
            .map(|inner| value(inner).unwrap_or(Value::Null))
            .collect(),
        variables: set,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn names(value: Value) -> Variables {
        value.as_object().unwrap().clone().into_iter().collect()
    }

    fn one(value: Value) -> Option<Result<Found, String>> {
        Some(Ok(Found::One(value)))
    }

    fn each(values: Value) -> Option<Result<Found, String>> {
        Some(Ok(Found::Each(values.as_array().unwrap().clone())))
    }

    fn request(url: &str, body: &str) -> ApiRequest {
        let text = format!("### a\nPOST {url}\nX-Trace: t\n\n{body}\n");
        crate::run::requests("a.http", &text)[0].1.clone().unwrap()
    }

    /// The forms ijhttp 2026.3 was seen to read, and what it made of each.
    #[test]
    fn a_path_or_a_dotted_name_reads_one_value_or_a_list() {
        let names = names(json!({
            "ids": [7, 8],
            "users": [{"name": "ada", "role": "admin"}, {"name": "bob"}],
            "u": {"tags": ["x", "y"], "in": {"x": 1}, "none": null},
            "plain": "text", "a.b": "dotted", "my-list": [1],
            "json": "[1, 2]",
        }));
        let cases = [
            ("ids", each(json!([7, 8]))),
            ("$.ids", each(json!([7, 8]))),
            ("$['ids']", each(json!([7, 8]))),
            ("$.ids[*]", each(json!([7, 8]))),
            ("$.ids..*", each(json!([7, 8]))),
            ("$.ids[1:]", each(json!([8]))),
            ("$.ids[1]", one(json!(8))),
            ("ids[1]", one(json!(8))),
            ("$.users..name", each(json!(["ada", "bob"]))),
            ("$.users..role", each(json!(["admin"]))),
            ("$.users[?(@.role=='admin')].name", each(json!(["ada"]))),
            ("$.users[0].name", one(json!("ada"))),
            ("$.u.tags", each(json!(["x", "y"]))),
            ("u.tags", each(json!(["x", "y"]))),
            ("u.in.x", one(json!(1))),
            ("u.none", one(Value::Null)),
            ("u.in", one(json!({"x": 1}))),
            ("plain", one(json!("text"))),
            ("$.plain", one(json!("text"))),
            ("a.b", one(json!("dotted"))),
            ("my-list", each(json!([1]))),
            ("json", one(json!("[1, 2]"))),
            ("host", None),
            ("host.name", None),
            ("$uuid", None),
            ("$random.integer(1,5)", None),
        ];
        for (inner, want) in cases {
            assert_eq!(find(inner, &names), want, "{inner}");
        }
    }

    #[test]
    fn the_root_is_the_variable_read() {
        let cases = [
            ("users[0].name", "users"),
            ("$.users..name", "users"),
            ("$.ids", "ids"),
            ("boss.n", "boss"),
            ("host", "host"),
            ("$..name", ""),
        ];
        for (inner, want) in cases {
            assert_eq!(root(inner), want, "{inner}");
        }
    }

    #[test]
    fn a_field_wins_over_a_name_with_a_dot_and_the_name_over_no_field() {
        let set = names(json!({"a": {"b": "field"}, "a.b": "dotted", "a.c": "other"}));
        assert_eq!(find("a.b", &set), one(json!("field")));
        assert_eq!(find("a.c", &set), one(json!("other")));
    }

    #[test]
    fn a_path_that_finds_nothing_or_is_broken_says_so() {
        let names = names(json!({"u": {"x": 1}}));
        for inner in ["$.nope", "$.u.y", "u.y", "$..nope", "u[0]"] {
            let why = find(inner, &names).unwrap().unwrap_err();
            assert_eq!(why, "matches nothing in the variables that are set");
        }
        let why = find("$.u[", &names).unwrap().unwrap_err();
        assert!(why.starts_with("JSONPath \"$.u[\": "), "{why}");
    }

    #[test]
    fn quoted_names_do_not_make_a_path_match_more_than_once() {
        for path in [
            "$",
            "$.a.b[0]",
            "$['a*b']",
            "$['a\\'*']",
            "$[\"a..b,c:d?\"].x",
        ] {
            assert!(is_singular(path), "{path}");
        }
        for path in [
            "$.*",
            "$..a",
            "$[1:]",
            "$[?@.a]",
            "$[0,1]",
            "$['a'].*",
            "$['a\\\\'].*",
        ] {
            assert!(!is_singular(path), "{path}");
        }
    }

    #[test]
    fn a_value_goes_out_as_ijhttp_writes_it() {
        let cases = [
            (json!("a \"b\""), "a \"b\""),
            (json!(null), "null"),
            (json!(1.5), "1.5"),
            (json!(true), "true"),
            (json!([1, "x"]), "[ 1, \"x\" ]"),
            (json!([]), "[ ]"),
            (json!({}), "{ }"),
            (json!({"k": 1}), "{\n  \"k\" : 1\n}"),
            (
                json!({"k": [{"n": "v"}], "o": {"p": []}}),
                "{\n  \"k\" : [ {\n    \"n\" : \"v\"\n  } ],\n  \"o\" : {\n    \"p\" : [ ]\n  }\n}",
            ),
        ];
        for (value, want) in cases {
            assert_eq!(text(&value), want);
        }
    }

    #[test]
    fn lists_that_cannot_be_paired_are_refused_by_name() {
        let names = names(json!({"a": [1, 2], "b": [1, 2, 3], "one": [1], "none": []}));
        let cases = [
            ("{{$.a}}", "{{$.a}}", Ok(Some(2))),
            ("{{host}}", "{{a}}", Ok(Some(2))),
            (
                "{{host}}",
                "{{login.response.body.$.a}} {{$uuid}}",
                Ok(None),
            ),
            ("{{$.one}}", "", Ok(Some(1))),
            (
                "{{$.a}}",
                "{{b}} {{$.a}} {{$.one}}",
                Err("lists used together must be the same length: \
                     {{$.a}} has 2 values, {{b}} has 3 values, {{$.one}} has 1 value"),
            ),
            ("{{a}}", "{{$.none}}", Err("{{$.none}}: the list is empty")),
            (
                "{{a}}",
                "{{$.x}}",
                Err("{{$.x}}: matches nothing in the variables that are set"),
            ),
        ];
        for (url, body, want) in cases {
            let got = sends(&request(url, body), &names);
            let got = got.as_ref().map(|count| *count).map_err(String::as_str);
            assert_eq!(got, want, "{url} {body}");
        }
    }

    #[test]
    fn handlers_see_which_send_it_was_and_what_each_template_took() {
        let names = names(json!({"u": [{"n": "ada"}, {"n": "bob"}], "k": [7, 8]}));
        let asked = request("{{host}}/{{$.u..n}}?o={{$.u[0].n}}", "{{k}} {{$.u..n}}");
        let set = Variables::from([("k".into(), json!([7, 8]))]);
        let got = sent(&asked, Some(2), &names, set.clone(), 1);
        assert_eq!(
            got,
            Sent {
                iteration: Some(1),
                templates: vec![
                    json!(null),
                    json!("bob"),
                    json!(null),
                    json!(8),
                    json!("bob")
                ],
                variables: set,
            }
        );
        let none = sent(&request("/", ""), None, &names, Variables::new(), 0);
        assert_eq!(none, Sent::default());
    }

    #[test]
    fn a_list_grown_short_has_no_value_for_a_later_send() {
        let list = Found::Each(vec![json!(1)]);
        assert_eq!(taken(list.clone(), 0), Ok(json!(1)));
        assert_eq!(
            taken(list, 1),
            Err("the list has 1 value, so none for send 2".into())
        );
        assert_eq!(taken(Found::One(json!(1)), 9), Ok(json!(1)));
    }

    #[test]
    fn a_turn_reads_from_one() {
        assert_eq!(Turn { at: 0, of: 3 }.to_string(), "1 of 3");
    }

    proptest! {
        /// Two lists go out together exactly when they are as long as each other and hold
        /// something, and then each send takes the next value of both.
        #[test]
        fn equal_lists_pair_by_position(
            a in prop::collection::vec(any::<i32>(), 0..6),
            b in prop::collection::vec("[a-z]{0,3}", 0..6),
        ) {
            let names = names(json!({"a": a, "b": b}));
            let got = sends(&request("{{$.a}}", "{{$.b[*]}}"), &names);
            prop_assert_eq!(got.is_ok(), a.len() == b.len() && !a.is_empty());
            if let Ok(count) = got {
                prop_assert_eq!(count, Some(a.len()));
                for at in 0..a.len() {
                    let take = |inner: &str| {
                        let found = find(inner, &names).unwrap().unwrap();
                        text(&taken(found, at).unwrap())
                    };
                    prop_assert_eq!(take("$.a"), a[at].to_string());
                    prop_assert_eq!(take("b"), b[at].clone());
                }
            }
        }
    }
}
