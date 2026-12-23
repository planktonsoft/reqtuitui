//! In-place variables: `@name = value` lines in a `.http` file, as JetBrains HTTP Client
//! reads them.
//!
//! The rule: a line sets `name` for the requests below it in its file, until a later line
//! sets it again. Its value fills `{{name}}` after the request variables a pre-request
//! script sets and the globals, and before the environment; it may itself use `{{other}}`
//! names, filled as the request's own text is.

use std::collections::BTreeMap;

/// The in-place variables in force for one request: each name once, with the value of the
/// last line above the request that sets it, in the order the names first appear.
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

/// The names that fill a request's `{{name}}`s ahead of the environment: `names` (the
/// globals and the request variables its scripts set) over its `in_place` variables. Each
/// in-place value is filled first from `names` and the in-place variables above it, so
/// `@base = {{host}}/api` takes `host` from either; a name neither sets stays for the
/// environment.
pub fn under(names: &BTreeMap<String, String>, in_place: &InPlace) -> BTreeMap<String, String> {
    let mut filled: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in in_place {
        let known = |inner: &str| names.get(inner).or_else(|| filled.get(inner)).cloned();
        let value = fill(value, known);
        filled.insert(name.clone(), value);
    }
    filled.extend(names.clone());
    filled
}

/// `text` with each `{{name}}` that `known` gives a value for filled in.
fn fill(text: &str, known: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open..].find("}}") else {
            break;
        };
        let whole = &rest[open..open + close + 2];
        out.push_str(&rest[..open]);
        let value = known(whole[2..whole.len() - 2].trim());
        out.push_str(value.as_deref().unwrap_or(whole));
        rest = &rest[open + close + 2..];
    }
    out.push_str(rest);
    out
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

    fn map(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs(items).into_iter().collect()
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
    fn globals_and_script_variables_win_and_values_use_other_names() {
        let in_place = pairs(&[
            ("host", "file-host"),
            ("base", "{{host}}/api"),
            ("token", "{{ secret }}"),
            ("id", "{{$uuid}}"),
            ("user", "file-user"),
        ]);
        let names = map(&[("user", "global-user"), ("secret", "s")]);
        assert_eq!(
            under(&names, &in_place),
            map(&[
                ("host", "file-host"),
                ("base", "file-host/api"),
                ("token", "s"),
                ("id", "{{$uuid}}"),
                ("user", "global-user"),
                ("secret", "s"),
            ])
        );
    }

    #[test]
    fn a_value_takes_a_global_over_an_in_place_name_and_only_names_set_above_it() {
        let in_place = pairs(&[
            ("base", "{{host}}/{{later}}"),
            ("host", "file"),
            ("later", "x"),
        ]);
        let names = map(&[("host", "global")]);
        assert_eq!(under(&names, &in_place)["base"], "global/{{later}}");
    }

    #[test]
    fn unclosed_braces_are_left_as_written() {
        assert_eq!(fill("a {{b}} {{c", |_| Some("B".into())), "a B {{c");
        assert_eq!(fill("{{}}", |n| Some(format!("[{n}]"))), "[]");
    }

    proptest! {
        /// Whatever the names, every one set ahead of the environment keeps its value.
        #[test]
        fn names_always_win_over_in_place_variables(
            names in proptest::collection::btree_map("[a-c]", "[a-z]{0,4}", 0..3),
            in_place in proptest::collection::vec(("[a-c]", "[a-z{}]{0,6}"), 0..4),
        ) {
            let in_place = set(vec![], in_place.iter().map(|(n, v)| format!("@{n} = {v}")).collect::<Vec<_>>().iter().map(String::as_str));
            let layered = under(&names, &in_place);
            for (name, value) in &names {
                prop_assert_eq!(&layered[name], value);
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
