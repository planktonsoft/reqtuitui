//! How terminals' key events become the app's keys, across their quirks.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Whether AltGr arrives as Ctrl+Alt with the character it makes. Windows reports it that
/// way; elsewhere the terminal sends the character itself, so Ctrl+Alt is a real chord.
pub const ALTGR_IS_CTRL_ALT: bool = cfg!(windows);

/// Whether the app acts on a key event of `kind`: a press, or a held key repeating. A
/// release is dropped: Windows reports one for every key, which would make each key count
/// twice.
pub fn acts_on(kind: KeyEventKind) -> bool {
    matches!(kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

/// The key to type for `key`, one that no binding took. Where AltGr arrives as Ctrl+Alt
/// (`altgr_is_ctrl_alt`), a printable character with both held is what AltGr made, such as
/// `@` or `€` on many keyboards, and is typed as that character.
pub fn typed(key: KeyEvent, altgr_is_ctrl_alt: bool) -> KeyEvent {
    let ctrl_alt = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char(c)
            if altgr_is_ctrl_alt && !c.is_control() && key.modifiers.contains(ctrl_alt) =>
        {
            KeyEvent {
                modifiers: key.modifiers - ctrl_alt,
                ..key
            }
        }
        _ => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn presses_and_repeats_count_and_releases_do_not() {
        assert!(acts_on(KeyEventKind::Press));
        assert!(acts_on(KeyEventKind::Repeat));
        assert!(!acts_on(KeyEventKind::Release));
    }

    #[test]
    fn altgr_characters_are_typed_where_altgr_is_ctrl_alt() {
        let ctrl_alt = KeyModifiers::CONTROL.union(KeyModifiers::ALT);
        let at = with(KeyCode::Char('@'), ctrl_alt);
        assert_eq!(
            typed(at, true),
            with(KeyCode::Char('@'), KeyModifiers::NONE)
        );
        assert_eq!(typed(at, false), at, "elsewhere Ctrl+Alt is a chord");
        let shifted = with(KeyCode::Char('€'), ctrl_alt | KeyModifiers::SHIFT);
        assert_eq!(
            typed(shifted, true),
            with(KeyCode::Char('€'), KeyModifiers::SHIFT),
            "Shift stays"
        );
        let ctrl_only = with(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(typed(ctrl_only, true), ctrl_only, "Ctrl alone is not AltGr");
        let alt_only = with(KeyCode::Char('a'), KeyModifiers::ALT);
        assert_eq!(typed(alt_only, true), alt_only, "Alt alone is not AltGr");
        let enter = with(KeyCode::Enter, ctrl_alt);
        assert_eq!(typed(enter, true), enter, "only characters");
        let control = with(KeyCode::Char('\u{1b}'), ctrl_alt);
        assert_eq!(typed(control, true), control, "only printable characters");
    }

    proptest! {
        /// Typing only ever drops Ctrl and Alt together, and only from a character.
        #[test]
        fn typed_drops_nothing_but_altgrs_ctrl_alt(
            c in any::<char>(),
            bits in 0u8..16,
            altgr in any::<bool>(),
        ) {
            let modifiers = KeyModifiers::from_bits_truncate(bits);
            let key = with(KeyCode::Char(c), modifiers);
            let out = typed(key, altgr);
            prop_assert_eq!(out.code, key.code);
            let dropped = key.modifiers - out.modifiers;
            prop_assert!(dropped.is_empty() || dropped == KeyModifiers::CONTROL | KeyModifiers::ALT);
            prop_assert!(dropped.is_empty() || (altgr && !c.is_control()));
        }
    }
}
