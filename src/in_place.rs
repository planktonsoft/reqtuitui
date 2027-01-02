//! In-place variables: `@name = value` lines in a `.http` file, as JetBrains HTTP Client
//! reads them.
//!
//! The rule: a line sets `name` for every request in its file, above or below it; of two
//! lines for one name, the later wins. Its value fills `{{name}}` after the request
//! variables a pre-request script sets, and before the globals and the environment; it may
//! itself use `{{other}}` names. A value that is one `{{other}}` and nothing else is that
//! variable, so it can be a list.

use serde_json::Value;

use crate::models::Environment;
use crate::value_lists::{self, Found, Variables};

/// A file's in-place variables: each name once, with the value of the last line that sets
/// it, in the order the names first appear.
pub type InPlace = Vec<(String, String)>;

/// The `name` and `value` an `@name = value` line sets; none for any other line. The name
/// is everything between `@` and `=`, trimmed, and must be one word; the value is the rest,
/// trimmed.
pub fn line(line: &str) -> Option<(String, String)> {
    let (name, value) = line.trim().strip_prefix('@')?.split_once('=')?;
    let name = name.trim();
    let one_word = !name.is_empty() && !name.contains(char::is_whitespace);
    one_word.then(|| (name.to_string(), value.trim().to_string()))
}

/// `in_force` with the variables `lines` set, the later of two lines for a name winning.
pub fn set<'a>(mut in_force: InPlace, lines: impl IntoIterator<Item = &'a str>) -> InPlace {
    for (name, value) in lines.into_iter().filter_map(line) {
        match in_force.iter_mut().find(|(known, _)| *known == name) {
            Some(slot) => slot.1 = value,
            None => in_force.push((name, value)),
        }
    }
    in_force
}

/// The names that fill a request's `{{name}}`s ahead of the environment, as JetBrains
/// orders them: its `request` variables (set by its pre-request scripts), then its file's
/// `in_place` variables, then the `globals`, then the lists and objects of `env` (its plain
/// values are filled in last, by the engine). Each in-place value is filled first from the
/// in-place variables before it, then the globals and lists, so `@base = {{host}}/api` takes `host`
/// from either; a name neither sets stays for the environment.
pub fn names(
    globals: &Variables,
    in_place: &InPlace,
    request: &Variables,
    env: Option<&Environment>,
) -> Variables {
    let mut names: Variables = env
        .iter()
        .flat_map(|env| &env.structured)
        .map(|(name, held)| (name.clone(), held.value.clone()))
        .collect();
    names.extend(globals.clone());
    for (name, value) in in_place {
        names.insert(name.clone(), fill(value, &names));
    }
    names.extend(request.clone());
    names
}

/// `text` with each `{{name}}` in `names` filled in; a list only where it is all of `text`,
/// as there is no one text for it.
fn fill(text: &str, names: &Variables) -> Value {
    let found = |inner: &str| value_lists::find(inner.trim(), names).and_then(Result::ok);
    match sole(text).and_then(found) {
        Some(Found::One(value)) => return value,
        Some(Found::Each(values)) => return Value::Array(values),
        None => {}
    }
    let filled = crate::variables::placeholder().replace_all(text, |caps: &regex::Captures| {
        match found(&caps[1]) {
            Some(Found::One(value)) => value_lists::text(&value),
            _ => caps[0].to_string(),
        }
    });
    Value::String(filled.into_owned())
}

/// The name in `text` when it is one `{{name}}` and nothing else.
fn sole(text: &str) -> Option<&str> {
    let inner = text.strip_prefix("{{")?.strip_suffix("}}")?;
    (!inner.contains("}}")).then_some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn pairs(items: &[(&str, &str)]) -> InPlace {
        items
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    fn map(items: &[(&str, &str)]) -> Variables {
        pairs(items)
            .into_iter()
            .map(|(n, v)| (n, v.into()))
            .collect()
    }

    #[test]
    fn an_at_line_with_one_word_before_its_equals_sets_a_variable() {
        let cases = [
            ("@host = http://h", Some(("host", "http://h"))),
            ("  @n=3  ", Some(("n", "3"))),
            ("@token = a=b", Some(("token", "a=b"))),
            ("@empty =", Some(("empty", ""))),
            ("@two words = x", None),
            ("@ = x", None),
            ("@name", None),
            ("# @name = login", None),
            ("host = x", None),
        ];
        for (text, want) in cases {
            let want = want.map(|(n, v): (&str, &str)| (n.to_string(), v.to_string()));
            assert_eq!(line(text), want, "{text:?}");
        }
    }

    #[test]
    fn a_later_line_replaces_a_name_in_its_place() {
        let first = set(vec![], ["@a = 1", "// note", "@b = 2"]);
        assert_eq!(first, pairs(&[("a", "1"), ("b", "2")]));
        assert_eq!(
            set(first, ["@a = 3", "@c = 4"]),
            pairs(&[("a", "3"), ("b", "2"), ("c", "4")])
        );
    }

    #[test]
    fn request_variables_win_then_in_place_then_globals_and_values_use_other_names() {
        let in_place = pairs(&[
            ("host", "file-host"),
            ("base", "{{host}}/api"),
            ("token", "{{ secret }}"),
            ("id", "{{$uuid}}"),
            ("user", "file-user"),
            ("sig", "file-sig"),
        ]);
        let globals = map(&[
            ("user", "global-user"),
            ("host", "global-host"),
            ("secret", "s"),
        ]);
        let request = map(&[("sig", "script-sig")]);
        assert_eq!(
            names(&globals, &in_place, &request, None),
            map(&[
                ("host", "file-host"),
                ("base", "file-host/api"),
                ("token", "s"),
                ("id", "{{$uuid}}"),
                ("user", "file-user"),
                ("secret", "s"),
                ("sig", "script-sig"),
            ])
        );
    }

    #[test]
    fn a_value_takes_an_earlier_in_place_name_over_a_global_and_no_later_one() {
        let in_place = pairs(&[
            ("base", "{{host}}/{{later}}"),
            ("host", "file"),
            ("later", "x"),
            ("again", "{{host}}"),
        ]);
        let globals = map(&[("host", "global")]);
        let names = names(&globals, &in_place, &Variables::new(), None);
        assert_eq!(names["base"], "global/{{later}}");
        assert_eq!(names["again"], "file");
    }

    #[test]
    fn unclosed_braces_are_left_as_written() {
        assert_eq!(fill("a {{b}} {{c", &map(&[("b", "B")])), "a B {{c");
        assert_eq!(fill("{{ a }}{{b}}", &map(&[("a", "A"), ("b", "B")])), "AB");
    }

    #[test]
    fn a_value_that_is_one_name_can_be_a_list_and_any_other_is_text() {
        let list = serde_json::json!([{"n": "ada"}, {"n": "bob"}]);
        let globals = Variables::from([
            ("users".into(), list.clone()),
            ("u".into(), serde_json::json!({"n": 7})),
        ]);
        let in_place = pairs(&[
            ("all", "{{users}}"),
            ("who", "{{$.users..n}}"),
            ("one", "{{users[1].n}}"),
            ("text", "id-{{u.n}}"),
            ("mixed", "x{{users}}"),
            ("two", "{{u.n}}{{u.n}}"),
        ]);
        let names = names(&globals, &in_place, &Variables::new(), None);
        assert_eq!(names["all"], list);
        assert_eq!(names["who"], serde_json::json!(["ada", "bob"]));
        assert_eq!(names["one"], "bob");
        assert_eq!(names["text"], "id-7");
        assert_eq!(names["mixed"], "x{{users}}", "no one text for a list");
        assert_eq!(names["two"], "77");
    }

    #[test]
    fn an_environments_lists_give_way_to_every_other_name() {
        let text = r#"{"dev": {"a": [1], "b": [2], "host": "h"}}"#;
        let files = crate::env_file::parse(Some(text), None).unwrap();
        let env = &files.environments()[0];
        let none = Variables::new();
        let got = names(&map(&[("b", "global")]), &vec![], &none, Some(env));
        let want = [
            ("a".to_string(), serde_json::json!([1])),
            ("b".into(), "global".into()),
        ];
        assert_eq!(got, want.into());
    }

    proptest! {
        /// Request variables always keep their value, every name set anywhere is there,
        /// and a global keeps its value unless the file sets its name.
        #[test]
        fn request_variables_win_and_globals_fill_what_the_file_leaves(
            globals in proptest::collection::btree_map("[a-d]", "[a-z]{0,4}", 0..3),
            request in proptest::collection::btree_map("[a-d]", "[a-z]{0,4}", 0..3),
            lines in proptest::collection::vec(("[a-d]", "[a-z{}]{0,6}"), 0..4),
        ) {
            let lines: Vec<String> = lines.iter().map(|(n, v)| format!("@{n} = {v}")).collect();
            let in_place = set(vec![], lines.iter().map(String::as_str));
            let held = |set: std::collections::BTreeMap<String, String>| -> Variables {
                set.into_iter().map(|(n, v)| (n, v.into())).collect()
            };
            let (globals, request) = (held(globals), held(request));
            let layered = names(&globals, &in_place, &request, None);
            for (name, value) in &request {
                prop_assert_eq!(&layered[name], value);
            }
            for (name, value) in &globals {
                let set_in_file = in_place.iter().any(|(n, _)| n == name);
                prop_assert!(set_in_file || request.contains_key(name) || &layered[name] == value);
            }
            for (name, _) in &in_place {
                prop_assert!(layered.contains_key(name));
            }
        }

        /// Setting lines one at a time is setting them all at once.
        #[test]
        fn setting_in_parts_is_setting_in_one_go(
            lines in proptest::collection::vec("@[a-c] = [a-z]{0,3}", 0..6),
            cut in 0usize..6,
        ) {
            let cut = cut.min(lines.len());
            let whole = set(vec![], lines.iter().map(String::as_str));
            let parts = set(set(vec![], lines[..cut].iter().map(String::as_str)), lines[cut..].iter().map(String::as_str));
            prop_assert_eq!(whole, parts);
        }
    }
}
