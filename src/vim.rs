//! Vim keys for the request editors.
//!
//! A key is read in two parts. [`step`] is the grammar: from the mode and any operator
//! waiting for its motion, it decides the next mode and the [`Command`] the key makes,
//! without looking at the text. [`crate::vim_edit::run`] carries the command out on the
//! editor's text. [`handle`] joins the two for one key.
//!
//! Deleting, changing and yanking fill one register, which `p` and `P` paste. Its text is
//! also handed back to the caller, to copy to the system clipboard.

use crate::vim_edit::{self, Buffer};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use tui_textarea::TextArea;

#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    /// Characters from where `v` was pressed to the cursor are selected.
    Visual,
    /// Whole lines from where `V` was pressed to the cursor's are selected.
    VisualLine,
    /// A search is being typed after `/`.
    Search,
}

/// A cursor motion, alone or as an operator's target.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Motion {
    Left,
    Down,
    Up,
    Right,
    WordForward,
    WordBack,
    WordEnd,
    LineStart,
    LineEnd,
    /// `gg`: the first line.
    FirstLine,
    /// `G`: the last line.
    LastLine,
    /// `gg` or `G` after a count: the line of that number, from 1.
    Line(usize),
}

/// What an operator does to the text it covers.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Operator {
    Delete,
    Change,
    Yank,
}

/// The text an operator covers: from the cursor to where a motion goes, or whole lines.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Target {
    Motion(Motion),
    Lines,
    /// What Visual mode selected, characters or whole lines.
    Selection {
        linewise: bool,
    },
}

/// Where Insert mode starts, as `i I a A o O` choose it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Entry {
    Cursor,
    LineStart,
    After,
    LineEnd,
    LineBelow,
    LineAbove,
}

/// What one key does to the editor.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Command {
    /// Nothing yet: the key is taken, and more keys may follow.
    Wait,
    /// Insert mode: the editor types the key as it would without Vim.
    Type,
    /// Esc in Normal mode with nothing pending: the key leaves the editor.
    Leave,
    /// Esc from Insert mode: the cursor steps back onto the last character typed.
    StepBack,
    Move(Motion, usize),
    Operate(Operator, Target, usize),
    Enter(Entry),
    DeleteChars(usize),
    Paste {
        before: bool,
        count: usize,
    },
    Undo,
    Redo,
    /// Start selecting from the cursor, or switch what is selected to characters or lines.
    Select {
        linewise: bool,
    },
    /// Stop selecting.
    Unselect,
    /// Start typing a search.
    Search,
    /// Add a character to the search being typed.
    Query(char),
    /// Take the last character off the search being typed.
    Unquery,
    /// Go to the next match of a search, or the one before with `backward`: the search just
    /// typed when `typed`, otherwise the last one.
    Find {
        backward: bool,
        typed: bool,
    },
}

/// What makes the mode change. Only the moves in [`TRANSITIONS`] exist.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Trigger {
    /// `i I a A o O`.
    Insert,
    /// `c` with its target.
    Change,
    Escape,
    /// `v`.
    Visual,
    /// `V`.
    VisualLine,
    /// `d`, `y` or `x` on what Visual mode selected.
    Operated,
    /// `/`.
    Search,
    /// Enter on a search being typed.
    Submit,
}

use Mode::{Insert, Normal, Search, Visual, VisualLine};

/// Every mode change: from a mode, on a trigger, to a mode.
pub const TRANSITIONS: &[(Mode, Trigger, Mode)] = &[
    (Normal, Trigger::Insert, Insert),
    (Normal, Trigger::Change, Insert),
    (Insert, Trigger::Escape, Normal),
    (Normal, Trigger::Visual, Visual),
    (Normal, Trigger::VisualLine, VisualLine),
    (Visual, Trigger::Visual, Normal),
    (Visual, Trigger::VisualLine, VisualLine),
    (VisualLine, Trigger::VisualLine, Normal),
    (VisualLine, Trigger::Visual, Visual),
    (Visual, Trigger::Escape, Normal),
    (VisualLine, Trigger::Escape, Normal),
    (Visual, Trigger::Operated, Normal),
    (VisualLine, Trigger::Operated, Normal),
    (Visual, Trigger::Change, Insert),
    (VisualLine, Trigger::Change, Insert),
    (Normal, Trigger::Search, Search),
    (Search, Trigger::Submit, Normal),
    (Search, Trigger::Escape, Normal),
];

/// The mode `trigger` leads to from `mode`; `None` if the table has no such move.
pub fn transition(mode: Mode, trigger: Trigger) -> Option<Mode> {
    TRANSITIONS
        .iter()
        .find(|(from, on, _)| *from == mode && *on == trigger)
        .map(|(_, _, to)| *to)
}

/// The largest count read. More digits keep it there, so `99999999p` cannot paste text
/// without end.
const MAX_COUNT: usize = 9_999;

/// The grammar's state: the mode, and what is pending: a count, an operator waiting for its
/// motion with the count typed before it, and a `g` waiting for its second key.
#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
pub struct Keys {
    pub mode: Mode,
    operator: Option<Operator>,
    count: Option<usize>,
    operator_count: Option<usize>,
    g: bool,
}

impl Keys {
    /// The same mode with nothing pending.
    fn cleared(self) -> Self {
        Keys {
            mode: self.mode,
            ..Keys::default()
        }
    }

    fn pending(self) -> bool {
        self != self.cleared()
    }

    /// Whether a count was typed, before the operator or after it.
    fn counted(self) -> bool {
        self.count.is_some() || self.operator_count.is_some()
    }

    /// The counts typed before the operator and after it, multiplied, as Vim reads `2d3w`.
    fn total(self) -> usize {
        let count = self.count.unwrap_or(1) * self.operator_count.unwrap_or(1);
        count.min(MAX_COUNT)
    }
}

/// What a key means in Normal mode, before any operator pending is taken into account.
#[derive(Debug, Clone, Copy)]
enum Meaning {
    Motion(Motion),
    Operator(Operator),
    Do(Command, Option<Trigger>),
}

use Meaning::Do;

/// Normal-mode keys without Ctrl. Keys not listed are taken and do nothing.
const NORMAL_KEYS: &[(char, Meaning)] = &[
    ('h', Meaning::Motion(Motion::Left)),
    ('j', Meaning::Motion(Motion::Down)),
    ('k', Meaning::Motion(Motion::Up)),
    ('l', Meaning::Motion(Motion::Right)),
    ('w', Meaning::Motion(Motion::WordForward)),
    ('b', Meaning::Motion(Motion::WordBack)),
    ('e', Meaning::Motion(Motion::WordEnd)),
    ('0', Meaning::Motion(Motion::LineStart)),
    ('$', Meaning::Motion(Motion::LineEnd)),
    ('G', Meaning::Motion(Motion::LastLine)),
    ('d', Meaning::Operator(Operator::Delete)),
    ('c', Meaning::Operator(Operator::Change)),
    ('y', Meaning::Operator(Operator::Yank)),
    (
        'i',
        Do(Command::Enter(Entry::Cursor), Some(Trigger::Insert)),
    ),
    (
        'I',
        Do(Command::Enter(Entry::LineStart), Some(Trigger::Insert)),
    ),
    ('a', Do(Command::Enter(Entry::After), Some(Trigger::Insert))),
    (
        'A',
        Do(Command::Enter(Entry::LineEnd), Some(Trigger::Insert)),
    ),
    (
        'o',
        Do(Command::Enter(Entry::LineBelow), Some(Trigger::Insert)),
    ),
    (
        'O',
        Do(Command::Enter(Entry::LineAbove), Some(Trigger::Insert)),
    ),
    ('x', Do(Command::DeleteChars(1), None)),
    (
        'p',
        Do(
            Command::Paste {
                before: false,
                count: 1,
            },
            None,
        ),
    ),
    (
        'P',
        Do(
            Command::Paste {
                before: true,
                count: 1,
            },
            None,
        ),
    ),
    ('u', Do(Command::Undo, None)),
    (
        'v',
        Do(Command::Select { linewise: false }, Some(Trigger::Visual)),
    ),
    (
        'V',
        Do(
            Command::Select { linewise: true },
            Some(Trigger::VisualLine),
        ),
    ),
    ('/', Do(Command::Search, Some(Trigger::Search))),
    (
        'n',
        Do(
            Command::Find {
                backward: false,
                typed: false,
            },
            None,
        ),
    ),
    (
        'N',
        Do(
            Command::Find {
                backward: true,
                typed: false,
            },
            None,
        ),
    ),
];

/// Normal-mode keys with Ctrl.
const CTRL_KEYS: &[(char, Meaning)] = &[('r', Do(Command::Redo, None))];

/// What `key` means in Normal mode; `None` for a key that does nothing.
fn meaning(key: KeyEvent) -> Option<Meaning> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let table = if key.modifiers.contains(KeyModifiers::CONTROL) {
        CTRL_KEYS
    } else {
        NORMAL_KEYS
    };
    table.iter().find(|(k, _)| *k == c).map(|(_, m)| *m)
}

/// What `key` does in state `keys`: the state it leaves Vim in, with the command to carry out.
pub fn step(keys: Keys, key: KeyEvent) -> (Keys, Command) {
    match keys.mode {
        Insert if key.code == KeyCode::Esc => (enter(keys, Trigger::Escape), Command::StepBack),
        Insert => (keys, Command::Type),
        Normal => normal(keys, key),
        Visual | VisualLine => visual(keys, key),
        Search => search(keys, key),
    }
}

/// A key while a search is typed: characters and Backspace edit it, Enter goes to its next
/// match, Esc drops it.
fn search(keys: Keys, key: KeyEvent) -> (Keys, Command) {
    let submit = Command::Find {
        backward: false,
        typed: true,
    };
    match key.code {
        KeyCode::Esc => (enter(keys, Trigger::Escape), Command::Wait),
        KeyCode::Enter => (enter(keys, Trigger::Submit), submit),
        KeyCode::Backspace => (keys, Command::Unquery),
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            (keys, Command::Query(c))
        }
        _ => (keys, Command::Wait),
    }
}

/// A key in Visual mode: motions move the cursor, extending the selection; an operator, or
/// `x` for `d`, acts on the selection; `v` and `V` switch what is selected or stop selecting.
fn visual(keys: Keys, key: KeyEvent) -> (Keys, Command) {
    if let Some(keys) = prefix(keys, key) {
        return (keys, Command::Wait);
    }
    let linewise = keys.mode == VisualLine;
    match (key.code, meaning_after(keys, key)) {
        (KeyCode::Esc, _) => (enter(keys, Trigger::Escape), Command::Unselect),
        (_, Some(Meaning::Motion(motion))) => {
            let (motion, count) = counted(keys, motion);
            (keys.cleared(), Command::Move(motion, count))
        }
        (_, Some(Meaning::Operator(op))) => on_selection(keys, op, linewise),
        (_, Some(Do(Command::DeleteChars(_), _))) => on_selection(keys, Operator::Delete, linewise),
        (_, Some(Do(Command::Select { .. }, Some(trigger)))) => switch(keys, trigger),
        _ => (keys, Command::Wait),
    }
}

/// `v` or `V` in Visual mode: the same key stops selecting, the other switches to it.
fn switch(keys: Keys, trigger: Trigger) -> (Keys, Command) {
    let keys = enter(keys, trigger);
    let command = match keys.mode {
        Normal => Command::Unselect,
        mode => Command::Select {
            linewise: mode == VisualLine,
        },
    };
    (keys, command)
}

fn on_selection(keys: Keys, op: Operator, linewise: bool) -> (Keys, Command) {
    let trigger = match op {
        Operator::Change => Trigger::Change,
        _ => Trigger::Operated,
    };
    (
        enter(keys, trigger),
        Command::Operate(op, Target::Selection { linewise }, 1),
    )
}

/// `keys` moved to the mode `trigger` leads to, with nothing pending.
fn enter(keys: Keys, trigger: Trigger) -> Keys {
    Keys {
        mode: transition(keys.mode, trigger).unwrap_or(keys.mode),
        ..keys.cleared()
    }
}

/// A count digit, or the first `g` of `gg`, which wait for the keys after them; `None` for
/// any other key.
fn prefix(keys: Keys, key: KeyEvent) -> Option<Keys> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    if keys.g || key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    // A leading 0 is the motion to the line's start, not a count.
    match (c, c.to_digit(10), keys.count) {
        ('g', _, _) => Some(Keys { g: true, ..keys }),
        ('0', _, None) | (_, None, _) => None,
        (_, Some(digit), count) => Some(Keys {
            count: Some((count.unwrap_or(0) * 10 + digit as usize).min(MAX_COUNT)),
            ..keys
        }),
    }
}

/// What `key` means after any `g` pending: after `g`, only another `g` means anything.
fn meaning_after(keys: Keys, key: KeyEvent) -> Option<Meaning> {
    match (keys.g, key.code) {
        (false, _) => meaning(key),
        (true, KeyCode::Char('g')) => Some(Meaning::Motion(Motion::FirstLine)),
        (true, _) => None,
    }
}

/// `motion` and how many times to make it, from the count typed: `gg` and `G` go to the
/// line a count numbers instead of repeating.
fn counted(keys: Keys, motion: Motion) -> (Motion, usize) {
    match motion {
        Motion::FirstLine | Motion::LastLine if keys.counted() => (Motion::Line(keys.total()), 1),
        _ => (motion, keys.total()),
    }
}

/// `command` repeated as a count asks; commands not listed here take no count.
fn repeated(command: Command, count: usize) -> Command {
    match command {
        Command::DeleteChars(_) => Command::DeleteChars(count),
        Command::Paste { before, .. } => Command::Paste { before, count },
        command => command,
    }
}

fn normal(keys: Keys, key: KeyEvent) -> (Keys, Command) {
    if let Some(keys) = prefix(keys, key) {
        return (keys, Command::Wait);
    }
    match (key.code, meaning_after(keys, key)) {
        (KeyCode::Esc, _) => escape(keys),
        (_, Some(meaning)) => read(keys, meaning),
        (_, None) => (keys.cleared(), Command::Wait),
    }
}

/// Esc cancels whatever is pending; with nothing pending, it leaves the editor.
fn escape(keys: Keys) -> (Keys, Command) {
    let command = if keys.pending() {
        Command::Wait
    } else {
        Command::Leave
    };
    (keys.cleared(), command)
}

/// The command a Normal-mode key's `meaning` makes, given any operator pending.
fn read(keys: Keys, meaning: Meaning) -> (Keys, Command) {
    let cleared = keys.cleared();
    match (meaning, keys.operator) {
        (Meaning::Motion(motion), None) => {
            let (motion, count) = counted(keys, motion);
            (cleared, Command::Move(motion, count))
        }
        (Meaning::Motion(motion), Some(op)) => {
            let (motion, count) = counted(keys, motion);
            operate(cleared, op, Target::Motion(motion), count)
        }
        (Meaning::Operator(op), None) => (
            Keys {
                operator: Some(op),
                operator_count: keys.count,
                ..cleared
            },
            Command::Wait,
        ),
        (Meaning::Operator(op), Some(pending)) if op == pending => {
            operate(cleared, op, Target::Lines, keys.total())
        }
        (Do(command, Some(trigger)), None) => (enter(keys, trigger), command),
        (Do(command, None), None) => (cleared, repeated(command, keys.total())),
        _ => (cleared, Command::Wait),
    }
}

/// Applies `op` to `target`. `cw` changes to the end of the word, as `ce` does, the way Vim
/// reads it.
fn operate(keys: Keys, op: Operator, target: Target, count: usize) -> (Keys, Command) {
    let target = match (op, target) {
        (Operator::Change, Target::Motion(Motion::WordForward)) => Target::Motion(Motion::WordEnd),
        _ => target,
    };
    let keys = match op {
        Operator::Change => enter(keys, Trigger::Change),
        _ => keys,
    };
    (keys, Command::Operate(op, target, count))
}

/// Vim's state in an editor: the grammar's and the editing's.
#[derive(Debug, Clone, Default)]
pub struct Vim {
    pub keys: Keys,
    buffer: Buffer,
}

impl Vim {
    pub fn mode(&self) -> Mode {
        self.keys.mode
    }

    /// Back to Normal mode with nothing pending or selected; the register is kept.
    pub fn reset(&mut self) {
        self.keys = Keys::default();
        self.buffer.unselect();
    }

    /// The mode as the editor's title shows it.
    pub fn label(&self) -> String {
        match self.keys.mode {
            Normal => "NORMAL",
            Insert => "INSERT",
            Visual => "VISUAL",
            VisualLine => "VISUAL LINE",
            Search => return format!("/{}", self.buffer.query()),
        }
        .to_string()
    }
}

/// What one key did, for the caller to finish.
#[derive(Debug, PartialEq, Eq, Default)]
pub struct Outcome {
    /// The editor should type the key itself.
    pub typed: bool,
    /// The key leaves the editor.
    pub leave: bool,
    /// Text put in the register, to copy to the system clipboard.
    pub yanked: Option<String>,
    /// Why the key did nothing, to tell the user.
    pub error: Option<String>,
}

/// Carries out on `textarea` what `key` means to Vim.
pub fn handle(textarea: &mut TextArea, vim: &mut Vim, key: KeyEvent) -> Outcome {
    // A selection over text that has since been replaced selects nothing that is there.
    if !vim.buffer.selection_fits(textarea) {
        vim.reset();
    }
    let (keys, command) = step(vim.keys, key);
    vim.keys = keys;
    match command {
        Command::Type => Outcome {
            typed: true,
            ..Outcome::default()
        },
        Command::Leave => Outcome {
            leave: true,
            ..Outcome::default()
        },
        command => match vim_edit::run(textarea, &mut vim.buffer, command) {
            Ok(yanked) => Outcome {
                yanked,
                ..Outcome::default()
            },
            Err(error) => Outcome {
                error: Some(error),
                ..Outcome::default()
            },
        },
    }
}

/// Helper to update the cursor block style based on Vim mode
pub fn apply_vim_style(textarea: &mut TextArea, is_active: bool, mode: Mode) {
    let modifier = match (is_active, mode) {
        (true, Insert) => Modifier::UNDERLINED,
        _ => Modifier::REVERSED,
    };
    textarea.set_cursor_style(Style::default().add_modifier(modifier));
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn press(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// The commands `typed` makes from Normal mode, one per key.
    fn commands(typed: &str) -> Vec<Command> {
        let mut keys = Keys::default();
        typed
            .chars()
            .map(|c| {
                let (next, command) = step(keys, press(c));
                keys = next;
                command
            })
            .collect()
    }

    #[test]
    fn the_transition_table_is_the_requirements_list() {
        // The moves the issue and Vim allow, written out independently of the table.
        let allowed = [
            ("Normal", "Insert", "Insert"),
            ("Normal", "Change", "Insert"),
            ("Insert", "Escape", "Normal"),
            ("Normal", "Visual", "Visual"),
            ("Normal", "VisualLine", "VisualLine"),
            ("Visual", "Visual", "Normal"),
            ("Visual", "VisualLine", "VisualLine"),
            ("VisualLine", "VisualLine", "Normal"),
            ("VisualLine", "Visual", "Visual"),
            ("Visual", "Escape", "Normal"),
            ("VisualLine", "Escape", "Normal"),
            ("Visual", "Operated", "Normal"),
            ("VisualLine", "Operated", "Normal"),
            ("Visual", "Change", "Insert"),
            ("VisualLine", "Change", "Insert"),
            ("Normal", "Search", "Search"),
            ("Search", "Submit", "Normal"),
            ("Search", "Escape", "Normal"),
        ];
        let table: Vec<(String, String, String)> = TRANSITIONS
            .iter()
            .map(|(a, t, b)| (format!("{a:?}"), format!("{t:?}"), format!("{b:?}")))
            .collect();
        let allowed: Vec<(String, String, String)> = allowed
            .iter()
            .map(|(a, t, b)| (a.to_string(), t.to_string(), b.to_string()))
            .collect();
        assert_eq!(table, allowed);
        assert_eq!(transition(Insert, Trigger::Insert), None);
    }

    #[test]
    fn an_operator_waits_for_its_motion_or_itself() {
        assert_eq!(
            commands("dw"),
            [
                Command::Wait,
                Command::Operate(Operator::Delete, Target::Motion(Motion::WordForward), 1)
            ]
        );
        assert_eq!(
            commands("yy")[1],
            Command::Operate(Operator::Yank, Target::Lines, 1)
        );
        assert_eq!(
            commands("ye")[1],
            Command::Operate(Operator::Yank, Target::Motion(Motion::WordEnd), 1)
        );
        assert_eq!(
            commands("dyw"),
            [
                Command::Wait,
                Command::Wait,
                Command::Move(Motion::WordForward, 1)
            ],
            "another operator cancels the first"
        );
        assert_eq!(
            commands("dzx")[1..],
            [Command::Wait, Command::DeleteChars(1)]
        );
    }

    #[test]
    fn cw_changes_to_the_end_of_the_word_and_enters_insert_mode() {
        let (keys, _) = step(Keys::default(), press('c'));
        let (keys, command) = step(keys, press('w'));
        assert_eq!(
            command,
            Command::Operate(Operator::Change, Target::Motion(Motion::WordEnd), 1)
        );
        assert_eq!(keys.mode, Insert);
        let (keys, command) = step(step(Keys::default(), press('c')).0, press('c'));
        assert_eq!(
            command,
            Command::Operate(Operator::Change, Target::Lines, 1)
        );
        assert_eq!(keys.mode, Insert);
    }

    #[test]
    fn esc_cancels_a_pending_operator_before_it_leaves() {
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let (keys, _) = step(Keys::default(), press('d'));
        let (keys, command) = step(keys, esc);
        assert_eq!(command, Command::Wait);
        assert_eq!(step(keys, esc).1, Command::Leave);
        let (keys, _) = step(Keys::default(), press('i'));
        assert_eq!(step(keys, press('d')), (keys, Command::Type));
        assert_eq!(step(keys, esc), (Keys::default(), Command::StepBack));
    }

    #[test]
    fn ctrl_r_redoes_and_plain_r_does_nothing() {
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(step(Keys::default(), ctrl_r).1, Command::Redo);
        assert_eq!(step(Keys::default(), press('r')).1, Command::Wait);
    }

    /// The state and command after each of `typed`, from Normal mode.
    fn states(typed: &str) -> Vec<(Mode, Command)> {
        let mut keys = Keys::default();
        typed
            .chars()
            .map(|c| {
                let event = match c {
                    '\u{1b}' => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                    c => press(c),
                };
                let (next, command) = step(keys, event);
                keys = next;
                (keys.mode, command)
            })
            .collect()
    }

    #[test]
    fn v_selects_characters_and_an_operator_acts_on_them() {
        let chars = Target::Selection { linewise: false };
        assert_eq!(
            states("vjd"),
            [
                (Visual, Command::Select { linewise: false }),
                (Visual, Command::Move(Motion::Down, 1)),
                (Normal, Command::Operate(Operator::Delete, chars, 1)),
            ]
        );
        assert_eq!(
            states("vx")[1],
            (Normal, Command::Operate(Operator::Delete, chars, 1))
        );
        assert_eq!(
            states("vy")[1],
            (Normal, Command::Operate(Operator::Yank, chars, 1))
        );
        assert_eq!(
            states("vc")[1],
            (Insert, Command::Operate(Operator::Change, chars, 1))
        );
        assert_eq!(
            states("vi")[1],
            (Visual, Command::Wait),
            "i inserts nothing here"
        );
    }

    #[test]
    fn v_and_v_switch_or_stop_selecting_and_esc_stops() {
        let lines = Target::Selection { linewise: true };
        assert_eq!(
            states("VvVV"),
            [
                (VisualLine, Command::Select { linewise: true }),
                (Visual, Command::Select { linewise: false }),
                (VisualLine, Command::Select { linewise: true }),
                (Normal, Command::Unselect),
            ]
        );
        assert_eq!(states("vv")[1], (Normal, Command::Unselect));
        assert_eq!(states("v\u{1b}")[1], (Normal, Command::Unselect));
        assert_eq!(states("v\u{1b}\u{1b}")[2], (Normal, Command::Leave));
        assert_eq!(
            states("Vd")[1],
            (Normal, Command::Operate(Operator::Delete, lines, 1))
        );
    }

    #[test]
    fn slash_types_a_search_until_enter_or_esc() {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        let (keys, command) = step(Keys::default(), press('/'));
        assert_eq!((keys.mode, command), (Search, Command::Search));
        assert_eq!(step(keys, press('d')), (keys, Command::Query('d')));
        assert_eq!(step(keys, press('/')), (keys, Command::Query('/')));
        assert_eq!(step(keys, backspace), (keys, Command::Unquery));
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(step(keys, ctrl_a), (keys, Command::Wait));
        let typed = Command::Find {
            backward: false,
            typed: true,
        };
        assert_eq!(step(keys, enter), (Keys::default(), typed));
        assert_eq!(states("/\u{1b}")[1], (Normal, Command::Wait));
        let again = |backward| Command::Find {
            backward,
            typed: false,
        };
        assert_eq!(
            states("nN"),
            [(Normal, again(false)), (Normal, again(true))]
        );
    }

    #[test]
    fn a_count_repeats_a_motion_an_operator_x_or_p() {
        let last = |typed: &str| *commands(typed).last().unwrap();
        assert_eq!(last("3j"), Command::Move(Motion::Down, 3));
        assert_eq!(last("12l"), Command::Move(Motion::Right, 12));
        assert_eq!(last("10"), Command::Wait, "0 after a digit is a digit");
        assert_eq!(last("0"), Command::Move(Motion::LineStart, 1));
        let words = |n| Command::Operate(Operator::Delete, Target::Motion(Motion::WordForward), n);
        assert_eq!(last("2d3w"), words(6), "the counts multiply");
        assert_eq!(last("d3w"), words(3));
        assert_eq!(last("3dw"), words(3));
        assert_eq!(
            last("3dd"),
            Command::Operate(Operator::Delete, Target::Lines, 3)
        );
        assert_eq!(last("4x"), Command::DeleteChars(4));
        assert_eq!(
            last("2P"),
            Command::Paste {
                before: true,
                count: 2
            }
        );
        assert_eq!(last("3i"), Command::Enter(Entry::Cursor), "no count for i");
        assert_eq!(last("99999999x"), Command::DeleteChars(MAX_COUNT));
        assert_eq!(last("99d999w"), words(MAX_COUNT));
        assert_eq!(commands("3j")[0], Command::Wait);
    }

    #[test]
    fn gg_and_shift_g_go_to_the_first_last_or_numbered_line() {
        let last = |typed: &str| *commands(typed).last().unwrap();
        assert_eq!(
            commands("gg"),
            [Command::Wait, Command::Move(Motion::FirstLine, 1)]
        );
        assert_eq!(last("G"), Command::Move(Motion::LastLine, 1));
        assert_eq!(last("5G"), Command::Move(Motion::Line(5), 1));
        assert_eq!(last("5gg"), Command::Move(Motion::Line(5), 1));
        assert_eq!(
            last("dG"),
            Command::Operate(Operator::Delete, Target::Motion(Motion::LastLine), 1)
        );
        assert_eq!(
            last("2d3G"),
            Command::Operate(Operator::Delete, Target::Motion(Motion::Line(6)), 1)
        );
        assert_eq!(
            commands("gxx")[1..],
            [Command::Wait, Command::DeleteChars(1)]
        );
        assert_eq!(
            states("vgg")[2],
            (Visual, Command::Move(Motion::FirstLine, 1))
        );
        assert_eq!(states("v2l")[2], (Visual, Command::Move(Motion::Right, 2)));
    }

    #[test]
    fn esc_drops_a_count_or_g_before_it_leaves() {
        assert_eq!(states("3\u{1b}")[1], (Normal, Command::Wait));
        assert_eq!(
            states("g\u{1b}\u{1b}")[1..],
            [(Normal, Command::Wait), (Normal, Command::Leave)]
        );
    }

    #[test]
    fn the_label_names_the_mode() {
        let mut vim = Vim::default();
        let labels: Vec<String> = [Normal, Insert, Visual, VisualLine, Search]
            .into_iter()
            .map(|mode| {
                vim.keys.mode = mode;
                vim.label()
            })
            .collect();
        assert_eq!(labels, ["NORMAL", "INSERT", "VISUAL", "VISUAL LINE", "/"]);
    }

    fn any_key() -> impl Strategy<Value = KeyEvent> {
        prop_oneof![
            proptest::char::range(' ', '~').prop_map(press),
            Just(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Just(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Just(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
        ]
    }

    proptest! {
        /// Every mode change on any key sequence is a move in the table.
        #[test]
        fn every_mode_change_is_in_the_table(keys in prop::collection::vec(any_key(), 0..40)) {
            let mut state = Keys::default();
            for key in keys {
                let (next, _) = step(state, key);
                if next.mode != state.mode {
                    let listed = TRANSITIONS
                        .iter()
                        .any(|(from, _, to)| *from == state.mode && *to == next.mode);
                    prop_assert!(listed, "{:?} -> {:?} on {:?}", state.mode, next.mode, key);
                }
                state = next;
            }
        }
    }

    #[test]
    fn test_apply_vim_style() {
        let mut textarea = TextArea::default();
        for (active, mode, modifier) in [
            (true, Normal, Modifier::REVERSED),
            (true, Insert, Modifier::UNDERLINED),
            (false, Normal, Modifier::REVERSED),
            (false, Insert, Modifier::REVERSED),
        ] {
            apply_vim_style(&mut textarea, active, mode);
            assert_eq!(
                textarea.cursor_style(),
                Style::default().add_modifier(modifier)
            );
        }
    }
}
