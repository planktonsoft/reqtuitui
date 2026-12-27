//! GraphQL requests, as JetBrains HTTP Client writes them: a `GRAPHQL` request whose body
//! is the query, optionally followed by a JSON object of variables. It goes out as a JSON
//! `POST` of `{"query": ..., "variables": ...}`.

use serde_json::{Map, Value, json};

use crate::models::{ApiRequest, BodyType, HttpMethod, RequestBody};

/// A GraphQL request's variables: a JSON object.
pub type Variables = Map<String, Value>;

/// A request body that can't be sent as GraphQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphqlError {
    /// The body has no query.
    NoQuery,
    /// The block after the query reads as a JSON object of variables but isn't one; the
    /// parser's message.
    InvalidVariables(String),
}

impl std::fmt::Display for GraphqlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GraphqlError::NoQuery => write!(f, "GraphQL request has no query"),
            GraphqlError::InvalidVariables(why) => {
                write!(f, "GraphQL variables are not a JSON object: {why}")
            }
        }
    }
}

impl std::error::Error for GraphqlError {}

/// `text` cut into its query and its variables. The variables are the JSON object that
/// ends the body after a blank line and a query: from the first block that opens like
/// one, `{` then `"` or `}`, which no GraphQL selection set does (its first word is a
/// field name), so the shorthand query `{ users { id } }` is never taken for variables.
/// A block that opens like an object must be one.
pub fn split(text: &str) -> Result<(&str, Option<Variables>), GraphqlError> {
    let text = text.trim_end();
    let start = blank_line_starts(text)
        .filter(|&start| !text[..start].trim().is_empty())
        .find(|&start| opens_like_an_object(&text[start..]));
    let Some(start) = start else {
        return Ok((text, None));
    };
    let variables = serde_json::from_str(&text[start..])
        .map_err(|e| GraphqlError::InvalidVariables(e.to_string()))?;
    Ok((text[..start].trim_end(), Some(variables)))
}

/// Whether `block` starts as a JSON object does: `{`, then a key or the closing `}`.
fn opens_like_an_object(block: &str) -> bool {
    block
        .trim_start()
        .strip_prefix('{')
        .is_some_and(|rest| rest.trim_start().starts_with(['"', '}']))
}

/// Where each block after a blank line starts in `text`, in order.
fn blank_line_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.match_indices('\n').filter_map(move |(i, _)| {
        let rest = &text[i + 1..];
        let line_end = rest.find('\n')?;
        rest[..line_end]
            .trim()
            .is_empty()
            .then(|| i + 1 + line_end + 1)
    })
}

/// The JSON body that sends `text`, a GraphQL request's body as written (and filled):
/// `{"query": ..., "variables": ...}`, without `variables` when it gives none.
pub fn body(text: &str) -> Result<String, GraphqlError> {
    let (query, variables) = split(text)?;
    if query.trim().is_empty() {
        return Err(GraphqlError::NoQuery);
    }
    let mut sent = json!({ "query": query });
    if let Some(variables) = variables {
        sent["variables"] = Value::Object(variables);
    }
    Ok(sent.to_string())
}

/// `request` as it goes on the wire: a GraphQL request becomes the `POST` of its
/// [`body`] as JSON, for a command that sends it; any other request stays as it is.
/// `request`'s body is taken as filled: filling it after would break the JSON.
pub fn sent(request: ApiRequest) -> Result<ApiRequest, GraphqlError> {
    if request.method != HttpMethod::GRAPHQL {
        return Ok(request);
    }
    let json = body(request.body.content.as_deref().unwrap_or_default())?;
    Ok(ApiRequest {
        method: HttpMethod::POST,
        body: RequestBody {
            body_type: BodyType::RawJson,
            content: Some(json),
        },
        ..request
    })
}

/// The messages of the `errors` array in a GraphQL response `body`; none when it has no
/// such array or isn't JSON.
pub fn errors(body: &str) -> Vec<String> {
    let Ok(Value::Object(response)) = serde_json::from_str(body) else {
        return vec![];
    };
    let Some(Value::Array(errors)) = response.get("errors") else {
        return vec![];
    };
    errors.iter().map(message).collect()
}

/// One error's `message`, or the error itself as JSON when it has none.
fn message(error: &Value) -> String {
    match error.get("message") {
        Some(Value::String(message)) => message.clone(),
        _ => error.to_string(),
    }
}

/// The note a GraphQL response with `errors` gets: the first message, and how many more.
pub fn note(errors: &[String]) -> Option<String> {
    let (first, rest) = errors.split_first()?;
    Some(match rest.len() {
        0 => format!("GraphQL errors: {first}"),
        more => format!("GraphQL errors: {first} (and {more} more)"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn vars(json: &str) -> Option<Map<String, Value>> {
        Some(serde_json::from_str(json).unwrap())
    }

    #[test]
    fn the_json_object_after_the_query_is_the_variables() {
        let text = "query ($n: Int) {\n  users(first: $n) { id }\n}\n\n{\"n\": 3}\n";
        assert_eq!(
            split(text).unwrap(),
            (
                "query ($n: Int) {\n  users(first: $n) { id }\n}",
                vars("{\"n\": 3}")
            )
        );
        assert_eq!(
            body(text).unwrap(),
            r#"{"query":"query ($n: Int) {\n  users(first: $n) { id }\n}","variables":{"n":3}}"#
        );
    }

    #[test]
    fn blank_lines_inside_the_query_or_the_variables_keep_them_whole() {
        let text = "query {\n  a\n\n  b\n}\n\n{\n  \"x\": 1,\n\n  \"y\": 2\n}";
        assert_eq!(
            split(text).unwrap(),
            ("query {\n  a\n\n  b\n}", vars(r#"{"x": 1, "y": 2}"#))
        );
        assert_eq!(split("{ a }\n\n{}").unwrap(), ("{ a }", vars("{}")));
    }

    #[test]
    fn a_query_alone_has_no_variables_whatever_its_shape() {
        for text in [
            "{ users { id } }",
            "{}",
            "{\"n\": 1}",
            "\n\n{\"n\": 1}",
            "query {\n  a\n\n  b\n}",
            "{ a }\n\n{ b }",
            "{ a }\n\n{\n  b\n}",
            "query { a }\n\n[1, 2]",
            // An object with no blank line before it is part of the query.
            "query { a }\n {\"n\": 1}",
        ] {
            assert_eq!(split(text).unwrap(), (text.trim_end(), None), "{text:?}");
        }
        assert_eq!(body("{ a }").unwrap(), r#"{"query":"{ a }"}"#);
    }

    #[test]
    fn variables_that_open_like_an_object_but_are_not_one_are_refused() {
        for text in [
            "query { a }\n\n{\"n\": oops}",
            "query { a }\n\n{ \"n\": 1",
            "query { a }\n\n{\"n\": 1} trailing",
            "query { a }\n\n{\"n\": 1}\n\n{\"m\": 2}",
        ] {
            let err = body(text).unwrap_err();
            assert!(
                matches!(err, GraphqlError::InvalidVariables(_)),
                "{text:?}: {err:?}"
            );
        }
        assert_eq!(
            body("query { a }\n\n{}x").unwrap_err().to_string(),
            "GraphQL variables are not a JSON object: trailing characters at line 1 column 3"
        );
    }

    #[test]
    fn blank_lines_with_spaces_count_and_crlf_bodies_split_the_same() {
        assert_eq!(
            split("query { a }\n  \t\n{\"x\": true}").unwrap(),
            ("query { a }", vars(r#"{"x": true}"#))
        );
        assert_eq!(
            split("query { a }\r\n\r\n{\"x\": true}\r\n").unwrap(),
            ("query { a }", vars(r#"{"x": true}"#))
        );
    }

    #[test]
    fn a_graphql_request_is_sent_as_a_json_post_and_others_as_they_are() {
        let request = |method, content: Option<&str>| ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "1".into(),
            name: "users".into(),
            url: "http://h/g".into(),
            method,
            headers: Default::default(),
            body: RequestBody {
                body_type: BodyType::RawText,
                content: content.map(str::to_string),
            },
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        };
        let sent_as = |r: ApiRequest| {
            let r = sent(r).unwrap();
            (r.name, r.url, r.method, r.body.body_type, r.body.content)
        };
        let json = r#"{"query":"{ a }","variables":{"n":1}}"#;
        assert_eq!(
            sent_as(request(HttpMethod::GRAPHQL, Some("{ a }\n\n{\"n\": 1}"))),
            (
                "users".into(),
                "http://h/g".into(),
                HttpMethod::POST,
                BodyType::RawJson,
                Some(json.into())
            )
        );
        assert_eq!(
            sent_as(request(HttpMethod::POST, Some("{ a }"))),
            (
                "users".into(),
                "http://h/g".into(),
                HttpMethod::POST,
                BodyType::RawText,
                Some("{ a }".into())
            )
        );
        assert_eq!(
            sent(request(HttpMethod::GRAPHQL, None)).unwrap_err(),
            GraphqlError::NoQuery
        );
    }

    #[test]
    fn a_body_without_a_query_is_refused() {
        for text in ["", "  \n "] {
            assert_eq!(body(text), Err(GraphqlError::NoQuery), "{text:?}");
        }
        assert_eq!(
            GraphqlError::NoQuery.to_string(),
            "GraphQL request has no query"
        );
    }

    #[test]
    fn errors_are_read_by_message_and_noted_by_the_first() {
        let body = r#"{"data": null, "errors": [{"message": "no user"}, {"path": ["a"]}, {"message": 7}]}"#;
        let errors = errors(body);
        assert_eq!(errors, ["no user", r#"{"path":["a"]}"#, r#"{"message":7}"#]);
        assert_eq!(
            note(&errors).unwrap(),
            "GraphQL errors: no user (and 2 more)"
        );
        assert_eq!(note(&errors[..1]).unwrap(), "GraphQL errors: no user");
        assert_eq!(note(&[]), None);
        for body in [r#"{"data": {}}"#, "not json", "[1]", r#"{"errors": "x"}"#] {
            assert!(super::errors(body).is_empty(), "{body}");
        }
    }

    proptest! {
        /// Whatever object follows a query after a blank line comes back as the variables,
        /// and the query comes back as written.
        #[test]
        fn a_query_and_its_variables_come_back_apart(
            query in "query [a-z]{1,8} \\{( [a-z]{1,8})+ \\}",
            vars in proptest::collection::btree_map("[a-z]{1,6}", any::<i64>(), 0..4),
            pretty in any::<bool>(),
        ) {
            let vars: Map<String, Value> = vars.into_iter().map(|(k, v)| (k, json!(v))).collect();
            let object = Value::Object(vars.clone());
            let written = match pretty {
                true => serde_json::to_string_pretty(&object).unwrap(),
                false => object.to_string(),
            };
            let text = format!("{query}\n\n{written}\n");
            prop_assert_eq!(split(&text).unwrap(), (query.as_str(), Some(vars.clone())));
            let sent: Value = serde_json::from_str(&body(&text).unwrap()).unwrap();
            prop_assert_eq!(sent, json!({"query": query, "variables": vars}));
        }

        /// A body is never cut so that text goes missing: the query is the start of the
        /// body, and is all of it when there are no variables.
        #[test]
        fn splitting_keeps_every_part_of_the_body(text in "[a-z{}\" :\n\t0-9]{0,60}") {
            if let Ok((query, vars)) = split(&text) {
                prop_assert!(text.starts_with(query));
                if vars.is_none() {
                    prop_assert_eq!(query, text.trim_end());
                }
            }
        }

        /// A query whose blocks never open like an object is always all query.
        #[test]
        fn a_query_without_object_blocks_has_no_variables(
            blocks in proptest::collection::vec("\\{ [a-z]{1,6}( [a-z]{1,6})* \\}", 1..4),
        ) {
            let text = blocks.join("\n\n");
            prop_assert_eq!(split(&text).unwrap(), (text.as_str(), None));
        }
    }
}
