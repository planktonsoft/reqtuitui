//! What changed between two responses of one request.
//!
//! The rule: the older response and the newer are compared by the request sent, the status,
//! the body, and the headers by name. Two JSON bodies are compared by field, so neither the
//! order of an object's keys nor the layout counts, and the items of a list are lined up by
//! the ones that stayed equal; any other two bodies are compared by line. A field the user
//! hid counts nowhere, not even in whether two items are equal: an ID or a time that is new
//! in every response would otherwise hide which items stayed.
//!
//! How long a response took is not compared: it differs every time.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::history::{self, HistoryEntry};
use crate::line_up::{Difference, differences};
use crate::models::ApiResponse;

/// The fields hidden from a request's comparisons, as [`Change::field`] names them.
pub type Hidden = BTreeSet<String>;

/// One thing that differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Where: `status`, `header etag`, `$.items[0].id` or `line 3`. A place in a list or a
    /// text counts in the newer response, or in the older for what was removed.
    pub place: String,
    /// What hiding it hides: the place in every item of its lists (`$.items[*].id`). A line
    /// of text is no field: the next response has other lines.
    pub field: Option<String>,
    /// What was there; `None` for something added.
    pub old: Option<String>,
    /// What is there now; `None` for something removed.
    pub new: Option<String>,
}

/// Two responses side by side, as the comparison popup shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    older: HistoryEntry,
    newer: HistoryEntry,
    pub changes: Vec<Change>,
    /// The change with the cursor.
    pub selected: usize,
}

impl Comparison {
    /// `older` beside `newer`, without the `hidden` fields.
    pub fn new(older: HistoryEntry, newer: HistoryEntry, hidden: &Hidden) -> Self {
        let changes = changes(&older, &newer, hidden);
        Self {
            older,
            newer,
            changes,
            selected: 0,
        }
    }

    /// Compares again without the `hidden` fields, the cursor staying on its row while
    /// there is one.
    pub fn hide(&mut self, hidden: &Hidden) {
        self.changes = changes(&self.older, &self.newer, hidden);
        self.move_by(0);
    }

    /// Moves the cursor by `rows`, staying on the changes there are.
    pub fn move_by(&mut self, rows: isize) {
        let last = self.changes.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(rows).min(last);
    }

    /// The popup's title for the request `name`, with `hidden` fields left out. What is not
    /// shown comes first: a narrow terminal cuts the end.
    pub fn title(&self, name: &str, hidden: usize) -> String {
        let count = counted(self.changes.len(), "change");
        let left_out = match hidden {
            0 => String::new(),
            n => format!(", {} hidden", counted(n, "field")),
        };
        let cut = match self.older.body_cut || self.newer.body_cut {
            true => ", bodies cut at 1 MiB",
            false => "",
        };
        let when = |entry: &HistoryEntry| history::utc(entry.received_at);
        format!(
            "{count}{left_out}{cut} · '{name}' from {} to {}",
            when(&self.older),
            when(&self.newer)
        )
    }
}

fn counted(n: usize, what: &str) -> String {
    match n {
        0 => format!("no {what}s"),
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    }
}

/// The places in a history of `count` responses, newest first, that comparing the one at
/// `selected` takes, as (older, newer): it and the newest, or, for the newest itself, the
/// one before it. `None` when there is no other.
pub fn pair(selected: usize, count: usize) -> Option<(usize, usize)> {
    let older = selected.max(1);
    (older < count).then_some((older, 0))
}

/// What changed from `older` to `newer`, without the `hidden` fields.
fn changes(older: &HistoryEntry, newer: &HistoryEntry, hidden: &Hidden) -> Vec<Change> {
    let request = |entry: &HistoryEntry| format!("{:?} {}", entry.method, entry.response.url);
    let status = |entry: &HistoryEntry| entry.response.status_code.to_string();
    let (old, new) = (&older.response, &newer.response);
    let request = changed("request".into(), Some(request(older)), Some(request(newer)));
    let status = changed("status".into(), Some(status(older)), Some(status(newer)));
    let mut found: Vec<Change> = request.into_iter().chain(status).collect();
    found.extend(body(&old.body, &new.body, hidden));
    found.extend(headers(old, new));
    found.retain(|change| !(change.field.as_ref()).is_some_and(|field| hidden.contains(field)));
    found
}

/// The change at `place`, a field of its own; `None` when `old` and `new` are the same.
fn changed(place: String, old: Option<String>, new: Option<String>) -> Option<Change> {
    (old != new).then(|| Change {
        field: Some(place.clone()),
        place,
        old,
        new,
    })
}

/// The headers that changed, by name. One sent more than once (`Set-Cookie`) is compared as
/// all its values, in the order received.
fn headers(old: &ApiResponse, new: &ApiResponse) -> Vec<Change> {
    let by_name = |response: &ApiResponse| {
        let mut named: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, value) in &response.headers {
            let values = named.entry(name.to_ascii_lowercase()).or_default();
            values.push(value.clone());
        }
        named
    };
    let (old, new) = (by_name(old), by_name(new));
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let values = |named: &BTreeMap<String, Vec<String>>, name| {
        named
            .get(name)
            .map(|values: &Vec<String>| values.join(", "))
    };
    (names.into_iter())
        .filter_map(|name| {
            changed(
                format!("header {name}"),
                values(&old, name),
                values(&new, name),
            )
        })
        .collect()
}

/// What changed in the body: by field when both are JSON, else by line.
fn body(old: &str, new: &str, hidden: &Hidden) -> Vec<Change> {
    let json = |text| serde_json::from_str::<Value>(text);
    let (Ok(old_json), Ok(new_json)) = (json(old), json(new)) else {
        return lines(old, new);
    };
    let root = Path {
        place: "$".into(),
        field: "$".into(),
    };
    let mut found = vec![];
    let old = without(old_json, &root.field, hidden);
    let new = without(new_json, &root.field, hidden);
    fields(&old, &new, &root, &mut found);
    found
}

fn lines(old: &str, new: &str) -> Vec<Change> {
    // Not `str::lines`, which would pass over a last line break, or a `\r` before one.
    let (old, new): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    (differences(&old, &new).into_iter())
        .map(|difference| {
            let (at, before, after) = sides(difference);
            Change {
                place: format!("line {}", at + 1),
                field: None,
                old: before.map(|i| old[i].to_string()),
                new: after.map(|j| new[j].to_string()),
            }
        })
        .collect()
}

/// The place `difference` shows, then its places in the old list and in the new.
fn sides(difference: Difference) -> (usize, Option<usize>, Option<usize>) {
    match difference {
        Difference::Became(i, j) => (j, Some(i), Some(j)),
        Difference::Removed(i) => (i, Some(i), None),
        Difference::Added(j) => (j, None, Some(j)),
    }
}

/// Where a value sits in a JSON body, as a JSONPath, and the field that is.
struct Path {
    place: String,
    field: String,
}

impl Path {
    fn key(&self, name: &str) -> Self {
        let step = key_step(name);
        Self {
            place: format!("{}{step}", self.place),
            field: format!("{}{step}", self.field),
        }
    }

    fn item(&self, at: usize) -> Self {
        Self {
            place: format!("{}[{at}]", self.place),
            field: format!("{}{ITEMS}", self.field),
        }
    }
}

/// The step of a field to all the items of a list.
const ITEMS: &str = "[*]";

/// The JSONPath step to the key `name`: `.name`, or `["a name"]` where a dot can't say it.
fn key_step(name: &str) -> String {
    let starts = |c: char| c.is_alphabetic() || c == '_';
    let plain = name.starts_with(starts) && name.chars().all(|c| starts(c) || c.is_numeric());
    match plain {
        true => format!(".{name}"),
        false => format!("[{}]", Value::from(name)),
    }
}

/// `value`, which is the field `field`, without the `hidden` fields in it.
fn without(value: Value, field: &str, hidden: &Hidden) -> Value {
    if hidden.is_empty() {
        return value;
    }
    match value {
        Value::Object(entries) => (entries.into_iter())
            .map(|(name, value)| (format!("{field}{}", key_step(&name)), name, value))
            .filter(|(field, ..)| !hidden.contains(field))
            .map(|(field, name, value)| (name, without(value, &field, hidden)))
            .collect(),
        Value::Array(items) => {
            let field = format!("{field}{ITEMS}");
            let shown = items.into_iter().filter(|_| !hidden.contains(&field));
            shown.map(|item| without(item, &field, hidden)).collect()
        }
        other => other,
    }
}

/// Adds to `found` what changed from `old` to `new`, the values at `path`.
fn fields(old: &Value, new: &Value, path: &Path, found: &mut Vec<Change>) {
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for (name, old) in old {
                one_field(Some(old), new.get(name), &path.key(name), found);
            }
            for (name, new) in new.iter().filter(|(name, _)| !old.contains_key(*name)) {
                one_field(None, Some(new), &path.key(name), found);
            }
        }
        (Value::Array(old), Value::Array(new)) => {
            for difference in differences(old, new) {
                let (at, before, after) = sides(difference);
                let (old, new) = (before.map(|i| &old[i]), after.map(|j| &new[j]));
                one_field(old, new, &path.item(at), found);
            }
        }
        (old, new) if old == new => {}
        (old, new) => found.push(change(Some(old), Some(new), path)),
    }
}

/// Adds what changed at `path`, where either side may have nothing.
fn one_field(old: Option<&Value>, new: Option<&Value>, path: &Path, found: &mut Vec<Change>) {
    match (old, new) {
        (Some(old), Some(new)) => fields(old, new, path, found),
        (old, new) => found.push(change(old, new, path)),
    }
}

fn change(old: Option<&Value>, new: Option<&Value>, path: &Path) -> Change {
    Change {
        place: path.place.clone(),
        field: Some(path.field.clone()),
        old: old.map(Value::to_string),
        new: new.map(Value::to_string),
    }
}

/// The part of `old` and `new` to show in `width` columns each. Two long values that start
/// alike are shown from just before they part, so the difference is in view.
pub fn excerpts(old: &str, new: &str, width: usize) -> (String, String) {
    let alike = (old.chars().zip(new.chars()))
        .take_while(|(a, b)| a == b)
        .count();
    let fits = |text: &str| text.chars().count() <= width;
    let skipped = match fits(old) && fits(new) {
        true => 0,
        false => alike.saturating_sub(width / 3),
    };
    (excerpt(old, skipped, width), excerpt(new, skipped, width))
}

/// `text` from its character `skipped`, cut to `width` characters, an ellipsis standing for
/// what is left out at either end. Control characters show as their escapes: a tab or a
/// `\r` may be all that changed.
pub fn excerpt(text: &str, skipped: usize, width: usize) -> String {
    let start = if skipped > 0 { "…" } else { "" };
    let escaped = text.chars().skip(skipped).take(width).map(|c| match c {
        c if c.is_control() => c.escape_default().to_string(),
        c => c.to_string(),
    });
    let shown = format!("{start}{}", escaped.collect::<String>());
    let whole = text.chars().skip(skipped).nth(width).is_none();
    if whole && shown.chars().count() <= width {
        return shown;
    }
    let cut: String = shown.chars().take(width.saturating_sub(1)).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::HttpMethod;
    use proptest::prelude::*;

    fn entry(status: u16, headers: &[(&str, &str)], body: &str) -> HistoryEntry {
        let mut response = crate::test_support::response(status, body);
        response.headers = (headers.iter())
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        history::entry(HttpMethod::GET, &response, 0)
    }

    fn hidden(fields: &[&str]) -> Hidden {
        fields.iter().map(|field| field.to_string()).collect()
    }

    /// The changes from body `old` to `new` as `place: old -> new`.
    fn shown(old: &str, new: &str, hide: &[&str]) -> Vec<String> {
        let changes = changes(&entry(200, &[], old), &entry(200, &[], new), &hidden(hide));
        changes.iter().map(one_line).collect()
    }

    fn one_line(change: &Change) -> String {
        let side = |side: &Option<String>| side.clone().unwrap_or("nothing".into());
        format!(
            "{}: {} -> {}",
            change.place,
            side(&change.old),
            side(&change.new)
        )
    }

    #[test]
    fn json_is_compared_by_field() {
        let cases: [(&str, &str, &[&str]); 12] = [
            (r#"{"a": 1, "b": 2}"#, "{\n \"b\": 2, \"a\": 1}", &[]),
            (r#"{"a": 1}"#, r#"{"a": 2}"#, &["$.a: 1 -> 2"]),
            (r#"{"a": 1}"#, r#"{"a": "1"}"#, &["$.a: 1 -> \"1\""]),
            (
                r#"{"a": 1, "b": 2}"#,
                r#"{"c": 3, "b": 2}"#,
                &["$.a: 1 -> nothing", "$.c: nothing -> 3"],
            ),
            (r#"{"a": null}"#, "{}", &["$.a: null -> nothing"]),
            (
                r#"{"u": {"a b": [1, 2]}}"#,
                r#"{"u": {"a b": [1, 3]}}"#,
                &["$.u[\"a b\"][1]: 2 -> 3"],
            ),
            (
                r#"[{"id": 1}, {"id": 2}]"#,
                r#"[{"id": 0}, {"id": 1}, {"id": 2}]"#,
                &["$[0]: nothing -> {\"id\":0}"],
            ),
            (
                r#"[{"id": 1}, {"id": 2}, {"id": 3}]"#,
                r#"[{"id": 1}, {"id": 3}]"#,
                &["$[1]: {\"id\":2} -> nothing"],
            ),
            (
                r#"[{"id": 1, "n": 1}, {"id": 2, "n": 1}]"#,
                r#"[{"id": 1, "n": 1}, {"id": 2, "n": 5}]"#,
                &["$[1].n: 1 -> 5"],
            ),
            (
                r#"{"a": [1]}"#,
                r#"{"a": {"b": 1}}"#,
                &["$.a: [1] -> {\"b\":1}"],
            ),
            ("1", "2", &["$: 1 -> 2"]),
            ("", "", &[]),
        ];
        for (old, new, want) in cases {
            assert_eq!(shown(old, new, &[]), want, "{old} {new}");
        }
    }

    #[test]
    fn any_other_body_is_compared_by_line() {
        let cases: [(&str, &str, &[&str]); 5] = [
            ("a\nb\nc", "a\nc", &["line 2: b -> nothing"]),
            ("a\nc", "a\nb\nc", &["line 2: nothing -> b"]),
            ("a", "a\n", &["line 2: nothing -> "]),
            ("a\r\nb", "a\nb", &["line 1: a\r -> a"]),
            ("{}", "oops", &["line 1: {} -> oops"]),
        ];
        for (old, new, want) in cases {
            assert_eq!(shown(old, new, &[]), want, "{old:?} {new:?}");
        }
        let changes = changes(&entry(200, &[], "a"), &entry(200, &[], "b"), &hidden(&[]));
        assert_eq!(changes[0].field, None);
    }

    #[test]
    fn a_hidden_field_counts_nowhere_not_even_in_lining_up() {
        let old = r#"{"at": 1, "u": [{"id": 1, "at": 1}, {"id": 2, "at": 1}]}"#;
        let new = r#"{"at": 2, "u": [{"id": 0, "at": 2}, {"id": 1, "at": 2}, {"id": 2, "at": 2}]}"#;
        assert_eq!(shown(old, new, &[]).len(), 6);
        assert_eq!(
            shown(old, new, &["$.at", "$.u[*].at"]),
            ["$.u[0]: nothing -> {\"id\":0}"]
        );
        assert!(shown(old, new, &["$.at", "$.u[*]"]).is_empty());
        assert!(shown(old, new, &["$.at", "$.u"]).is_empty());
        assert!(shown("1", "2", &["$"]).is_empty());
        assert_eq!(shown("[1]", "[2]", &["$.a"]), ["$[0]: 1 -> 2"]);
    }

    #[test]
    fn the_request_the_status_and_the_headers_are_compared_too() {
        let old = [
            ("ETag", "a"),
            ("Set-Cookie", "x=1"),
            ("set-cookie", "y=1"),
            ("Gone", "1"),
        ];
        let new = [
            ("New", "1"),
            ("etag", "b"),
            ("set-cookie", "x=1"),
            ("set-cookie", "y=2"),
        ];
        let older = entry(200, &old, "1");
        let mut newer = entry(500, &new, "2");
        newer.method = HttpMethod::POST;
        newer.response.url = "http://b".into();
        let found = changes(&older, &newer, &hidden(&[]));
        let url = &older.response.url;
        let lines: Vec<String> = found.iter().map(one_line).collect();
        assert_eq!(
            lines,
            [
                format!("request: GET {url} -> POST http://b"),
                "status: 200 -> 500".into(),
                "$: 1 -> 2".into(),
                "header etag: a -> b".into(),
                "header gone: 1 -> nothing".into(),
                "header new: nothing -> 1".into(),
                "header set-cookie: x=1, y=1 -> x=1, y=2".into(),
            ]
        );
        let all: Hidden = found
            .into_iter()
            .filter_map(|change| change.field)
            .collect();
        assert_eq!(all.len(), 7);
        assert!(changes(&older, &newer, &all).is_empty());
    }

    #[test]
    fn a_response_pairs_with_the_newest_and_the_newest_with_the_one_before() {
        let cases = [
            ((0, 0), None),
            ((0, 1), None),
            ((0, 2), Some((1, 0))),
            ((1, 2), Some((1, 0))),
            ((4, 5), Some((4, 0))),
        ];
        for ((selected, count), want) in cases {
            assert_eq!(pair(selected, count), want, "{selected} of {count}");
        }
    }

    #[test]
    fn the_title_counts_the_changes_and_says_what_is_left_out() {
        let comparison = |old, new| Comparison::new(entry(200, &[], old), new, &hidden(&[]));
        let from = " · 'me' from 1970-01-01 00:00:00Z to 1970-01-01 00:00:00Z";
        let same = comparison("1", entry(200, &[], "1"));
        assert_eq!(same.title("me", 0), format!("no changes{from}"));
        assert_eq!(
            same.title("me", 2),
            format!("no changes, 2 fields hidden{from}")
        );
        let one = comparison("1", entry(200, &[], "2"));
        assert_eq!(
            one.title("me", 1),
            format!("1 change, 1 field hidden{from}")
        );
        let mut cut = entry(200, &[], "1");
        cut.body_cut = true;
        let want = format!("no changes, bodies cut at 1 MiB{from}");
        assert_eq!(comparison("1", cut.clone()).title("me", 0), want);
        let older_cut = Comparison::new(cut, entry(200, &[], "1"), &hidden(&[]));
        assert_eq!(older_cut.title("me", 0), want);
    }

    #[test]
    fn hiding_keeps_the_cursor_on_a_change() {
        let (old, new) = (entry(200, &[], "[1, 2, 3]"), entry(200, &[], "[4, 5, 6]"));
        let mut comparison = Comparison::new(old, new, &hidden(&[]));
        comparison.move_by(9);
        assert_eq!(comparison.selected, 2);
        comparison.hide(&hidden(&["$[*]"]));
        assert_eq!((comparison.changes.len(), comparison.selected), (0, 0));
    }

    #[test]
    fn a_key_a_dot_cannot_say_is_quoted() {
        let cases = [
            ("name", ".name"),
            ("_id2", "._id2"),
            ("2x", "[\"2x\"]"),
            ("a-b", "[\"a-b\"]"),
            ("a\"b", "[\"a\\\"b\"]"),
            ("*", "[\"*\"]"),
            ("", "[\"\"]"),
        ];
        for (name, want) in cases {
            assert_eq!(key_step(name), want);
        }
    }

    #[test]
    fn long_values_show_the_part_that_differs() {
        let pair = |old: &str, new: &str| excerpts(old, new, 9);
        assert_eq!(pair("abc", "abd"), ("abc".into(), "abd".into()));
        assert_eq!(
            pair("123456789", "12345678x"),
            ("123456789".into(), "12345678x".into())
        );
        assert_eq!(
            pair("0123456789old", "0123456789new"),
            ("…789old".into(), "…789new".into())
        );
        assert_eq!(
            pair("old4567890", "new"),
            ("old45678…".into(), "new".into())
        );
        assert_eq!(
            pair("1234567890long", "123456789"),
            ("…7890long".into(), "…789".into()),
            "only one of them is too long"
        );
        assert_eq!(excerpt("a\tb\r", 0, 9), "a\\tb\\r");
        assert_eq!(excerpt("\t\t\t\t\t\t", 0, 9), "\\t\\t\\t\\t…");
        assert_eq!(excerpt("", 0, 0), "");
    }

    fn body_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            (0..3).prop_map(Value::from),
            "[ab]{0,2}".prop_map(Value::from),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
                proptest::collection::btree_map("[a-c]", inner, 0..3)
                    .prop_map(|fields| fields.into_iter().collect()),
            ]
        })
    }

    /// `value` with the keys of every object the other way round.
    fn reversed(value: &Value) -> Value {
        match value {
            Value::Object(fields) => (fields.iter().rev())
                .map(|(name, value)| (name.clone(), reversed(value)))
                .collect(),
            Value::Array(items) => items.iter().map(reversed).collect(),
            other => other.clone(),
        }
    }

    proptest! {
        #[test]
        fn there_is_a_change_exactly_when_the_values_differ(
            old in body_value(),
            new in body_value(),
        ) {
            let found = body(&old.to_string(), &new.to_string(), &hidden(&[]));
            prop_assert_eq!(found.is_empty(), old == new);
            prop_assert!(found.iter().all(|change| change.old != change.new));
        }

        #[test]
        fn key_order_and_layout_are_no_change(value in body_value()) {
            let laid_out = serde_json::to_string_pretty(&reversed(&value)).unwrap();
            prop_assert_eq!(body(&value.to_string(), &laid_out, &hidden(&[])), vec![]);
        }

        /// Hiding what shows, as often as it takes, ends with nothing to show.
        #[test]
        fn a_hidden_field_never_shows(old in body_value(), new in body_value()) {
            let old = entry(200, &[], &old.to_string());
            let new = entry(200, &[], &new.to_string());
            let mut hide = hidden(&[]);
            while let Some(change) = changes(&old, &new, &hide).pop() {
                prop_assert!(hide.insert(change.field.unwrap()), "{} shows again", change.place);
            }
        }

        #[test]
        fn an_excerpt_fits(text in "[a\\t…é]{0,30}", skipped in 0usize..9, width in 1usize..12) {
            prop_assert!(excerpt(&text, skipped, width).chars().count() <= width);
        }
    }
}
