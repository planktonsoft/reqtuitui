//! Checking which of the app's keys a terminal can send, for `reqtuitui keys`.
//!
//! The user presses every key the keymap binds, clicks and turns the wheel; each one that
//! arrives as itself is ticked. What never arrives is what that terminal can't send, and
//! needs the fallback the docs give.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::key_events;
use crate::keymap::Key;
use crate::mouse::Gesture;

/// The mouse gestures the app acts on, as the check and its report name them.
pub const GESTURES: &[(Gesture, &str)] = &[
    (Gesture::Click, "click"),
    (Gesture::ScrollUp, "wheel up"),
    (Gesture::ScrollDown, "wheel down"),
];

/// Environment variables that name the terminal (or multiplexer) they are set in. The first
/// set wins, so a multiplexer is named before the terminal it runs in.
const TERMINALS: &[(&str, &str)] = &[
    ("TMUX", "tmux"),
    ("STY", "GNU Screen"),
    ("WT_SESSION", "Windows Terminal"),
];

/// `TERM_PROGRAM` values and the names the docs give them.
const PROGRAMS: &[(&str, &str)] = &[
    ("iTerm.app", "iTerm2"),
    ("Apple_Terminal", "macOS Terminal"),
    ("vscode", "VS Code terminal"),
];

/// The terminal the check runs in, as far as the environment (read by `var`) tells.
pub fn terminal_name(var: &dyn Fn(&str) -> Option<String>) -> String {
    if let Some((_, name)) = TERMINALS.iter().find(|(v, _)| var(v).is_some()) {
        return (*name).to_string();
    }
    match var("TERM_PROGRAM") {
        Some(program) => PROGRAMS
            .iter()
            .find(|(p, _)| *p == program)
            .map_or(program, |(_, name)| (*name).to_string()),
        None => var("TERM").unwrap_or_else(|| "unknown terminal".into()),
    }
}

/// A check in progress: the keys wanted, with what each does, and what has arrived.
#[derive(Debug, Clone)]
pub struct Check {
    wanted: Vec<(Key, &'static str)>,
    seen: Vec<Key>,
    /// Keys that arrived but are not the app's: often what a wanted key arrived as.
    others: Vec<Key>,
    releases: usize,
    last: Option<Key>,
    /// The mouse gestures that have arrived.
    gestures: Vec<Gesture>,
}

/// Ctrl+C, the key that stops the check when pressed twice in a row: once is a key to check.
const STOP: Key = Key {
    code: KeyCode::Char('c'),
    modifiers: KeyModifiers::CONTROL,
};

impl Check {
    /// A check of `wanted`, nothing pressed yet.
    pub fn new(wanted: Vec<(Key, &'static str)>) -> Self {
        Check {
            wanted,
            seen: vec![],
            others: vec![],
            releases: 0,
            last: None,
            gestures: vec![],
        }
    }

    /// Records one mouse gesture; returns whether the check is over, as [`Check::record`].
    pub fn record_gesture(&mut self, gesture: Gesture) -> bool {
        if !self.gestures.contains(&gesture) {
            self.gestures.push(gesture);
        }
        self.complete()
    }

    /// Whether every key and every mouse gesture has arrived.
    pub fn complete(&self) -> bool {
        self.missing().is_empty() && self.missing_gestures().is_empty()
    }

    /// Each mouse gesture, as named, and whether it has arrived.
    pub fn gestures(&self) -> impl Iterator<Item = (&'static str, bool)> + '_ {
        GESTURES
            .iter()
            .map(|(gesture, name)| (*name, self.gestures.contains(gesture)))
    }

    /// The names of the mouse gestures that have not arrived.
    fn missing_gestures(&self) -> Vec<&'static str> {
        self.gestures()
            .filter(|(_, seen)| !seen)
            .map(|(name, _)| name)
            .collect()
    }

    /// Records one key event; returns whether the check is over: every key and mouse
    /// gesture has arrived, or Ctrl+C came twice in a row.
    pub fn record(&mut self, event: KeyEvent) -> bool {
        if !key_events::acts_on(event.kind) {
            self.releases += 1;
            return false;
        }
        let key = Key::of(event);
        let stop = key == STOP && self.last == Some(STOP);
        self.last = Some(key);
        let list = match self.wanted.iter().any(|(k, _)| *k == key) {
            true => &mut self.seen,
            false => &mut self.others,
        };
        if !list.contains(&key) {
            list.push(key);
        }
        stop || self.complete()
    }

    /// Each wanted key, what it does, and whether it has arrived, in the keymap's order.
    pub fn keys(&self) -> impl Iterator<Item = (Key, &'static str, bool)> + '_ {
        self.wanted
            .iter()
            .map(|(key, help)| (*key, *help, self.seen.contains(key)))
    }

    /// The wanted keys that have not arrived, with what they do.
    pub fn missing(&self) -> Vec<(Key, &'static str)> {
        self.keys()
            .filter(|(_, _, seen)| !seen)
            .map(|(key, help, _)| (key, help))
            .collect()
    }

    /// The last key that arrived, if any.
    pub fn last(&self) -> Option<Key> {
        self.last
    }

    /// What the check found in `terminal`: how many keys arrived, which never did, the
    /// other keys that came, the releases dropped, and a row for the docs' table.
    pub fn report(&self, terminal: &str) -> String {
        let missing = self.missing();
        let arrived = self.wanted.len() - missing.len();
        let total = self.wanted.len();
        let mut out = format!("Terminal: {terminal}\nKeys that arrived: {arrived} of {total}\n");
        if !missing.is_empty() {
            out.push_str("Never arrived:\n");
            for (key, help) in &missing {
                out.push_str(&format!("  {}  ({help})\n", key.label()));
            }
        }
        if !self.others.is_empty() {
            out.push_str(&format!(
                "Other keys that arrived: {}\n",
                labels(&self.others)
            ));
        }
        out.push_str(&format!("Key releases dropped: {}\n", self.releases));
        let gestures = GESTURES.len();
        let lost = self.missing_gestures();
        let mouse = format!("{} of {gestures}", gestures - lost.len());
        out.push_str(&format!("Mouse that arrived: {mouse}\n"));
        if !lost.is_empty() {
            out.push_str(&format!("Mouse never arrived: {}\n", lost.join(", ")));
        }
        let names: Vec<Key> = missing.iter().map(|(key, _)| *key).collect();
        let never = match names.is_empty() {
            true => "none".to_string(),
            false => labels(&names),
        };
        out.push_str(&format!(
            "\nRow for the docs:\n| {terminal} | {arrived} of {total} | {never} | {mouse} |\n"
        ));
        out
    }
}

/// `keys`' labels, joined with commas.
fn labels(keys: &[Key]) -> String {
    keys.iter()
        .map(|k| k.label())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventKind;
    use proptest::prelude::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Key {
        Key { code, modifiers }
    }

    fn press(k: Key) -> KeyEvent {
        KeyEvent::new(k.code, k.modifiers)
    }

    fn sample() -> Check {
        Check::new(vec![
            (STOP, "Quit"),
            (key(KeyCode::Enter, KeyModifiers::CONTROL), "Send"),
            (key(KeyCode::F(5), KeyModifiers::NONE), "Send"),
        ])
    }

    #[test]
    fn the_terminal_is_named_from_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        let tmux_in_iterm = env(&[("TMUX", "/tmp/x"), ("TERM_PROGRAM", "iTerm.app")]);
        assert_eq!(
            terminal_name(&tmux_in_iterm),
            "tmux",
            "the multiplexer first"
        );
        assert_eq!(terminal_name(&env(&[("STY", "1.pts")])), "GNU Screen");
        assert_eq!(
            terminal_name(&env(&[("WT_SESSION", "x")])),
            "Windows Terminal"
        );
        assert_eq!(
            terminal_name(&env(&[("TERM_PROGRAM", "Apple_Terminal")])),
            "macOS Terminal"
        );
        assert_eq!(
            terminal_name(&env(&[("TERM_PROGRAM", "WezTerm")])),
            "WezTerm"
        );
        assert_eq!(
            terminal_name(&env(&[("TERM", "xterm-256color")])),
            "xterm-256color"
        );
        assert_eq!(terminal_name(&env(&[])), "unknown terminal");
    }

    #[test]
    fn a_key_is_ticked_once_it_arrives_and_the_check_ends_when_all_have() {
        let mut check = sample();
        assert!(!check.record(press(STOP)));
        assert!(!check.record(press(key(KeyCode::F(5), KeyModifiers::NONE))));
        let release =
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::CONTROL, KeyEventKind::Release);
        assert!(!check.record(release), "a release ticks nothing");
        assert_eq!(
            check.missing(),
            vec![(key(KeyCode::Enter, KeyModifiers::CONTROL), "Send")]
        );
        assert!(!check.record(press(key(KeyCode::Char('j'), KeyModifiers::CONTROL))));
        assert_eq!(
            check.last(),
            Some(key(KeyCode::Char('j'), KeyModifiers::CONTROL))
        );
        assert!(
            !check.record(press(key(KeyCode::Enter, KeyModifiers::CONTROL))),
            "the mouse is still to come"
        );
        assert!(check.missing().is_empty());
        assert!(!check.record_gesture(Gesture::Click));
        assert!(
            !check.record_gesture(Gesture::Click),
            "a gesture counts once"
        );
        assert!(!check.record_gesture(Gesture::ScrollDown));
        assert_eq!(
            check.gestures().collect::<Vec<_>>(),
            [("click", true), ("wheel up", false), ("wheel down", true)]
        );
        assert!(check.record_gesture(Gesture::ScrollUp));
        assert!(check.complete());
    }

    #[test]
    fn the_last_key_can_end_the_check_after_the_mouse() {
        let mut check = Check::new(vec![(STOP, "Quit")]);
        for (gesture, _) in GESTURES {
            assert!(!check.record_gesture(*gesture));
        }
        assert!(check.record(press(STOP)));
    }

    #[test]
    fn ctrl_c_twice_in_a_row_stops_the_check() {
        let mut check = sample();
        assert!(!check.record(press(STOP)));
        assert!(!check.record(press(key(KeyCode::F(5), KeyModifiers::NONE))));
        assert!(!check.record(press(STOP)), "not twice in a row");
        assert!(check.record(press(STOP)));
    }

    #[test]
    fn the_report_names_what_never_arrived_and_gives_a_docs_row() {
        let mut check = sample();
        check.record(press(STOP));
        check.record(press(key(KeyCode::Char('j'), KeyModifiers::CONTROL)));
        check.record(press(key(KeyCode::Char('j'), KeyModifiers::CONTROL)));
        check.record(KeyEvent::new_with_kind(
            KeyCode::F(5),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        check.record_gesture(Gesture::ScrollUp);
        assert_eq!(
            check.report("tmux"),
            "Terminal: tmux\n\
             Keys that arrived: 1 of 3\n\
             Never arrived:\n  Ctrl+Enter  (Send)\n  F5  (Send)\n\
             Other keys that arrived: Ctrl+J\n\
             Key releases dropped: 1\n\
             Mouse that arrived: 1 of 3\n\
             Mouse never arrived: click, wheel down\n\
             \nRow for the docs:\n| tmux | 1 of 3 | Ctrl+Enter, F5 | 1 of 3 |\n"
        );
        let mut all = sample();
        for (k, _, _) in sample().keys() {
            all.record(press(k));
        }
        for (gesture, _) in GESTURES {
            all.record_gesture(*gesture);
        }
        let report = all.report("x");
        assert!(
            report.ends_with("| x | 3 of 3 | none | 3 of 3 |\n"),
            "{report}"
        );
        assert!(!report.contains("Mouse never arrived"), "{report}");
    }

    fn any_key() -> impl Strategy<Value = Key> {
        (
            prop::sample::select(vec![
                KeyCode::Char('c'),
                KeyCode::Char('j'),
                KeyCode::Enter,
                KeyCode::F(5),
            ]),
            prop::sample::select(vec![KeyModifiers::NONE, KeyModifiers::CONTROL]),
        )
            .prop_map(|(code, modifiers)| key(code, modifiers))
    }

    proptest! {
        /// Whatever is pressed, a key counts as arrived exactly when it was pressed, and the
        /// count in the report adds up.
        #[test]
        fn arrived_is_exactly_what_was_pressed(presses in prop::collection::vec(any_key(), 0..20)) {
            let mut check = sample();
            for k in &presses {
                check.record(press(*k));
            }
            for (k, _, seen) in check.keys() {
                prop_assert_eq!(seen, presses.contains(&k));
            }
            let arrived = check.keys().filter(|(_, _, seen)| *seen).count();
            prop_assert_eq!(arrived + check.missing().len(), 3);
        }
    }
}
