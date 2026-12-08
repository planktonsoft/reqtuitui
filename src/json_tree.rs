//! A JSON value as a tree of lines whose objects and arrays fold: the pure core of the
//! response pane's tree view. It decides what each line says and which line is selected;
//! the pane only draws the lines.
//!
//! The rule: every object and array can be folded to one line; the root and its direct
//! children start unfolded and anything deeper starts folded; with nothing folded, the lines
//! read exactly like `serde_json`'s pretty-printed text.

use std::collections::BTreeSet;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::theme::Theme;

/// One step from a node to a child: an object key or an array index.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Key(String),
    Index(usize),
}

/// Where a node sits: the steps from the root to it. The root's path is empty.
pub type Path = Vec<Step>;

/// What a line shows.
#[derive(Clone, Debug, PartialEq)]
enum RowKind {
    /// A string, number, boolean, null, or an empty object or array, as JSON text.
    Leaf(Value),
    /// The opening `{` or `[` of an unfolded container.
    Open(Bracket),
    /// The closing `}` or `]` of an unfolded container.
    Close(Bracket),
    /// A folded container on one line, with how many members it hides.
    Folded(Bracket, usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Bracket {
    Object,
    Array,
}

impl Bracket {
    fn open(self) -> &'static str {
        match self {
            Bracket::Object => "{",
            Bracket::Array => "[",
        }
    }

    fn close(self) -> &'static str {
        match self {
            Bracket::Object => "}",
            Bracket::Array => "]",
        }
    }

    /// "3 keys", "1 item": the members a folded container hides.
    fn count(self, n: usize) -> String {
        let noun = match self {
            Bracket::Object => "key",
            Bracket::Array => "item",
        };
        match n {
            1 => format!("1 {noun}"),
            _ => format!("{n} {noun}s"),
        }
    }
}

/// One line of the tree.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    depth: usize,
    /// The node the line belongs to; a container's closing line carries its path too.
    path: Path,
    /// The key in front of the value, for an object member's first line.
    key: Option<String>,
    kind: RowKind,
    /// Whether a comma follows: every member but the last of its parent.
    comma: bool,
}

/// A JSON value shown as a tree, with the folded containers and the selected line.
#[derive(Debug)]
pub struct JsonTree {
    value: Value,
    folded: BTreeSet<Path>,
    rows: Vec<Row>,
    selected: usize,
}

impl JsonTree {
    /// `value` with the root and its direct children unfolded and every deeper object or
    /// array folded, the first line selected.
    pub fn new(value: Value) -> Self {
        let mut folded = BTreeSet::new();
        collect_containers(&value, &mut Vec::new(), &mut folded);
        folded.retain(|path| path.len() >= 2);
        Self::with_folded(value, folded)
    }

    fn with_folded(value: Value, folded: BTreeSet<Path>) -> Self {
        let rows = rows(&value, &folded);
        Self {
            value,
            folded,
            rows,
            selected: 0,
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Moves the selection by `delta` lines, stopping at the first and last line.
    pub fn move_selection(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    /// Folds the container the selected line belongs to, or unfolds it if it is folded, and
    /// selects its (now single or opening) line. A closing line folds its container too. On
    /// any other line nothing changes; returns whether anything did.
    pub fn toggle_fold(&mut self) -> bool {
        let row = &self.rows[self.selected];
        if matches!(row.kind, RowKind::Leaf(_)) {
            return false;
        }
        let path = row.path.clone();
        if !self.folded.remove(&path) {
            self.folded.insert(path.clone());
        }
        self.rows = rows(&self.value, &self.folded);
        self.selected = self
            .rows
            .iter()
            .position(|row| row.path == path && !matches!(row.kind, RowKind::Close(_)))
            .unwrap_or(0);
        true
    }

    /// Every line, coloured like the raw view: keys, strings, numbers, booleans and null in
    /// `theme`'s JSON colours, the hidden-member count of a folded container as a hint.
    pub fn lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        self.rows.iter().map(|row| row_line(row, theme)).collect()
    }
}

/// Adds the path of every non-empty object and array in `value` to `out`.
fn collect_containers(value: &Value, path: &mut Path, out: &mut BTreeSet<Path>) {
    let Some(children) = children(value) else {
        return;
    };
    out.insert(path.clone());
    for (step, _, child) in children {
        path.push(step);
        collect_containers(child, path, out);
        path.pop();
    }
}

/// The members of a non-empty object or array: the step to each, its key if it has one,
/// and its value. `None` for anything else, including `{}` and `[]`, which are leaves.
fn children(value: &Value) -> Option<Vec<(Step, Option<&str>, &Value)>> {
    let members: Vec<_> = match value {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| (Step::Key(k.clone()), Some(k.as_str()), v))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (Step::Index(i), None, v))
            .collect(),
        _ => return None,
    };
    (!members.is_empty()).then_some(members)
}

fn bracket(value: &Value) -> Bracket {
    match value {
        Value::Array(_) => Bracket::Array,
        _ => Bracket::Object,
    }
}

/// The visible lines of `value` with the containers at `folded` folded.
fn rows(value: &Value, folded: &BTreeSet<Path>) -> Vec<Row> {
    let mut out = Vec::new();
    push_node(&mut out, value, &mut Vec::new(), None, false, folded);
    out
}

fn push_node(
    out: &mut Vec<Row>,
    value: &Value,
    path: &mut Path,
    key: Option<&str>,
    comma: bool,
    folded: &BTreeSet<Path>,
) {
    let row = |kind| Row {
        depth: path.len(),
        path: path.clone(),
        key: key.map(str::to_string),
        kind,
        comma,
    };
    let Some(members) = children(value) else {
        out.push(row(RowKind::Leaf(value.clone())));
        return;
    };
    let bracket = bracket(value);
    if folded.contains(path) {
        out.push(row(RowKind::Folded(bracket, members.len())));
        return;
    }
    out.push(Row {
        comma: false,
        ..row(RowKind::Open(bracket))
    });
    let last = members.len() - 1;
    for (i, (step, child_key, child)) in members.into_iter().enumerate() {
        path.push(step);
        push_node(out, child, path, child_key, i < last, folded);
        path.pop();
    }
    out.push(Row {
        depth: path.len(),
        path: path.clone(),
        key: None,
        kind: RowKind::Close(bracket),
        comma,
    });
}

/// The colour of a leaf value in `theme`, matching the raw view's highlighter.
fn value_color(value: &Value, theme: &Theme) -> Option<Color> {
    match value {
        Value::String(_) => Some(theme.json_string),
        Value::Number(_) => Some(theme.json_number),
        Value::Bool(_) | Value::Null => Some(theme.json_literal),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn styled(text: String, color: Option<Color>) -> Span<'static> {
    match color {
        Some(color) => Span::styled(text, Style::new().fg(color)),
        None => Span::raw(text),
    }
}

/// A row as a coloured line. Its text is pretty-printed JSON: two spaces per level, the key
/// as a JSON string, the value as `serde_json` writes it, and a trailing comma.
fn row_line(row: &Row, theme: &Theme) -> Line<'static> {
    let mut spans = vec![Span::raw("  ".repeat(row.depth))];
    if let Some(key) = &row.key {
        spans.push(styled(
            Value::from(key.as_str()).to_string(),
            Some(theme.json_key),
        ));
        spans.push(Span::raw(": "));
    }
    spans.extend(kind_spans(&row.kind, theme));
    if row.comma {
        spans.push(Span::raw(","));
    }
    Line::from(spans)
}

fn kind_spans(kind: &RowKind, theme: &Theme) -> Vec<Span<'static>> {
    match kind {
        RowKind::Leaf(value) => vec![styled(value.to_string(), value_color(value, theme))],
        RowKind::Open(bracket) => vec![Span::raw(bracket.open())],
        RowKind::Close(bracket) => vec![Span::raw(bracket.close())],
        RowKind::Folded(bracket, n) => vec![
            Span::raw(format!("{}… ", bracket.open())),
            styled(bracket.count(*n), Some(theme.hint)),
            Span::raw(bracket.close()),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use ratatui::style::Color;
    use serde_json::json;

    fn text(tree: &JsonTree) -> Vec<String> {
        tree.lines(&Theme::default())
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn unfolded(value: Value) -> JsonTree {
        JsonTree::with_folded(value, BTreeSet::new())
    }

    /// Any JSON value, nested a few levels, with empty containers and keys that need escaping.
    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(Value::from),
            any::<f64>()
                .prop_filter("JSON has no NaN or infinity", |f| f.is_finite())
                .prop_map(Value::from),
            "[a-z \"\\\\é]{0,8}".prop_map(Value::String),
            Just(json!({})),
            Just(json!([])),
        ];
        leaf.prop_recursive(4, 40, 5, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..5).prop_map(Value::Array),
                prop::collection::btree_map("[a-z\"]{0,4}", inner, 0..5)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        /// With nothing folded, the tree reads exactly like `serde_json`'s pretty print.
        #[test]
        fn unfolded_reads_like_pretty_printed_json(value in json_value()) {
            let pretty = serde_json::to_string_pretty(&value).unwrap();
            prop_assert_eq!(text(&unfolded(value)).join("\n"), pretty);
        }

        /// Folding a container and unfolding it again gives back the same lines, and both
        /// times the container's line is the one selected.
        #[test]
        fn folding_twice_changes_nothing(value in json_value(), pick in any::<prop::sample::Index>()) {
            let mut tree = JsonTree::new(value);
            tree.selected = pick.index(tree.rows.len());
            let before = text(&tree);
            if tree.toggle_fold() {
                let container = tree.rows[tree.selected].path.clone();
                tree.toggle_fold();
                prop_assert_eq!(&tree.rows[tree.selected].path, &container);
            }
            prop_assert_eq!(text(&tree), before);
        }

        /// The tree opens with only the root and its direct children unfolded.
        #[test]
        fn it_opens_two_levels_deep(value in json_value()) {
            let tree = JsonTree::new(value);
            for row in &tree.rows {
                let open = matches!(row.kind, RowKind::Open(_));
                let folded = matches!(row.kind, RowKind::Folded(..));
                prop_assert!(!open || row.depth <= 1, "{:?}", row);
                prop_assert!(!folded || row.depth >= 2, "{:?}", row);
            }
        }

        /// Whatever keys are pressed, the selection stays on a line of the tree.
        #[test]
        fn the_selection_never_leaves_the_tree(
            value in json_value(),
            keys in prop::collection::vec(prop_oneof![(-3isize..4).prop_map(Some), Just(None)], 0..30),
        ) {
            let mut tree = JsonTree::new(value);
            for key in keys {
                match key {
                    Some(delta) => tree.move_selection(delta),
                    None => {
                        tree.toggle_fold();
                    }
                }
                prop_assert!(tree.selected() < tree.rows.len());
            }
        }
    }

    #[test]
    fn a_folded_container_shows_what_it_hides_on_one_line() {
        let tree = JsonTree::new(json!({"a": {"b": {"c": 1, "d": 2}, "list": [1]}, "n": null}));
        assert_eq!(
            text(&tree),
            [
                "{",
                "  \"a\": {",
                "    \"b\": {… 2 keys},",
                "    \"list\": [… 1 item]",
                "  },",
                "  \"n\": null",
                "}",
            ]
        );
    }

    #[test]
    fn a_closing_line_folds_its_container() {
        let mut tree = unfolded(json!({"a": [1, 2]}));
        tree.selected = 4; // the `]` closing "a"
        assert!(tree.toggle_fold());
        assert_eq!(text(&tree), ["{", "  \"a\": [… 2 items]", "}"]);
        assert_eq!(tree.selected(), 1);
    }

    #[test]
    fn a_leaf_does_not_fold() {
        let mut tree = unfolded(json!({"a": 1, "e": {}}));
        for leaf in [1, 2] {
            tree.selected = leaf;
            assert!(!tree.toggle_fold());
        }
        assert_eq!(text(&tree), ["{", "  \"a\": 1,", "  \"e\": {}", "}"]);
    }

    #[test]
    fn values_are_coloured_like_the_raw_view() {
        let tree = unfolded(json!({"s": "x", "n": 1, "b": true}));
        let color_of = |row: usize, text: &str| {
            tree.lines(&Theme::default())[row]
                .spans
                .iter()
                .find(|s| s.content == text)
                .and_then(|s| s.style.fg)
        };
        // Keys keep the response's order.
        assert_eq!(color_of(1, "\"s\""), Some(Color::LightBlue));
        assert_eq!(color_of(1, "\"x\""), Some(Color::LightGreen));
        assert_eq!(color_of(2, "1"), Some(Color::LightYellow));
        assert_eq!(color_of(3, "true"), Some(Color::LightMagenta));
    }

    #[test]
    fn the_selection_stops_at_both_ends() {
        let mut tree = unfolded(json!([1, 2]));
        tree.move_selection(-5);
        assert_eq!(tree.selected(), 0);
        tree.move_selection(100);
        assert_eq!(tree.selected(), 3);
    }
}
