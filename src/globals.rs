//! The app's globals as the globals popup shows them, and what its keys do to them.
//!
//! The rule: the app keeps the values `client.global.set` gave, per project, across
//! restarts; the popup lists them by name, and deletes one, or all, on request. `run`,
//! `send` and `mcp` never see these: each run starts with none, as ijhttp's does.

use serde_json::Value;

use crate::value_lists::Variables;

/// The globals popup while it is open: the row with the cursor. The rows are the globals'
/// names in order, so the popup keeps no copy of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GlobalsView {
    pub selected: usize,
}

/// The popup's rows: each global as `name = value`, by name.
pub fn rows(globals: &Variables) -> Vec<String> {
    globals
        .iter()
        .map(|(name, value)| format!("{name} = {}", one_line(value)))
        .collect()
}

/// `value` on one line: text as it is, a list or object as compact JSON.
fn one_line(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `view` with the cursor moved by `rows`, staying on the `len` rows there are.
pub fn moved(view: GlobalsView, rows: isize, len: usize) -> GlobalsView {
    let last = len.saturating_sub(1);
    GlobalsView {
        selected: view.selected.saturating_add_signed(rows).min(last),
    }
}

/// Removes the global on `view`'s row, giving its name, and the view with the cursor on
/// the row that takes its place (the last row, once the last one goes). Nothing goes when
/// there is no such row.
pub fn delete(globals: &mut Variables, view: GlobalsView) -> (Option<String>, GlobalsView) {
    let name = globals.keys().nth(view.selected).cloned();
    if let Some(name) = &name {
        globals.remove(name);
    }
    (name, moved(view, 0, globals.len()))
}

/// What the status line says once the globals named `cleared` are deleted and saved.
pub fn cleared(cleared: &[String]) -> String {
    match cleared {
        [] => "No globals to clear.".into(),
        [one] => format!("🧹 Global '{one}' cleared."),
        many => format!("🧹 {} globals cleared.", many.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn globals(names: &[&str]) -> Variables {
        names
            .iter()
            .map(|n| (n.to_string(), format!("{n}-value").into()))
            .collect()
    }

    #[test]
    fn rows_list_each_global_by_name() {
        let set = Variables::from([("token".into(), "t-1".into()), ("a".into(), "".into())]);
        assert_eq!(rows(&set), ["a = ", "token = t-1"]);
        let list = Variables::from([("ids".into(), serde_json::json!([1, {"a": "b"}]))]);
        assert_eq!(rows(&list), ["ids = [1,{\"a\":\"b\"}]"]);
        assert!(rows(&Variables::new()).is_empty());
    }

    #[test]
    fn the_cursor_stays_on_the_rows() {
        let at = |selected| GlobalsView { selected };
        assert_eq!(moved(at(0), -1, 3), at(0));
        assert_eq!(moved(at(0), 1, 3), at(1));
        assert_eq!(moved(at(2), 1, 3), at(2));
        assert_eq!(moved(at(1), 0, 0), at(0));
    }

    #[test]
    fn deleting_takes_the_selected_global_and_keeps_the_cursor_on_a_row() {
        let mut set = globals(&["a", "b", "c"]);
        let (gone, view) = delete(&mut set, GlobalsView { selected: 2 });
        assert_eq!((gone.as_deref(), view.selected), (Some("c"), 1));
        assert_eq!(set, globals(&["a", "b"]));
        let (gone, view) = delete(&mut set, GlobalsView { selected: 0 });
        assert_eq!((gone.as_deref(), view.selected), (Some("a"), 0));
        assert_eq!(set, globals(&["b"]));
        let mut none = Variables::new();
        assert_eq!(delete(&mut none, GlobalsView::default()).0, None);
    }

    #[test]
    fn the_status_line_names_one_and_counts_more() {
        assert_eq!(cleared(&[]), "No globals to clear.");
        assert_eq!(cleared(&["token".into()]), "🧹 Global 'token' cleared.");
        assert_eq!(cleared(&["a".into(), "b".into()]), "🧹 2 globals cleared.");
    }

    proptest! {
        #[test]
        fn a_delete_removes_exactly_the_name_on_its_row(
            names in prop::collection::btree_set("[a-z]{1,4}", 0..8),
            selected in 0usize..10,
        ) {
            let before: Variables =
                names.iter().map(|n| (n.clone(), n.as_str().into())).collect();
            let mut after = before.clone();
            let (gone, view) = delete(&mut after, GlobalsView { selected });
            let expected = before.keys().nth(selected).cloned();
            prop_assert_eq!(&gone, &expected);
            prop_assert_eq!(after.len(), before.len() - usize::from(gone.is_some()));
            prop_assert!(after.keys().all(|k| before.contains_key(k)));
            prop_assert!(view.selected < after.len().max(1));
        }
    }
}
