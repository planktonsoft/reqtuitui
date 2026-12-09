//! What a click or a scroll of the wheel does: the same actions the keys run, picked by
//! where on the last drawn screen the mouse was.
//!
//! A click on a pane focuses it; on a sidebar row it selects the row, and a second click on
//! that row within [`DOUBLE_CLICK_MS`] runs what Enter does there; in the URL bar or an
//! editor it also puts the cursor where it was clicked; on the method label it runs the
//! next-method action. The wheel moves the sidebar's selection and scrolls the response.

use ratatui::layout::{Position, Rect};

use crate::app::Focus;
use crate::keymap::Action;

/// The longest gap between two clicks on one row that makes them a double click.
pub const DOUBLE_CLICK_MS: u64 = 500;

/// Where each pane was drawn, borders included; a pane not drawn has an empty area.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    pub sidebar: Rect,
    /// The method label in the URL bar's title, such as `[GET]`.
    pub method: Rect,
    pub url: Rect,
    pub params: Rect,
    pub headers: Rect,
    pub body: Rect,
    pub response: Rect,
}

/// What the mouse did, of what the app acts on: drags, releases and moves are dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// The left button went down.
    Click,
    ScrollUp,
    ScrollDown,
}

/// One gesture at a cell of the screen, at a time in milliseconds from any fixed start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
    pub gesture: Gesture,
    pub at: Position,
    pub ms: u64,
}

/// What is under the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Row `n` of the sidebar's list, counted from the top: the list never scrolls.
    Row(usize),
    Method,
    /// A pane, and the cell inside its border that was hit (column, then row), if any.
    Pane(Focus, Option<(u16, u16)>),
}

/// The panes in the order they are tested, with where each was drawn. Panes never overlap;
/// the method label sits on the URL bar's border, so it comes first.
fn panes(areas: &Areas) -> [(Focus, Rect); 6] {
    [
        (Focus::Sidebar, areas.sidebar),
        (Focus::UrlBar, areas.url),
        (Focus::ParamsEditor, areas.params),
        (Focus::HeadersEditor, areas.headers),
        (Focus::BodyEditor, areas.body),
        (Focus::Response, areas.response),
    ]
}

/// What is at `at` on the screen drawn as `areas`; `None` off every pane.
pub fn hit(areas: &Areas, at: Position) -> Option<Target> {
    if areas.method.contains(at) {
        return Some(Target::Method);
    }
    let (focus, area) = panes(areas)
        .into_iter()
        .find(|(_, area)| area.contains(at))?;
    let inner = inside(area, at);
    Some(match (focus, inner) {
        (Focus::Sidebar, Some((_, row))) => Target::Row(usize::from(row)),
        _ => Target::Pane(focus, inner),
    })
}

/// The cell `at` inside `area`'s one-cell border, from its top-left corner; `None` on the
/// border.
fn inside(area: Rect, at: Position) -> Option<(u16, u16)> {
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    inner.contains(at).then(|| (at.x - inner.x, at.y - inner.y))
}

/// One thing to do for a gesture, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    Focus(Focus),
    /// Select row `n` of the sidebar, as moving to it with the keys does.
    Select(usize),
    /// Put the focused text field's cursor at this cell of what it shows (column, then row).
    PlaceCursor(u16, u16),
    Run(Action),
}

/// The panes the wheel acts in, and what it runs there going up and going down.
const WHEEL: &[(Focus, Action, Action)] = &[
    (Focus::Sidebar, Action::SelectPrevious, Action::SelectNext),
    (Focus::Response, Action::ScrollUp, Action::ScrollDown),
];

/// The panes that take a cursor where they are clicked.
const TEXT: &[Focus] = &[
    Focus::UrlBar,
    Focus::ParamsEditor,
    Focus::HeadersEditor,
    Focus::BodyEditor,
];

/// What `gesture` on `target` does; `double` says a click is the second on its row in time.
pub fn plan(target: Target, gesture: Gesture, double: bool) -> Vec<Do> {
    match (gesture, target) {
        (Gesture::Click, target) => click(target, double),
        (Gesture::ScrollUp, target) => wheel(target, |(_, up, _)| *up),
        (Gesture::ScrollDown, target) => wheel(target, |(_, _, down)| *down),
    }
}

/// What a click on `target` does.
fn click(target: Target, double: bool) -> Vec<Do> {
    match target {
        Target::Method => vec![Do::Run(Action::CycleMethod)],
        Target::Row(row) => {
            let open = double.then_some(Do::Run(Action::Activate));
            [Do::Focus(Focus::Sidebar), Do::Select(row)]
                .into_iter()
                .chain(open)
                .collect()
        }
        Target::Pane(focus, cell) => {
            let place = cell
                .filter(|_| TEXT.contains(&focus))
                .map(|(column, row)| Do::PlaceCursor(column, row));
            std::iter::once(Do::Focus(focus)).chain(place).collect()
        }
    }
}

/// What the wheel does over `target`, picking the up or down action with `pick`.
fn wheel(target: Target, pick: fn(&(Focus, Action, Action)) -> Action) -> Vec<Do> {
    let focus = match target {
        Target::Row(_) => Focus::Sidebar,
        Target::Method => Focus::UrlBar,
        Target::Pane(focus, _) => focus,
    };
    WHEEL
        .iter()
        .find(|entry| entry.0 == focus)
        .map(|entry| vec![Do::Run(pick(entry))])
        .unwrap_or_default()
}

/// The last click on a sidebar row: which row, and when.
pub type LastClick = Option<(usize, u64)>;

/// The double-click outcome of a click on `row` at `ms` after `last`: whether it is the
/// second click, with the click to remember next (none after a double click, so a third
/// click starts afresh).
pub fn double_click(last: LastClick, row: usize, ms: u64) -> (bool, LastClick) {
    let double = last.is_some_and(|(at_row, at_ms)| {
        at_row == row && ms.saturating_sub(at_ms) <= DOUBLE_CLICK_MS
    });
    match double {
        true => (true, None),
        false => (false, Some((row, ms))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A screen of 100×30: the sidebar on the left, the request panes on the right.
    fn areas() -> Areas {
        Areas {
            sidebar: Rect::new(0, 0, 25, 30),
            method: Rect::new(27, 0, 5, 1),
            url: Rect::new(25, 0, 75, 3),
            params: Rect::new(25, 3, 37, 6),
            headers: Rect::new(62, 3, 38, 6),
            body: Rect::new(25, 9, 75, 8),
            response: Rect::new(25, 17, 75, 12),
        }
    }

    #[test]
    fn a_hit_names_the_pane_and_the_cell_inside_its_border() {
        let at = |x, y| hit(&areas(), Position::new(x, y));
        assert_eq!(at(1, 1), Some(Target::Row(0)));
        assert_eq!(at(5, 4), Some(Target::Row(3)));
        assert_eq!(at(0, 4), Some(Target::Pane(Focus::Sidebar, None)));
        assert_eq!(at(10, 0), Some(Target::Pane(Focus::Sidebar, None)));
        assert_eq!(at(28, 0), Some(Target::Method));
        assert_eq!(at(26, 1), Some(Target::Pane(Focus::UrlBar, Some((0, 0)))));
        assert_eq!(at(40, 0), Some(Target::Pane(Focus::UrlBar, None)));
        assert_eq!(
            at(30, 5),
            Some(Target::Pane(Focus::ParamsEditor, Some((4, 1))))
        );
        assert_eq!(
            at(63, 4),
            Some(Target::Pane(Focus::HeadersEditor, Some((0, 0))))
        );
        assert_eq!(
            at(27, 11),
            Some(Target::Pane(Focus::BodyEditor, Some((1, 1))))
        );
        assert_eq!(
            at(99, 20),
            Some(Target::Pane(Focus::Response, None)),
            "the right border"
        );
        assert_eq!(at(50, 29), None, "the status line under the panes");
    }

    #[test]
    fn nothing_is_hit_on_a_screen_not_drawn_yet() {
        assert_eq!(hit(&Areas::default(), Position::new(0, 0)), None);
    }

    #[test]
    fn a_click_runs_what_the_keys_run_there() {
        let editor = Target::Pane(Focus::BodyEditor, Some((3, 2)));
        let cases: &[(Target, bool, &[Do])] = &[
            (Target::Method, false, &[Do::Run(Action::CycleMethod)]),
            (
                Target::Row(4),
                false,
                &[Do::Focus(Focus::Sidebar), Do::Select(4)],
            ),
            (
                Target::Row(4),
                true,
                &[
                    Do::Focus(Focus::Sidebar),
                    Do::Select(4),
                    Do::Run(Action::Activate),
                ],
            ),
            (
                editor,
                false,
                &[Do::Focus(Focus::BodyEditor), Do::PlaceCursor(3, 2)],
            ),
            (
                Target::Pane(Focus::UrlBar, None),
                false,
                &[Do::Focus(Focus::UrlBar)],
            ),
            (
                Target::Pane(Focus::Response, Some((3, 2))),
                true,
                &[Do::Focus(Focus::Response)],
            ),
            (
                Target::Pane(Focus::Sidebar, None),
                true,
                &[Do::Focus(Focus::Sidebar)],
            ),
        ];
        for (target, double, plan_) in cases {
            assert_eq!(&plan(*target, Gesture::Click, *double), plan_, "{target:?}");
        }
    }

    #[test]
    fn the_wheel_moves_the_selection_and_scrolls_the_response_only() {
        let up = |target| plan(target, Gesture::ScrollUp, false);
        let down = |target| plan(target, Gesture::ScrollDown, false);
        assert_eq!(up(Target::Row(2)), [Do::Run(Action::SelectPrevious)]);
        assert_eq!(
            down(Target::Pane(Focus::Sidebar, None)),
            [Do::Run(Action::SelectNext)]
        );
        let response = Target::Pane(Focus::Response, Some((1, 1)));
        assert_eq!(up(response), [Do::Run(Action::ScrollUp)]);
        assert_eq!(down(response), [Do::Run(Action::ScrollDown)]);
        assert_eq!(down(Target::Method), []);
        assert_eq!(up(Target::Pane(Focus::BodyEditor, Some((0, 0)))), []);
    }

    #[test]
    fn two_clicks_on_a_row_in_time_are_a_double_click() {
        assert_eq!(double_click(None, 3, 1000), (false, Some((3, 1000))));
        assert_eq!(double_click(Some((3, 1000)), 3, 1500), (true, None));
        assert_eq!(
            double_click(Some((3, 1000)), 3, 1501),
            (false, Some((3, 1501))),
            "too slow"
        );
        assert_eq!(
            double_click(Some((3, 1000)), 4, 1100),
            (false, Some((4, 1100))),
            "another row"
        );
        assert_eq!(
            double_click(Some((3, 1000)), 3, 900),
            (true, None),
            "a clock that went back"
        );
    }

    fn any_gesture() -> impl Strategy<Value = Gesture> {
        prop_oneof![
            Just(Gesture::Click),
            Just(Gesture::ScrollUp),
            Just(Gesture::ScrollDown)
        ]
    }

    proptest! {
        /// A hit is inside the pane it names, and every cell of a drawn pane hits something.
        #[test]
        fn every_hit_lies_in_its_pane(x in 0u16..110, y in 0u16..35) {
            let areas = areas();
            let at = Position::new(x, y);
            let on_a_pane = panes(&areas).iter().any(|(_, area)| area.contains(at));
            match hit(&areas, at) {
                None => prop_assert!(!on_a_pane),
                Some(Target::Method) => prop_assert!(areas.method.contains(at)),
                Some(Target::Row(row)) => {
                    prop_assert!(areas.sidebar.contains(at));
                    prop_assert_eq!(usize::from(y - areas.sidebar.y - 1), row);
                }
                Some(Target::Pane(focus, cell)) => {
                    let area = panes(&areas).into_iter().find(|(f, _)| *f == focus).unwrap().1;
                    prop_assert!(area.contains(at));
                    if let Some((column, row)) = cell {
                        prop_assert_eq!((area.x + 1 + column, area.y + 1 + row), (x, y));
                    }
                }
            }
        }

        /// The mouse only ever runs actions a key runs, and focuses at most one pane, first.
        #[test]
        fn a_plan_focuses_first_and_once(x in 0u16..110, y in 0u16..35, gesture in any_gesture(), double: bool) {
            if let Some(target) = hit(&areas(), Position::new(x, y)) {
                let steps = plan(target, gesture, double);
                let focuses = steps.iter().filter(|s| matches!(s, Do::Focus(_))).count();
                prop_assert!(focuses <= 1);
                if focuses == 1 {
                    prop_assert!(matches!(steps[0], Do::Focus(_)));
                }
                if gesture != Gesture::Click {
                    prop_assert!(steps.len() <= 1);
                }
            }
        }

        /// A double click never follows another at once: a triple click is one double click.
        #[test]
        fn clicks_alternate_into_doubles(gaps in proptest::collection::vec(0u64..400, 1..20)) {
            let mut last = None;
            let mut ms = 0;
            let mut doubles = vec![];
            for gap in gaps {
                ms += gap;
                let (double, next) = double_click(last, 0, ms);
                doubles.push(double);
                last = next;
            }
            for pair in doubles.windows(2) {
                prop_assert!(!(pair[0] && pair[1]));
            }
            prop_assert!(!doubles[0]);
        }
    }
}
