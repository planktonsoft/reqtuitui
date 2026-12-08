//! Vim keys for the request editors.
//!
//! A key is read in two parts. [`step`] is the grammar: from the mode and any operator
//! waiting for its motion, it decides the next mode and the [`Command`] the key makes,
//! without looking at the text. [`crate::vim_edit::run`] carries the command out on the
//! editor's text. [`handle`] joins the two for one key.
//!
//! Deleting, changing and yanking fill one register, which `p` and `P` paste. Its text is
//! also handed back to the caller, to copy to the system clipboard.

use crate::vim_edit::{self, Register};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use tui_textarea::TextArea;

#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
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
}

/// What makes the mode change. Only the moves in [`TRANSITIONS`] exist.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Trigger {
    /// `i I a A o O`.
    Insert,
    /// `c` with its target.
    Change,
    Escape,
}

use Mode::{Insert, Normal};

/// Every mode change: from a mode, on a trigger, to a mode.
pub const TRANSITIONS: &[(Mode, Trigger, Mode)] = &[
    (Normal, Trigger::Insert, Insert),
    (Normal, Trigger::Change, Insert),
    (Insert, Trigger::Escape, Normal),
];

/// The mode `trigger` leads to from `mode`; `None` if the table has no such move.
pub fn transition(mode: Mode, trigger: Trigger) -> Option<Mode> {
    TRANSITIONS
        .iter()
        .find(|(from, on, _)| *from == mode && *on == trigger)
        .map(|(_, _, to)| *to)
}

/// The grammar's state: the mode, and an operator waiting for its motion.
#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
pub struct Keys {
    pub mode: Mode,
    operator: Option<Operator>,
}

impl Keys {
    /// The same mode with nothing pending.
    fn cleared(self) -> Self {
        Keys {
            operator: None,
            ..self
        }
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

/// The next state and the command `key` makes in state `keys`.
pub fn step(keys: Keys, key: KeyEvent) -> (Keys, Command) {
    match keys.mode {
        Insert if key.code == KeyCode::Esc => (enter(keys, Trigger::Escape), Command::StepBack),
        Insert => (keys, Command::Type),
        Normal => normal(keys, key),
    }
}

/// `keys` moved to the mode `trigger` leads to, with nothing pending.
fn enter(keys: Keys, trigger: Trigger) -> Keys {
    Keys {
        mode: transition(keys.mode, trigger).unwrap_or(keys.mode),
        ..keys.cleared()
    }
}

fn normal(keys: Keys, key: KeyEvent) -> (Keys, Command) {
    match (key.code, meaning(key)) {
        (KeyCode::Esc, _) => escape(keys),
        (_, Some(meaning)) => read(keys, meaning),
        (_, None) => (keys.cleared(), Command::Wait),
    }
}

/// Esc cancels a pending operator; with none, it leaves the editor.
fn escape(keys: Keys) -> (Keys, Command) {
    let command = match keys.operator {
        Some(_) => Command::Wait,
        None => Command::Leave,
    };
    (keys.cleared(), command)
}

/// The command a Normal-mode key's `meaning` makes, given any operator pending.
fn read(keys: Keys, meaning: Meaning) -> (Keys, Command) {
    let cleared = keys.cleared();
    match (meaning, keys.operator) {
        (Meaning::Motion(motion), None) => (cleared, Command::Move(motion, 1)),
        (Meaning::Motion(motion), Some(op)) => operate(cleared, op, Target::Motion(motion)),
        (Meaning::Operator(op), None) => (
            Keys {
                operator: Some(op),
                ..keys
            },
            Command::Wait,
        ),
        (Meaning::Operator(op), Some(pending)) if op == pending => {
            operate(cleared, op, Target::Lines)
        }
        (Do(command, Some(trigger)), None) => (enter(keys, trigger), command),
        (Do(command, None), None) => (cleared, command),
        _ => (cleared, Command::Wait),
    }
}

/// Applies `op` to `target`. `cw` changes to the end of the word, as `ce` does, the way Vim
/// reads it.
fn operate(keys: Keys, op: Operator, target: Target) -> (Keys, Command) {
    let target = match (op, target) {
        (Operator::Change, Target::Motion(Motion::WordForward)) => Target::Motion(Motion::WordEnd),
        _ => target,
    };
    let keys = match op {
        Operator::Change => enter(keys, Trigger::Change),
        _ => keys,
    };
    (keys, Command::Operate(op, target, 1))
}

/// Vim's state in an editor: the grammar's and the register's.
#[derive(Debug, Clone, Default)]
pub struct Vim {
    pub keys: Keys,
    register: Register,
}

impl Vim {
    pub fn mode(&self) -> Mode {
        self.keys.mode
    }

    /// The mode as the editor's title shows it.
    pub fn label(&self) -> String {
        match self.keys.mode {
            Normal => "NORMAL",
            Insert => "INSERT",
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
}

/// Reads `key` with Vim's keys and carries it out on `textarea`.
pub fn handle(textarea: &mut TextArea, vim: &mut Vim, key: KeyEvent) -> Outcome {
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
        command => Outcome {
            yanked: vim_edit::run(textarea, &mut vim.register, command),
            ..Outcome::default()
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
