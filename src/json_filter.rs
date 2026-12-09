//! JSONPath filtering of a response body: the pure core of the response pane's filter.
//!
//! The rule: a filter is a JSONPath query (RFC 9535) that parsed; applied to a JSON body it
//! gives every match, in document order, as one JSON array. A body that is not JSON has no
//! matches to give.

use std::fmt;

use serde_json::Value;
use serde_json_path::{JsonPath, ParseError};

/// A JSONPath query the user typed, known to be valid: only [`Filter::parse`] builds one.
#[derive(Debug)]
pub struct Filter {
    text: String,
    path: JsonPath,
}

/// A query that is not valid JSONPath: names the query and keeps the parser's error, which
/// says where it broke.
#[derive(Debug)]
pub struct FilterError {
    query: String,
    source: ParseError,
}

impl fmt::Display for FilterError {
    /// A query missing the `$` root gets the fix, as "at position 0" names no cause; any other
    /// gets the parser's own words.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match with_root(&self.query) {
            Some(suggested) => write!(
                f,
                "JSONPath {:?} starts with $, the whole response: try {suggested}",
                self.query
            ),
            None => write!(f, "JSONPath {:?}: {}", self.query, self.source),
        }
    }
}

/// `query` with the `$` root it lacks, read the way jq and JavaScript paths are written:
/// `.a` and `[0]` hang off the root as they are, a bare `a` is a member of it. `None` when
/// `query` already starts at the root, or is empty and has no path to fix.
fn with_root(query: &str) -> Option<String> {
    match query.chars().next() {
        None | Some('$') => None,
        Some('.' | '[') => Some(format!("${query}")),
        _ => Some(format!("$.{query}")),
    }
}

impl std::error::Error for FilterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl Filter {
    /// `text` as a filter, or the parser's error.
    pub fn parse(text: &str) -> Result<Self, FilterError> {
        let path = JsonPath::parse(text).map_err(|source| FilterError {
            query: text.to_string(),
            source,
        })?;
        Ok(Self {
            text: text.to_string(),
            path,
        })
    }

    /// The query as typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Every match in `body`, in document order, as one JSON array; `None` if the body is
    /// not JSON.
    pub fn apply(&self, body: &str) -> Option<Value> {
        let value: Value = serde_json::from_str(body).ok()?;
        let matches = self.path.query(&value).all();
        Some(Value::Array(matches.into_iter().cloned().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn matches(query: &str, body: &str) -> Option<Value> {
        Filter::parse(query).unwrap().apply(body)
    }

    /// Any JSON value, nested a few levels.
    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::from),
            "[a-z ]{0,6}".prop_map(Value::String),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map("[a-z]{1,3}", inner, 0..4)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        /// `$` matches the whole document, once.
        #[test]
        fn the_root_query_matches_the_whole_document(value in json_value()) {
            prop_assert_eq!(matches("$", &value.to_string()), Some(json!([value])));
        }

        /// `$.*` and `$[*]` match a container's members in order, and nothing in a scalar.
        #[test]
        fn a_wildcard_matches_every_member_in_order(value in json_value()) {
            let members: Vec<Value> = match &value {
                Value::Object(map) => map.values().cloned().collect(),
                Value::Array(items) => items.clone(),
                _ => vec![],
            };
            let body = value.to_string();
            prop_assert_eq!(matches("$.*", &body), Some(Value::Array(members.clone())));
            prop_assert_eq!(matches("$[*]", &body), Some(Value::Array(members)));
        }
    }

    #[test]
    fn matches_come_as_one_array_in_document_order() {
        let body = r#"{"items":[{"name":"Ann","age":3},{"name":"Bo"},{"age":5}]}"#;
        assert_eq!(matches("$.items[*].name", body), Some(json!(["Ann", "Bo"])));
        assert_eq!(matches("$..age", body), Some(json!([3, 5])));
        assert_eq!(
            matches("$.items[?@.age > 4]", body),
            Some(json!([{"age": 5}]))
        );
    }

    #[test]
    fn no_match_is_an_empty_array() {
        assert_eq!(matches("$.missing", r#"{"a":1}"#), Some(json!([])));
    }

    #[test]
    fn a_body_that_is_not_json_has_no_matches() {
        assert_eq!(matches("$", "<html>"), None);
    }

    #[test]
    fn an_invalid_query_names_itself_and_where_it_broke() {
        let err = Filter::parse("$.items[").unwrap_err();
        let message = err.to_string();
        assert!(
            message.starts_with(r#"JSONPath "$.items[": at position "#),
            "{message}"
        );
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn a_query_without_the_root_says_to_start_with_it() {
        for (query, try_this) in [
            (".data", "$.data"),
            ("[0].name", "$[0].name"),
            ("data", "$.data"),
            ("data[0].name", "$.data[0].name"),
        ] {
            let err = Filter::parse(query).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("JSONPath {query:?} starts with $, the whole response: try {try_this}")
            );
            assert!(std::error::Error::source(&err).is_some(), "keeps the cause");
        }
    }

    #[test]
    fn an_empty_query_gets_no_suggestion() {
        // "$." would not parse either; the empty line is the parser's to explain.
        assert_eq!(with_root(""), None);
        let message = Filter::parse("").unwrap_err().to_string();
        assert!(
            message.starts_with(r#"JSONPath "": at position "#),
            "{message}"
        );
    }

    proptest! {
        #[test]
        fn the_root_is_suggested_only_where_it_is_missing(query in "\\PC{0,12}") {
            match with_root(&query) {
                Some(suggested) => {
                    prop_assert!(!query.starts_with('$'));
                    prop_assert!(suggested.starts_with('$'));
                    prop_assert!(suggested.ends_with(query.trim_start_matches('.')));
                }
                None => prop_assert!(query.is_empty() || query.starts_with('$')),
            }
        }
    }

    #[test]
    fn a_filter_keeps_its_text() {
        assert_eq!(Filter::parse("$.a").unwrap().text(), "$.a");
    }
}
