//! Carries out a Vim [`Command`] on an editor's text.
//!
//! The grammar in [`crate::vim`] decides what a key does; this module does it with the
//! text area's own cursor moves, selections and edits, so each edit is one undo step.

use crate::line_search::Pos;
use crate::vim::{Command, Entry, Motion, Operator, Target};
use tui_textarea::{CursorMove, TextArea};

/// The text the last delete, change or yank took, and whether it was whole lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Register {
    pub text: String,
    pub linewise: bool,
}

/// What editing keeps between keys: the register, and what Visual mode is selecting.
#[derive(Debug, Clone, Default)]
pub struct Buffer {
    register: Register,
    selection: Option<Selection>,
    /// The search being typed after `/`.
    query: String,
    /// The last search, which `n` and `N` look for again.
    pattern: Option<String>,
}

impl Buffer {
    /// Forgets what Visual mode was selecting.
    pub fn unselect(&mut self) {
        self.selection = None;
    }

    /// Whether the selection's anchor still lies in `textarea`'s text. Other code can replace
    /// the text under a selection (the external editor, loading another request, formatting
    /// JSON), and an anchor past the new end would be sliced out of range.
    pub fn selection_fits(&self, textarea: &TextArea) -> bool {
        self.selection.is_none_or(
            |Selection {
                 anchor: (row, col), ..
             }| {
                textarea
                    .lines()
                    .get(row)
                    .is_some_and(|line| col <= line.chars().count())
            },
        )
    }

    /// The search being typed.
    pub fn query(&self) -> &str {
        &self.query
    }
}

/// A Visual-mode selection: from `anchor`, where it started, to the cursor.
#[derive(Debug, Clone, Copy)]
struct Selection {
    anchor: Pos,
    linewise: bool,
}

/// How much of the text between the cursor and where a motion goes an operator takes.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Kind {
    /// Up to the motion's end, not including it.
    Exclusive,
    /// Up to and including the character at the motion's end.
    Inclusive,
    /// The whole lines from the cursor's to the motion's end.
    Linewise,
}

/// Each motion's cursor move and the kind of text it covers for an operator, as Vim has them.
const MOTIONS: &[(Motion, CursorMove, Kind)] = &[
    (Motion::Left, CursorMove::Back, Kind::Exclusive),
    (Motion::Right, CursorMove::Forward, Kind::Exclusive),
    (Motion::Up, CursorMove::Up, Kind::Linewise),
    (Motion::Down, CursorMove::Down, Kind::Linewise),
    (
        Motion::WordForward,
        CursorMove::WordForward,
        Kind::Exclusive,
    ),
    (Motion::WordBack, CursorMove::WordBack, Kind::Exclusive),
    (Motion::WordEnd, CursorMove::WordEnd, Kind::Inclusive),
    (Motion::LineStart, CursorMove::Head, Kind::Exclusive),
    (Motion::LineEnd, CursorMove::End, Kind::Exclusive),
    (Motion::FirstLine, CursorMove::Jump(0, 0), Kind::Linewise),
    // Jumping past the last line lands on it.
    (
        Motion::LastLine,
        CursorMove::Jump(u16::MAX, 0),
        Kind::Linewise,
    ),
];

fn motion(m: Motion) -> (CursorMove, Kind) {
    if let Motion::Line(number) = m {
        let row = u16::try_from(number.saturating_sub(1)).unwrap_or(u16::MAX);
        return (CursorMove::Jump(row, 0), Kind::Linewise);
    }
    MOTIONS
        .iter()
        .find(|(each, _, _)| *each == m)
        .map(|(_, cursor_move, kind)| (*cursor_move, *kind))
        .expect("every motion is in MOTIONS")
}

/// Each way into Insert mode as cursor moves and edits, in order.
const ENTRIES: &[(Entry, &[Step])] = &[
    (Entry::Cursor, &[]),
    (Entry::LineStart, &[Step::Move(CursorMove::Head)]),
    (Entry::After, &[Step::Move(CursorMove::Forward)]),
    (Entry::LineEnd, &[Step::Move(CursorMove::End)]),
    (
        Entry::LineBelow,
        &[Step::Move(CursorMove::End), Step::Newline],
    ),
    (
        Entry::LineAbove,
        &[
            Step::Move(CursorMove::Head),
            Step::Newline,
            Step::Move(CursorMove::Up),
        ],
    ),
];

#[derive(Debug, Clone, Copy)]
enum Step {
    Move(CursorMove),
    Newline,
}

/// Carries out `command` on `textarea`, returning the text it put in the register, if any,
/// or why it could not be done.
pub fn run(
    textarea: &mut TextArea,
    buffer: &mut Buffer,
    command: Command,
) -> Result<Option<String>, String> {
    match command {
        Command::Search | Command::Query(_) | Command::Unquery => {
            type_query(&mut buffer.query, command);
            Ok(None)
        }
        Command::Find { backward, typed } => find(textarea, buffer, backward, typed).map(|()| None),
        command => Ok(take(textarea, buffer, command)),
    }
}

/// Edits the search being typed: `/` starts it empty.
fn type_query(query: &mut String, command: Command) {
    match command {
        Command::Query(c) => query.push(c),
        Command::Unquery => {
            query.pop();
        }
        _ => query.clear(),
    }
}

/// Moves the cursor to the next match of the search: the one just typed when `typed` and
/// it isn't empty, otherwise the last one.
fn find(
    textarea: &mut TextArea,
    buffer: &mut Buffer,
    backward: bool,
    typed: bool,
) -> Result<(), String> {
    if typed && !buffer.query.is_empty() {
        buffer.pattern = Some(std::mem::take(&mut buffer.query));
    }
    let pattern = buffer
        .pattern
        .as_deref()
        .ok_or("No search yet: type / and the text")?;
    let at = crate::line_search::find(textarea.lines(), textarea.cursor(), pattern, backward)
        .ok_or_else(|| format!("Not found: {pattern}"))?;
    jump(textarea, at);
    Ok(())
}

/// Carries out a command that edits the text, returning what it put in the register.
fn take(textarea: &mut TextArea, buffer: &mut Buffer, command: Command) -> Option<String> {
    let taken = match command {
        Command::Operate(op, Target::Selection { .. }, _) => {
            let selection = buffer.selection.take()?;
            textarea.cancel_selection();
            on_selection(textarea, op, selection)
        }
        Command::Operate(op, target, count) => operate(textarea, op, target, count),
        Command::DeleteChars(count) => delete_chars(textarea, count),
        Command::Paste { before, count } => {
            paste(textarea, &buffer.register, before, count);
            None
        }
        command => {
            select_or_edit(textarea, buffer, command);
            None
        }
    }?;
    buffer.register = taken;
    Some(buffer.register.text.clone())
}

/// Carries out a command that leaves the register alone, keeping any selection shown.
fn select_or_edit(textarea: &mut TextArea, buffer: &mut Buffer, command: Command) {
    match command {
        Command::Select { linewise } => {
            let anchor = buffer.selection.map_or(textarea.cursor(), |s| s.anchor);
            buffer.selection = Some(Selection { anchor, linewise });
        }
        Command::Unselect => buffer.selection = None,
        command => edit(textarea, command),
    }
    show(textarea, buffer.selection);
}

/// Shows `selection` with the cursor where it is. The text area highlights up to the
/// cursor, not including it; the cursor's own block marks its character, so the anchor's
/// character is what must be added when the cursor is before it.
fn show(textarea: &mut TextArea, selection: Option<Selection>) {
    textarea.cancel_selection();
    let Some(Selection { anchor, linewise }) = selection else {
        return;
    };
    let cursor = textarea.cursor();
    let start = match (linewise, cursor < anchor) {
        (false, false) => anchor,
        (false, true) => next_char(textarea, anchor),
        (true, false) => (anchor.0, 0),
        (true, true) => (anchor.0, line_len(textarea, anchor.0)),
    };
    jump(textarea, start);
    textarea.start_selection();
    jump(textarea, cursor);
}

/// Applies `op` to what `selection` covers: the characters from its anchor to the cursor,
/// both included, or the whole lines between them.
fn on_selection(textarea: &mut TextArea, op: Operator, selection: Selection) -> Option<Register> {
    let cursor = textarea.cursor();
    let (from, to) = (cursor.min(selection.anchor), cursor.max(selection.anchor));
    if selection.linewise {
        on_lines(textarea, op, from.0, to.0)
    } else {
        on_chars(textarea, op, from, next_char(textarea, to))
    }
}

/// Carries out a command that leaves the register alone.
fn edit(textarea: &mut TextArea, command: Command) {
    match command {
        Command::Move(m, count) => repeat(textarea, motion(m).0, count),
        Command::Enter(entry) => enter(textarea, entry),
        Command::StepBack => textarea.move_cursor(CursorMove::Back),
        Command::Undo => {
            textarea.undo();
        }
        Command::Redo => {
            textarea.redo();
        }
        _ => {}
    }
}

fn enter(textarea: &mut TextArea, entry: Entry) {
    let steps = ENTRIES
        .iter()
        .find(|(each, _)| *each == entry)
        .map_or(&[][..], |(_, steps)| steps);
    for step in steps {
        match step {
            Step::Move(cursor_move) => textarea.move_cursor(*cursor_move),
            Step::Newline => textarea.insert_newline(),
        }
    }
}

/// Applies `op` to the text `target` covers `count` times over.
fn operate(
    textarea: &mut TextArea,
    op: Operator,
    target: Target,
    count: usize,
) -> Option<Register> {
    let start = textarea.cursor();
    let kind = match target {
        Target::Lines => {
            let last = textarea.lines().len() - 1;
            let end = (start.0 + count - 1).min(last);
            return on_lines(textarea, op, start.0, end);
        }
        Target::Selection { .. } => return None,
        Target::Motion(m) => {
            let (cursor_move, kind) = motion(m);
            repeat(textarea, cursor_move, count);
            kind
        }
    };
    let end = textarea.cursor();
    let (from, to) = (start.min(end), start.max(end));
    match kind {
        Kind::Linewise => on_lines(textarea, op, from.0, to.0),
        Kind::Inclusive => on_chars(textarea, op, from, next_char(textarea, to)),
        Kind::Exclusive => on_chars(textarea, op, from, exclusive_end(textarea, from, to)),
    }
}

/// Moves the cursor `count` times, stopping early where it no longer moves.
fn repeat(textarea: &mut TextArea, cursor_move: CursorMove, count: usize) {
    for _ in 0..count {
        let before = textarea.cursor();
        textarea.move_cursor(cursor_move);
        if textarea.cursor() == before {
            return;
        }
    }
}

/// One past `pos`, kept within its line.
fn next_char(textarea: &TextArea, pos: Pos) -> Pos {
    (pos.0, (pos.1 + 1).min(line_len(textarea, pos.0)))
}

/// Where an exclusive motion's text ends: Vim's rule is that one ending at the start of a
/// later line ends at the end of the line before, so `dw` on a line's last word keeps the
/// line break.
fn exclusive_end(textarea: &TextArea, from: Pos, to: Pos) -> Pos {
    if to.0 > from.0 && to.1 == 0 {
        (to.0 - 1, line_len(textarea, to.0 - 1))
    } else {
        to
    }
}

fn line_len(textarea: &TextArea, row: usize) -> usize {
    textarea.lines()[row].chars().count()
}

/// Deletes `count` characters from the cursor on, never past the end of its line.
fn delete_chars(textarea: &mut TextArea, count: usize) -> Option<Register> {
    let (row, col) = textarea.cursor();
    let to = (row, (col + count).min(line_len(textarea, row)));
    on_chars(textarea, Operator::Delete, (row, col), to)
}

/// Applies `op` to the characters from `from` up to `to`; `None` when there are none.
fn on_chars(textarea: &mut TextArea, op: Operator, from: Pos, to: Pos) -> Option<Register> {
    jump(textarea, from);
    if from == to {
        return None;
    }
    select(textarea, from, to);
    match op {
        Operator::Yank => {
            textarea.copy();
            jump(textarea, from);
        }
        Operator::Delete | Operator::Change => {
            textarea.cut();
        }
    }
    Some(Register {
        text: textarea.yank_text(),
        linewise: false,
    })
}

/// Applies `op` to the whole lines `first` to `last`.
fn on_lines(textarea: &mut TextArea, op: Operator, first: usize, last: usize) -> Option<Register> {
    let text = textarea.lines()[first..=last].join("\n");
    match op {
        Operator::Yank => jump(textarea, (first, 0)),
        Operator::Change => {
            // The lines' text goes; one empty line stays to type in.
            select(textarea, (first, 0), (last, line_len(textarea, last)));
            textarea.cut();
        }
        Operator::Delete => delete_lines(textarea, first, last),
    }
    Some(Register {
        text,
        linewise: true,
    })
}

/// Deletes the lines `first` to `last` with their line breaks, leaving the cursor at the
/// start of the line that takes their place.
fn delete_lines(textarea: &mut TextArea, first: usize, last: usize) {
    let lines = textarea.lines().len();
    let (from, to, cursor) = if last + 1 < lines {
        ((first, 0), (last + 1, 0), first)
    } else if first > 0 {
        let above = first - 1;
        (
            (above, line_len(textarea, above)),
            (last, line_len(textarea, last)),
            above,
        )
    } else {
        ((0, 0), (last, line_len(textarea, last)), 0)
    };
    select(textarea, from, to);
    textarea.cut();
    jump(textarea, (cursor, 0));
}

/// Pastes the register `count` times, after the cursor or before it; whole lines go below
/// or above the cursor's line.
fn paste(textarea: &mut TextArea, register: &Register, before: bool, count: usize) {
    let text = vec![register.text.as_str(); count].join(if register.linewise { "\n" } else { "" });
    match (register.linewise, before) {
        (true, false) => paste_lines_below(textarea, &text),
        (true, true) => paste_lines_above(textarea, &text),
        (false, _) => paste_chars(textarea, &text, before),
    }
}

fn paste_lines_below(textarea: &mut TextArea, lines: &str) {
    let row = textarea.cursor().0;
    textarea.move_cursor(CursorMove::End);
    textarea.insert_str(format!("\n{lines}"));
    jump(textarea, (row + 1, 0));
}

fn paste_lines_above(textarea: &mut TextArea, lines: &str) {
    let row = textarea.cursor().0;
    textarea.move_cursor(CursorMove::Head);
    textarea.insert_str(format!("{lines}\n"));
    jump(textarea, (row, 0));
}

fn paste_chars(textarea: &mut TextArea, text: &str, before: bool) {
    if text.is_empty() {
        return;
    }
    let (row, col) = textarea.cursor();
    if !before && col < line_len(textarea, row) {
        textarea.move_cursor(CursorMove::Forward);
    }
    textarea.insert_str(text);
    // Vim leaves the cursor on the last character pasted.
    textarea.move_cursor(CursorMove::Back);
}

/// Selects from `from` up to `to`, leaving the cursor at `to`.
fn select(textarea: &mut TextArea, from: Pos, to: Pos) {
    textarea.cancel_selection();
    jump(textarea, from);
    textarea.start_selection();
    jump(textarea, to);
}

fn jump(textarea: &mut TextArea, (row, col): Pos) {
    let row = u16::try_from(row).unwrap_or(u16::MAX);
    let col = u16::try_from(col).unwrap_or(u16::MAX);
    textarea.move_cursor(CursorMove::Jump(row, col));
}

#[cfg(test)]
mod tests {
    use crate::vim::{Mode, Outcome, Vim, handle};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use proptest::prelude::*;
    use tui_textarea::{CursorMove, TextArea};

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn esc() -> KeyEvent {
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    }

    /// An editor holding `lines` with the cursor at `cursor`.
    fn editor(lines: &[&str], cursor: (u16, u16)) -> TextArea<'static> {
        let mut textarea = TextArea::new(lines.iter().map(|s| s.to_string()).collect());
        textarea.move_cursor(CursorMove::Jump(cursor.0, cursor.1));
        textarea
    }

    /// Presses `keys` in Normal mode, typing what Insert mode passes on; returns the last
    /// text yanked.
    fn press(textarea: &mut TextArea, vim: &mut Vim, keys: &str) -> Option<String> {
        let mut yanked = None;
        for c in keys.chars() {
            let event = if c == '\u{1b}' { esc() } else { key(c) };
            let outcome: Outcome = handle(textarea, vim, event);
            if outcome.typed {
                textarea.input(event);
            }
            yanked = outcome.yanked.or(yanked);
        }
        yanked
    }

    /// The lines and cursor after `keys` on `lines` from `cursor`.
    fn after(lines: &[&str], cursor: (u16, u16), keys: &str) -> (Vec<String>, (usize, usize)) {
        let mut textarea = editor(lines, cursor);
        press(&mut textarea, &mut Vim::default(), keys);
        (textarea.lines().to_vec(), textarea.cursor())
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn operators_take_the_text_their_motion_covers() {
        let line = ["foo bar baz"];
        for (keys, cursor, want, at) in [
            ("dw", (0, 4), "foo baz", 4),
            ("de", (0, 4), "foo  baz", 4),
            ("db", (0, 4), "bar baz", 0),
            ("d$", (0, 4), "foo ", 4),
            ("d0", (0, 4), "bar baz", 0),
            ("dl", (0, 0), "oo bar baz", 0),
            ("dh", (0, 4), "foobar baz", 3),
            ("x", (0, 0), "oo bar baz", 0),
        ] {
            assert_eq!(
                after(&line, cursor, keys),
                (strings(&[want]), (0, at)),
                "{keys}"
            );
        }
    }

    #[test]
    fn an_exclusive_motion_that_ends_on_the_next_line_keeps_the_line_break() {
        assert_eq!(
            after(&["foo bar", "baz"], (0, 4), "dw").0,
            strings(&["foo ", "baz"])
        );
        assert_eq!(after(&["ab", "cd"], (1, 0), "dh").0, strings(&["ab", "cd"]));
        assert_eq!(after(&["ab", "cd"], (0, 2), "x").0, strings(&["ab", "cd"]));
    }

    #[test]
    fn each_way_into_insert_mode_puts_the_cursor_where_vim_does() {
        let cases = [
            ("i", vec!["ab", "cd"], (0, 1)),
            ("a", vec!["ab", "cd"], (0, 2)),
            ("I", vec!["ab", "cd"], (0, 0)),
            ("A", vec!["ab", "cd"], (0, 2)),
            ("o", vec!["ab", "", "cd"], (1, 0)),
            ("O", vec!["", "ab", "cd"], (0, 0)),
        ];
        for (keys, lines, cursor) in cases {
            let mut textarea = editor(&["ab", "cd"], (0, 1));
            let mut vim = Vim::default();
            press(&mut textarea, &mut vim, keys);
            assert_eq!(vim.mode(), Mode::Insert, "{keys}");
            assert_eq!(textarea.lines(), &lines[..], "{keys}");
            assert_eq!(textarea.cursor(), cursor, "{keys}");
        }
    }

    #[test]
    fn ctrl_r_redoes_what_u_undid() {
        let mut textarea = editor(&["ab", "cd"], (0, 0));
        let mut vim = Vim::default();
        press(&mut textarea, &mut vim, "ddu");
        assert_eq!(textarea.lines(), ["ab", "cd"]);
        handle(
            &mut textarea,
            &mut vim,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        );
        assert_eq!(textarea.lines(), ["cd"]);
    }

    #[test]
    fn p_puts_characters_after_the_cursor_and_on_an_empty_line_at_its_start() {
        assert_eq!(after(&["abc"], (0, 0), "xp"), (strings(&["bac"]), (0, 1)));
        assert_eq!(after(&["abc"], (0, 2), "xp"), (strings(&["abc"]), (0, 2)));
        assert_eq!(
            after(&["ab", "", "c"], (0, 0), "yljp"),
            (strings(&["ab", "a", "c"]), (1, 0))
        );
    }

    #[test]
    fn a_selection_fits_while_its_anchor_is_in_the_text() {
        let textarea = editor(&["ab", ""], (0, 0));
        let fits = |anchor| {
            super::Buffer {
                selection: Some(super::Selection {
                    anchor,
                    linewise: false,
                }),
                ..super::Buffer::default()
            }
            .selection_fits(&textarea)
        };
        assert!(super::Buffer::default().selection_fits(&textarea));
        assert!(fits((0, 2)), "the end of a line");
        assert!(fits((1, 0)));
        assert!(!fits((0, 3)));
        assert!(!fits((2, 0)));
    }

    #[test]
    fn dd_deletes_whole_lines_wherever_they_are() {
        let lines = ["one", "two", "three"];
        assert_eq!(
            after(&lines, (1, 1), "dd"),
            (strings(&["one", "three"]), (1, 0))
        );
        assert_eq!(
            after(&lines, (2, 1), "dd"),
            (strings(&["one", "two"]), (1, 0))
        );
        assert_eq!(after(&["only"], (0, 1), "dd"), (strings(&[""]), (0, 0)));
        assert_eq!(after(&lines, (0, 0), "dj").0, strings(&["three"]));
        assert_eq!(after(&lines, (2, 0), "dk").0, strings(&["one"]));
    }

    #[test]
    fn change_leaves_insert_mode_where_the_text_was() {
        let mut textarea = editor(&["foo bar", "baz"], (0, 0));
        let mut vim = Vim::default();
        press(&mut textarea, &mut vim, "cwnew");
        assert_eq!(textarea.lines(), ["new bar", "baz"]);
        assert_eq!(vim.mode(), Mode::Insert);
        press(&mut textarea, &mut vim, "\u{1b}jccx");
        assert_eq!(textarea.lines(), ["new bar", "x"]);
    }

    #[test]
    fn a_yank_copies_without_changing_the_text_and_hands_it_out() {
        let mut textarea = editor(&["foo bar"], (0, 4));
        let mut vim = Vim::default();
        assert_eq!(press(&mut textarea, &mut vim, "yw"), Some("bar".into()));
        assert_eq!(textarea.lines(), ["foo bar"]);
        assert_eq!(textarea.cursor(), (0, 4));
        assert_eq!(press(&mut textarea, &mut vim, "0P"), None);
        assert_eq!(textarea.lines(), ["barfoo bar"]);
        assert_eq!(textarea.cursor(), (0, 2), "on the last character pasted");
        assert_eq!(press(&mut textarea, &mut vim, "$p"), None);
        assert_eq!(textarea.lines(), ["barfoo barbar"]);
    }

    #[test]
    fn whole_lines_paste_below_or_above() {
        let mut textarea = editor(&["one", "two"], (0, 1));
        let mut vim = Vim::default();
        assert_eq!(press(&mut textarea, &mut vim, "yy"), Some("one".into()));
        press(&mut textarea, &mut vim, "jp");
        assert_eq!(textarea.lines(), ["one", "two", "one"]);
        assert_eq!(textarea.cursor(), (2, 0));
        press(&mut textarea, &mut vim, "ggP");
        assert_eq!(textarea.lines(), ["one", "one", "two", "one"]);
        assert_eq!(textarea.cursor(), (0, 0));
    }

    #[test]
    fn nothing_to_take_leaves_the_register_as_it_was() {
        let mut textarea = editor(&["ab", ""], (0, 0));
        let mut vim = Vim::default();
        assert_eq!(press(&mut textarea, &mut vim, "yl"), Some("a".into()));
        assert_eq!(press(&mut textarea, &mut vim, "jx"), None);
        press(&mut textarea, &mut vim, "p");
        assert_eq!(textarea.lines(), ["ab", "a"]);
        let mut empty = editor(&["ab"], (0, 0));
        press(&mut empty, &mut Vim::default(), "p");
        assert_eq!(empty.lines(), ["ab"], "an empty register pastes nothing");
    }

    #[test]
    fn visual_mode_acts_on_the_characters_from_the_anchor_to_the_cursor_both_included() {
        assert_eq!(
            after(&["foo bar"], (0, 0), "vey"),
            (strings(&["foo bar"]), (0, 0))
        );
        assert_eq!(
            after(&["abc", "def"], (0, 1), "vjd"),
            (strings(&["af"]), (0, 1))
        );
        assert_eq!(after(&["abcd"], (0, 2), "vhd"), (strings(&["ad"]), (0, 1)));
        assert_eq!(after(&["abcd"], (0, 1), "vx"), (strings(&["acd"]), (0, 1)));
        assert_eq!(
            after(&["abcd"], (0, 0), "vlcX"),
            (strings(&["Xcd"]), (0, 1))
        );
        let mut textarea = editor(&["foo bar"], (0, 4));
        assert_eq!(
            press(&mut textarea, &mut Vim::default(), "v$y"),
            Some("bar".into())
        );
    }

    #[test]
    fn visual_line_mode_acts_on_whole_lines() {
        let lines = ["one", "two", "three"];
        assert_eq!(after(&lines, (2, 1), "Vkd"), (strings(&["one"]), (0, 0)));
        assert_eq!(after(&lines, (0, 2), "Vjc").0, strings(&["", "three"]));
        let mut textarea = editor(&lines, (1, 2));
        let mut vim = Vim::default();
        assert_eq!(press(&mut textarea, &mut vim, "Vy"), Some("two".into()));
        press(&mut textarea, &mut vim, "p");
        assert_eq!(textarea.lines(), ["one", "two", "two", "three"]);
        assert_eq!(
            after(&lines, (0, 0), "vjVd").0,
            strings(&["three"]),
            "v then V"
        );
    }

    #[test]
    fn the_selection_is_shown_with_the_cursor_left_where_it_is() {
        let shown = |lines: &[&str], at, keys| {
            let mut textarea = editor(lines, at);
            press(&mut textarea, &mut Vim::default(), keys);
            (textarea.selection_range(), textarea.cursor())
        };
        assert_eq!(
            shown(&["abcd"], (0, 0), "vl"),
            (Some(((0, 0), (0, 1))), (0, 1))
        );
        assert_eq!(
            shown(&["abcd"], (0, 2), "vhh"),
            (Some(((0, 0), (0, 3))), (0, 0)),
            "the anchor's character is included"
        );
        assert_eq!(
            shown(&["abc", "def"], (0, 1), "Vj"),
            (Some(((0, 0), (1, 1))), (1, 1))
        );
        assert_eq!(
            shown(&["abc", "def"], (1, 1), "Vk"),
            (Some(((0, 1), (1, 3))), (0, 1))
        );
        assert_eq!(
            shown(&["abcd"], (0, 1), "v"),
            (Some(((0, 1), (0, 1))), (0, 1)),
            "the cursor's block alone marks one character"
        );
        assert_eq!(shown(&["abcd"], (0, 0), "vl\u{1b}"), (None, (0, 1)));
        assert_eq!(shown(&["abcd"], (0, 0), "vlvl"), (None, (0, 2)));
    }

    /// The text from `from` to `to`, both included, as a plain scan over the lines: the spec
    /// for what Visual mode selects.
    fn between(lines: &[String], from: (usize, usize), to: (usize, usize)) -> String {
        let mut out = String::new();
        for (row, line) in lines.iter().enumerate().take(to.0 + 1).skip(from.0) {
            let chars: Vec<char> = line.chars().collect();
            let start = if row == from.0 { from.1 } else { 0 };
            let end = if row == to.0 {
                (to.1 + 1).min(chars.len())
            } else {
                chars.len()
            };
            out.extend(&chars[start.min(end)..end]);
            if row < to.0 {
                out.push('\n');
            }
        }
        out
    }

    /// Keys that only move the cursor, in Visual mode or out of it.
    fn motions() -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop::sample::select(vec!['h', 'j', 'k', 'l', 'w', 'b', 'e', '0', '$']),
            0..4,
        )
        .prop_map(|keys| keys.into_iter().collect())
    }

    /// Presses `keys`, Enter written as `\n`, returning the editor's cursor and Vim.
    fn searched(lines: &[&str], keys: &str) -> ((usize, usize), Vim, Option<String>) {
        let mut textarea = editor(lines, (0, 0));
        let mut vim = Vim::default();
        let mut error = None;
        for c in keys.chars() {
            let event = match c {
                '\n' => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                '\u{8}' => KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                '\u{1b}' => esc(),
                c => key(c),
            };
            error = handle(&mut textarea, &mut vim, event).error.or(error);
        }
        (textarea.cursor(), vim, error)
    }

    #[test]
    fn slash_finds_the_next_match_and_n_and_shift_n_go_on() {
        let text = ["foo bar", "a Foo", "foo"];
        assert_eq!(searched(&text, "/foo\n").0, (1, 2));
        assert_eq!(searched(&text, "/foo\nn").0, (2, 0));
        assert_eq!(searched(&text, "/foo\nnn").0, (0, 0), "wraps");
        assert_eq!(searched(&text, "/foo\nN").0, (0, 0));
        assert_eq!(
            searched(&text, "/Foo\nn").0,
            (1, 2),
            "a capital matches case"
        );
        assert_eq!(searched(&text, "/fox\u{8}o\n").0, (1, 2), "Backspace edits");
        assert_eq!(
            searched(&text, "/foo\n/\n").0,
            (2, 0),
            "an empty search repeats"
        );
    }

    #[test]
    fn the_search_shows_as_it_is_typed_and_esc_drops_it() {
        let (at, vim, _) = searched(&["foo"], "/fo");
        assert_eq!((at, vim.label()), ((0, 0), "/fo".into()));
        let (at, vim, error) = searched(&["a foo"], "/fo\u{1b}n");
        assert_eq!((at, vim.mode()), ((0, 0), Mode::Normal));
        assert_eq!(error.as_deref(), Some("No search yet: type / and the text"));
        assert_eq!(
            searched(&["foo"], "/foo\u{1b}/").1.label(),
            "/",
            "starts empty"
        );
    }

    #[test]
    fn a_search_that_finds_nothing_says_so_and_stays() {
        let (at, vim, error) = searched(&["foo", "bar"], "j/zz\n");
        assert_eq!(at, (1, 0));
        assert_eq!(vim.mode(), Mode::Normal);
        assert_eq!(error.as_deref(), Some("Not found: zz"));
    }

    #[test]
    fn counts_and_line_motions_edit_as_vim_does() {
        let lines = ["one", "two", "three", "four"];
        assert_eq!(after(&lines, (0, 1), "2j").1, (2, 1));
        assert_eq!(
            after(&lines, (0, 1), "99j").1,
            (3, 1),
            "stops at the last line"
        );
        assert_eq!(after(&lines, (2, 2), "gg").1, (0, 0));
        assert_eq!(after(&lines, (0, 2), "G").1, (3, 0));
        assert_eq!(after(&lines, (0, 2), "2G").1, (1, 0));
        assert_eq!(after(&lines, (0, 2), "3gg").1, (2, 0));
        assert_eq!(
            after(&lines, (0, 2), "99G").1,
            (3, 0),
            "past the end is the last"
        );
        assert_eq!(after(&lines, (1, 0), "dG").0, strings(&["one"]));
        assert_eq!(after(&lines, (2, 0), "dgg").0, strings(&["four"]));
        assert_eq!(after(&lines, (0, 0), "d2G").0, strings(&["three", "four"]));
        assert_eq!(after(&lines, (1, 0), "2dd").0, strings(&["one", "four"]));
        assert_eq!(after(&lines, (0, 0), "9dd").0, strings(&[""]));
        assert_eq!(after(&["abcdef"], (0, 1), "3x").0, strings(&["aef"]));
        assert_eq!(after(&["abcdef"], (0, 1), "2d2l").0, strings(&["af"]));
        assert_eq!(after(&["ab"], (0, 0), "yl3p").0, strings(&["aaaab"]));
        assert_eq!(
            after(&lines, (0, 0), "yy2p").0,
            strings(&["one", "one", "one", "two", "three", "four"])
        );
        assert_eq!(after(&["abcd"], (0, 0), "v2ld").0, strings(&["d"]));
        assert_eq!(after(&lines, (3, 0), "Vggd").0, strings(&[""]));
    }

    fn text() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec("[ab .]{0,6}", 1..5)
    }

    fn cursor() -> impl Strategy<Value = (u16, u16)> {
        (0u16..5, 0u16..7)
    }

    /// An operator's target: a motion key, or `=` for the operator doubled.
    fn target() -> impl Strategy<Value = char> {
        prop::sample::select(vec!['h', 'j', 'k', 'l', 'w', 'b', 'e', '0', '$', '='])
    }

    /// The keys that apply `op` to `target`.
    fn operation(op: char, target: char) -> String {
        match target {
            '=' => format!("{op}{op}"),
            motion => format!("{op}{motion}"),
        }
    }

    fn lines_of(text: &[String]) -> Vec<&str> {
        text.iter().map(String::as_str).collect()
    }

    proptest! {
        /// Undo takes back any delete or change whole.
        #[test]
        fn undo_takes_back_any_operation(
            text in text(),
            at in cursor(),
            op in prop::sample::select(vec!['d', 'c', 'y']),
            target in target(),
        ) {
            let op = operation(op, target);
            let mut textarea = editor(&lines_of(&text), at);
            let mut vim = Vim::default();
            press(&mut textarea, &mut vim, &op);
            if vim.mode() == Mode::Insert {
                press(&mut textarea, &mut vim, "\u{1b}");
            }
            if !op.starts_with('y') {
                press(&mut textarea, &mut vim, "u");
            }
            prop_assert_eq!(textarea.lines(), &text[..]);
        }

        /// Deleting characters, then pasting them before the cursor, gives the text back.
        #[test]
        fn a_charwise_delete_pasted_back_restores_the_text(
            text in text(),
            at in cursor(),
            motion in prop::sample::select(vec!['h', 'l', 'w', 'b', 'e', '0', '$']),
        ) {
            let mut textarea = editor(&lines_of(&text), at);
            let mut vim = Vim::default();
            if press(&mut textarea, &mut vim, &format!("d{motion}")).is_some() {
                press(&mut textarea, &mut vim, "P");
            }
            prop_assert_eq!(textarea.lines(), &text[..]);
        }

        /// Visual mode yanks exactly the characters from the anchor to the cursor.
        #[test]
        fn visual_mode_yanks_from_the_anchor_to_the_cursor(
            text in text(),
            at in cursor(),
            moves in motions(),
        ) {
            let mut textarea = editor(&lines_of(&text), at);
            let anchor = textarea.cursor();
            let mut vim = Vim::default();
            press(&mut textarea, &mut vim, &format!("v{moves}"));
            let cursor = textarea.cursor();
            let yanked = press(&mut textarea, &mut vim, "y");
            let spec = between(&text, anchor.min(cursor), anchor.max(cursor));
            prop_assert_eq!(yanked.unwrap_or_default(), spec);
            prop_assert_eq!(textarea.lines(), &text[..]);
            prop_assert_eq!(textarea.selection_range(), None);
        }

        /// Deleting a Visual selection, then pasting it before the cursor, gives the text back.
        #[test]
        fn a_visual_delete_pasted_back_restores_the_text(
            text in text(),
            at in cursor(),
            moves in motions(),
        ) {
            let mut textarea = editor(&lines_of(&text), at);
            let mut vim = Vim::default();
            if press(&mut textarea, &mut vim, &format!("v{moves}d")).is_some() {
                press(&mut textarea, &mut vim, "P");
            }
            prop_assert_eq!(textarea.lines(), &text[..]);
        }

        /// A count makes a motion as many times over, as pressing it that often does.
        #[test]
        fn a_counted_motion_is_the_motion_repeated(
            text in text(),
            at in cursor(),
            motion in prop::sample::select(vec!['h', 'j', 'k', 'l', 'w', 'b', 'e']),
            count in 1usize..6,
        ) {
            let counted = after(&lines_of(&text), at, &format!("{count}{motion}"));
            let repeated = after(&lines_of(&text), at, &motion.to_string().repeat(count));
            prop_assert_eq!(counted, repeated);
        }

        /// A count before `dd` deletes as many lines as pressing `dd` that often, while there
        /// are that many from the cursor down; past the end, Vim's count stops at the last.
        #[test]
        fn counted_dd_is_dd_repeated(text in text(), at in cursor(), count in 1usize..6) {
            let row = usize::from(at.0).min(text.len() - 1);
            prop_assume!(row + count <= text.len());
            let counted = after(&lines_of(&text), at, &format!("{count}dd"));
            let repeated = after(&lines_of(&text), at, &"dd".repeat(count));
            prop_assert_eq!(counted.0, repeated.0);
        }

        /// A yank changes no text and takes what the same delete would.
        #[test]
        fn a_yank_takes_what_a_delete_would(text in text(), at in cursor(), target in target()) {
            let mut yanking = editor(&lines_of(&text), at);
            let yanked = press(&mut yanking, &mut Vim::default(), &operation('y', target));
            prop_assert_eq!(yanking.lines(), &text[..]);
            let mut deleting = editor(&lines_of(&text), at);
            let deleted = press(&mut deleting, &mut Vim::default(), &operation('d', target));
            prop_assert_eq!(yanked, deleted);
        }
    }
}
