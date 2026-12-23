//! In-place variables: `@name = value` lines in a `.http` file, as JetBrains HTTP Client
//! reads them.
//!
//! The rule: a line sets `name` for every request in its file, above or below it; of two
//! lines for one name, the later wins. Its value fills `{{name}}` after the request
//! variables a pre-request script sets, and before the globals and the environment; it may
//! itself use `{{other}}` names.

use std::collections::BTreeMap;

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
/// `in_place` variables, then the `globals`. Each in-place value is filled first from the
/// in-place variables before it, then the globals, so `@base = {{host}}/api` takes `host`
/// from either; a name neither sets stays for the environment.
pub fn names(
    globals: &BTreeMap<String, String>,
    in_place: &InPlace,
    request: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut names = globals.clone();
    let mut filled: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in in_place {
        let known = |inner: &str| filled.get(inner).or_else(|| globals.get(inner)).cloned();
        let value = fill(value, known);
        filled.insert(name.clone(), value);
    }
    names.extend(filled);
    names.extend(request.clone());
    names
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
            names(&globals, &in_place, &request),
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
        let names = names(&globals, &in_place, &BTreeMap::new());
        assert_eq!(names["base"], "global/{{later}}");
        assert_eq!(names["again"], "file");
    }

    #[test]
    fn unclosed_braces_are_left_as_written() {
        assert_eq!(fill("a {{b}} {{c", |_| Some("B".into())), "a B {{c");
        assert_eq!(fill("{{}}", |n| Some(format!("[{n}]"))), "[]");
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
            let layered = names(&globals, &in_place, &request);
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
