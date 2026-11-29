use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use tui_textarea::{CursorMove, TextArea};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum VimMode {
    Normal,
    Insert,
}

/// One editor step that a Normal-mode key performs.
#[derive(Debug, Clone, Copy)]
enum Op {
    Move(CursorMove),
    Newline,
    DeleteNext,
    Undo,
    Redo,
}

use CursorMove::{Back, Down, End, Forward, Head, Up, WordBack, WordForward};

/// Normal-mode keys: the steps each runs, in order, and whether it then enters Insert mode.
/// Keys not listed are absorbed and do nothing.
const NORMAL_KEYS: &[(char, &[Op], bool)] = &[
    // Insert-mode triggers
    ('i', &[], true),
    ('I', &[Op::Move(Head)], true),
    ('a', &[Op::Move(Forward)], true),
    ('A', &[Op::Move(End)], true),
    ('o', &[Op::Move(End), Op::Newline], true),
    ('O', &[Op::Move(Head), Op::Newline, Op::Move(Up)], true),
    // Navigation
    ('h', &[Op::Move(Back)], false),
    ('j', &[Op::Move(Down)], false),
    ('k', &[Op::Move(Up)], false),
    ('l', &[Op::Move(Forward)], false),
    ('w', &[Op::Move(WordForward)], false),
    ('b', &[Op::Move(WordBack)], false),
    ('0', &[Op::Move(Head)], false),
    ('$', &[Op::Move(End)], false),
    // Editing
    ('x', &[Op::DeleteNext], false),
    ('u', &[Op::Undo], false),
    ('r', &[Op::Redo], false), // only with Ctrl, see `normal_key_action`
];

/// Looks up what a Normal-mode key does; `None` for unmapped keys.
fn normal_key_action(key: KeyEvent) -> Option<(&'static [Op], bool)> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    // Plain `r` is vim's replace-char, which isn't supported; only Ctrl+r (redo) is.
    if c == 'r' && !key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    NORMAL_KEYS
        .iter()
        .find(|(k, _, _)| *k == c)
        .map(|(_, ops, insert)| (*ops, *insert))
}

fn run_op(textarea: &mut TextArea, op: Op) {
    match op {
        Op::Move(m) => textarea.move_cursor(m),
        Op::Newline => textarea.insert_newline(),
        Op::DeleteNext => {
            textarea.delete_next_char();
        }
        Op::Undo => {
            textarea.undo();
        }
        Op::Redo => {
            textarea.redo();
        }
    }
}

/// Returns `true` if the key was absorbed by the Vim engine,
/// or `false` if the standard input handler should process it.
pub fn handle_vim_key(textarea: &mut TextArea, key: KeyEvent, vim_mode: &mut VimMode) -> bool {
    match vim_mode {
        VimMode::Normal => {
            if let Some((ops, insert)) = normal_key_action(key) {
                ops.iter().for_each(|op| run_op(textarea, *op));
                if insert {
                    *vim_mode = VimMode::Insert;
                }
            }
            true // Normal mode absorbs every key, mapped or not
        }
        VimMode::Insert if key.code == KeyCode::Esc => {
            *vim_mode = VimMode::Normal;
            textarea.move_cursor(CursorMove::Back); // Vim steps back 1 char on Esc
            true
        }
        VimMode::Insert => false, // Let the user type normally!
    }
}

/// Helper to update the cursor block style based on Vim mode
pub fn apply_vim_style(textarea: &mut TextArea, is_active: bool, mode: VimMode) {
    let modifier = match (is_active, mode) {
        (true, VimMode::Insert) => Modifier::UNDERLINED,
        _ => Modifier::REVERSED,
    };
    textarea.set_cursor_style(Style::default().add_modifier(modifier));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The match-based implementation this table replaced, kept word for word as the spec.
    fn handle_vim_key_spec(textarea: &mut TextArea, key: KeyEvent, vim_mode: &mut VimMode) -> bool {
        match vim_mode {
            VimMode::Normal => {
                match key.code {
                    // --- INSERT MODE TRIGGERS ---
                    KeyCode::Char('i') => *vim_mode = VimMode::Insert,
                    KeyCode::Char('I') => {
                        textarea.move_cursor(CursorMove::Head);
                        *vim_mode = VimMode::Insert;
                    }
                    KeyCode::Char('a') => {
                        textarea.move_cursor(CursorMove::Forward);
                        *vim_mode = VimMode::Insert;
                    }
                    KeyCode::Char('A') => {
                        textarea.move_cursor(CursorMove::End);
                        *vim_mode = VimMode::Insert;
                    }
                    KeyCode::Char('o') => {
                        textarea.move_cursor(CursorMove::End);
                        textarea.insert_newline();
                        *vim_mode = VimMode::Insert;
                    }
                    KeyCode::Char('O') => {
                        textarea.move_cursor(CursorMove::Head);
                        textarea.insert_newline();
                        textarea.move_cursor(CursorMove::Up);
                        *vim_mode = VimMode::Insert;
                    }

                    // --- NAVIGATION ---
                    KeyCode::Char('h') => textarea.move_cursor(CursorMove::Back),
                    KeyCode::Char('j') => textarea.move_cursor(CursorMove::Down),
                    KeyCode::Char('k') => textarea.move_cursor(CursorMove::Up),
                    KeyCode::Char('l') => textarea.move_cursor(CursorMove::Forward),
                    KeyCode::Char('w') => textarea.move_cursor(CursorMove::WordForward),
                    KeyCode::Char('b') => textarea.move_cursor(CursorMove::WordBack),
                    KeyCode::Char('0') => textarea.move_cursor(CursorMove::Head),
                    KeyCode::Char('$') => textarea.move_cursor(CursorMove::End),

                    // --- EDITING ---
                    KeyCode::Char('x') => {
                        textarea.delete_next_char();
                    }
                    KeyCode::Char('u') => {
                        textarea.undo();
                    }
                    KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        textarea.redo();
                    }
                    _ => {} // Ignore unmapped keys in Normal mode
                }
                true
            }
            VimMode::Insert => {
                if key.code == KeyCode::Esc {
                    *vim_mode = VimMode::Normal;
                    textarea.move_cursor(CursorMove::Back); // Vim steps back 1 char on Esc
                    true
                } else {
                    false // Let the user type normally!
                }
            }
        }
    }

    #[test]
    fn table_matches_spec_for_every_key_mode_and_cursor() {
        let mut codes: Vec<KeyCode> = (' '..='~').map(KeyCode::Char).collect();
        codes.extend([
            KeyCode::Esc,
            KeyCode::Enter,
            KeyCode::Left,
            KeyCode::Backspace,
        ]);
        let mods = [
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::SHIFT,
        ];
        let texts = [
            vec![""],
            vec!["hello world", "second line"],
            vec!["a", "", "ccc dd"],
        ];

        for text in &texts {
            for cursor in [(0, 0), (0, 3), (1, 2)] {
                for mode in [VimMode::Normal, VimMode::Insert] {
                    for code in &codes {
                        for m in mods {
                            let key = KeyEvent::new(*code, m);
                            let fresh = || {
                                let mut t =
                                    TextArea::new(text.iter().map(|s| s.to_string()).collect());
                                // Type something first so undo/redo have history to act on.
                                t.insert_str("zz");
                                t.undo();
                                t.move_cursor(CursorMove::Jump(cursor.0, cursor.1));
                                t
                            };
                            let (mut got, mut want) = (fresh(), fresh());
                            let (mut got_mode, mut want_mode) = (mode, mode);
                            let got_handled = handle_vim_key(&mut got, key, &mut got_mode);
                            let want_handled = handle_vim_key_spec(&mut want, key, &mut want_mode);
                            let case = format!("{text:?} {cursor:?} {mode:?} {key:?}");
                            assert_eq!(got_handled, want_handled, "handled: {case}");
                            assert_eq!(got_mode, want_mode, "mode: {case}");
                            assert_eq!(got.lines(), want.lines(), "lines: {case}");
                            assert_eq!(got.cursor(), want.cursor(), "cursor: {case}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn test_apply_vim_style() {
        let mut textarea = TextArea::default();

        apply_vim_style(&mut textarea, true, VimMode::Normal);
        assert_eq!(
            textarea.cursor_style(),
            Style::default().add_modifier(Modifier::REVERSED)
        );

        apply_vim_style(&mut textarea, true, VimMode::Insert);
        assert_eq!(
            textarea.cursor_style(),
            Style::default().add_modifier(Modifier::UNDERLINED)
        );

        apply_vim_style(&mut textarea, false, VimMode::Normal);
        assert_eq!(
            textarea.cursor_style(),
            Style::default().add_modifier(Modifier::REVERSED)
        );

        apply_vim_style(&mut textarea, false, VimMode::Insert);
        assert_eq!(
            textarea.cursor_style(),
            Style::default().add_modifier(Modifier::REVERSED)
        );
    }

    #[test]
    fn test_handle_vim_key_normal_mode_insert_triggers() {
        let mut textarea = TextArea::default();
        let mut mode = VimMode::Normal;

        // 'i'
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            &mut mode,
        );
        assert!(handled);
        assert_eq!(mode, VimMode::Insert);

        // Reset to normal via Esc
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut mode,
        );
        assert!(handled);
        assert_eq!(mode, VimMode::Normal);

        // 'a'
        handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut mode,
        );
        assert_eq!(mode, VimMode::Insert);

        mode = VimMode::Normal;
        // 'I'
        handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT),
            &mut mode,
        );
        assert_eq!(mode, VimMode::Insert);

        mode = VimMode::Normal;
        // 'A'
        handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT),
            &mut mode,
        );
        assert_eq!(mode, VimMode::Insert);

        mode = VimMode::Normal;
        // 'o'
        handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            &mut mode,
        );
        assert_eq!(mode, VimMode::Insert);

        mode = VimMode::Normal;
        // 'O'
        handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('O'), KeyModifiers::SHIFT),
            &mut mode,
        );
        assert_eq!(mode, VimMode::Insert);
    }

    #[test]
    fn test_handle_vim_key_navigation_and_editing() {
        let mut textarea = TextArea::default();
        textarea.insert_str("hello world");
        let mut mode = VimMode::Normal;

        // Navigation keys
        let nav_keys = ['h', 'j', 'k', 'l', 'w', 'b', '0', '$'];
        for k in nav_keys {
            let handled = handle_vim_key(
                &mut textarea,
                KeyEvent::new(KeyCode::Char(k), KeyModifiers::NONE),
                &mut mode,
            );
            assert!(handled);
            assert_eq!(mode, VimMode::Normal);
        }

        // Delete char 'x'
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut mode,
        );
        assert!(handled);

        // Undo 'u'
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE),
            &mut mode,
        );
        assert!(handled);

        // Redo 'Ctrl+r'
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &mut mode,
        );
        assert!(handled);

        // Unmapped key in normal mode
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
            &mut mode,
        );
        assert!(handled);
    }

    #[test]
    fn test_handle_vim_key_insert_mode_typing() {
        let mut textarea = TextArea::default();
        let mut mode = VimMode::Insert;

        // In insert mode, normal typing is not absorbed by vim engine
        let handled = handle_vim_key(
            &mut textarea,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut mode,
        );
        assert!(!handled);
        assert_eq!(mode, VimMode::Insert);
    }
}
