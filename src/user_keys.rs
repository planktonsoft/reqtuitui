//! The user's own keys: the `[keys.<place>]` tables of `config.toml`, read into a keymap.
//!
//! The rule: in `[keys.<place>]`, `<action> = ["key", …]` replaces that action's keys in that
//! place, and `[]` unbinds it; actions not listed keep their built-in keys. Ctrl+C still
//! quits and F1 still opens the help, whatever the list says. A place, action or key that
//! doesn't exist, a plain character bound where text is typed, or a key that would do two
//! things where it is pressed stops the app with what is wrong, as a silent fallback would
//! hide a typo.
//!
//! Places and actions are named in snake case: `[keys.url_bar]`, `copy_curl_filled`. Keys
//! are a character (`"j"`, `"Y"`, `"?"`), a name (`"enter"`, `"esc"`, `"pagedown"`,
//! `"space"`) or `"f1"` to `"f24"`, after any of `ctrl+`, `alt+` and `shift+`.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{self, Debug};

use crossterm::event::{KeyCode, KeyModifiers};

use crate::keymap::{self, Action, Conflict, Context, Key, Keymap};

/// The `[keys]` tables as `config.toml` writes them: place, then action, then its keys.
pub type UserKeys = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// What is wrong with the user's keys, and where in `[keys]`.
#[derive(Debug, Clone, PartialEq)]
pub struct KeysError {
    /// The table, or the table and action: `[keys.sidebar] edit_url`.
    pub at: String,
    pub problem: String,
}

impl fmt::Display for KeysError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.problem)
    }
}

impl Error for KeysError {}

/// The built-in keymap with the user's keys from `user` in place of the built-in ones, or
/// the first thing wrong with them.
pub fn keymap(user: &UserKeys) -> Result<Keymap, KeysError> {
    let mut keymap = Keymap::default();
    for (place, actions) in user {
        let context = context_named(place)?;
        for (action, keys) in actions {
            set_keys(&mut keymap, context, action, keys)?;
        }
    }
    match keymap.conflict() {
        Some(conflict) => Err(conflict_error(&conflict)),
        None => Ok(keymap),
    }
}

/// The name `config.toml` gives a place or an action: its name in snake case.
pub fn config_name(item: impl Debug) -> String {
    let mut name = String::new();
    for c in format!("{item:?}").chars() {
        if c.is_ascii_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.push(c.to_ascii_lowercase());
    }
    name
}

/// The context `[keys.<name>]` names.
fn context_named(name: &str) -> Result<Context, KeysError> {
    keymap::contexts()
        .find(|context| config_name(context) == name)
        .ok_or_else(|| KeysError {
            at: format!("[keys.{name}]"),
            problem: format!(
                "no such place; the places are {}",
                names(keymap::contexts().map(config_name))
            ),
        })
}

/// Replaces the keys of the action `name` in `context` with `keys`, keeping its fixed key.
fn set_keys(
    keymap: &mut Keymap,
    context: Context,
    name: &str,
    keys: &[String],
) -> Result<(), KeysError> {
    let at = format!("[keys.{}] {name}", config_name(context));
    let mut keys: Vec<Key> = keys
        .iter()
        .map(|text| user_key(context, text))
        .collect::<Result<_, _>>()
        .map_err(|problem| KeysError {
            at: at.clone(),
            problem,
        })?;
    let actions = names(
        keymap
            .in_context(context)
            .map(|row| config_name(row.action)),
    );
    let action = keymap
        .in_context(context)
        .map(|row| row.action)
        .find(|action| config_name(action) == name);
    let row = action.and_then(|action| keymap.row_mut(context, action));
    let Some(row) = row else {
        return Err(KeysError {
            at,
            problem: format!("no such action here; its actions are {actions}"),
        });
    };
    keys.splice(0..0, fixed_keys(context, row.action, &keys));
    row.keys = keys;
    Ok(())
}

/// The fixed keys of `action` in `context` that `keys` leaves out.
fn fixed_keys(context: Context, action: Action, keys: &[Key]) -> Vec<Key> {
    keymap::FIXED
        .iter()
        .filter(|(c, a, key)| *c == context && *a == action && !keys.contains(key))
        .map(|(.., key)| *key)
        .collect()
}

/// The key `text` names, for a row of `context`: a plain character is refused where it
/// would no longer be typed.
fn user_key(context: Context, text: &str) -> Result<Key, String> {
    let key = parse_key(text)?;
    let plain = matches!(key.code, KeyCode::Char(_)) && key.modifiers.is_empty();
    match plain && keymap::TYPES_TEXT.contains(&context) {
        true => Err(format!(
            "{text:?} is a plain character, which could then not be typed in {}; hold ctrl or alt with it",
            context.title()
        )),
        false => Ok(key),
    }
}

/// The modifiers a key may be written with.
const MODIFIERS: &[(&str, KeyModifiers)] = &[
    ("ctrl", KeyModifiers::CONTROL),
    ("alt", KeyModifiers::ALT),
    ("shift", KeyModifiers::SHIFT),
];

/// The keys written by name.
const NAMED: &[(&str, KeyCode)] = &[
    ("enter", KeyCode::Enter),
    ("esc", KeyCode::Esc),
    ("tab", KeyCode::Tab),
    ("backspace", KeyCode::Backspace),
    ("delete", KeyCode::Delete),
    ("insert", KeyCode::Insert),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pageup", KeyCode::PageUp),
    ("pagedown", KeyCode::PageDown),
    ("space", KeyCode::Char(' ')),
];

/// The key `text` writes, as the terminal reports it, or why it isn't one.
pub fn parse_key(text: &str) -> Result<Key, String> {
    let (held, name) = split_key(text);
    let modifiers = held
        .iter()
        .map(|part| {
            modifier(part).ok_or_else(|| format!("{text:?}: {part:?} is not ctrl, alt or shift"))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .fold(KeyModifiers::NONE, |all, one| all | one);
    let code = key_code(name).ok_or_else(|| {
        format!(
            "{text:?}: {name:?} is not a key; write one character, f1 to f24, or one of {}",
            names(NAMED.iter().map(|(name, _)| name.to_string()))
        )
    })?;
    as_reported(code, modifiers).map_err(|why| format!("{text:?}: {why}"))
}

/// `text` split into its modifiers and its key, where the key may itself be `+`.
fn split_key(text: &str) -> (Vec<&str>, &str) {
    let (held, name) = match text.strip_suffix('+') {
        Some(held) if held.is_empty() || held.ends_with('+') => (held, "+"),
        _ => text.rsplit_once('+').unwrap_or(("", text)),
    };
    let held = held.split('+').filter(|part| !part.is_empty()).collect();
    (held, name)
}

/// The modifier `name` names, in any case.
fn modifier(name: &str) -> Option<KeyModifiers> {
    let name = name.to_ascii_lowercase();
    MODIFIERS.iter().find(|(n, _)| *n == name).map(|(_, m)| *m)
}

/// The key `name` writes: one character as it is, else a named key or a function key in
/// any case.
fn key_code(name: &str) -> Option<KeyCode> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Some(KeyCode::Char(c));
    }
    let name = name.to_ascii_lowercase();
    let function = name
        .strip_prefix('f')
        .and_then(|n| n.parse().ok())
        .filter(|n| (1..=24).contains(n))
        .map(KeyCode::F);
    function.or_else(|| NAMED.iter().find(|(n, _)| *n == name).map(|(_, c)| *c))
}

/// The key as the terminal reports it: Ctrl with a letter in lower case, Shift+Tab as
/// BackTab. Shift with a character is refused, as the character carries its case.
fn as_reported(code: KeyCode, modifiers: KeyModifiers) -> Result<Key, String> {
    let shift = modifiers.contains(KeyModifiers::SHIFT);
    let code = match code {
        KeyCode::Char(c) if shift => {
            return Err(format!(
                "write the character itself, as {:?}, without shift",
                c.to_uppercase().to_string()
            ));
        }
        KeyCode::Char(c) if modifiers.contains(KeyModifiers::CONTROL) => {
            KeyCode::Char(c.to_ascii_lowercase())
        }
        KeyCode::Tab if shift => KeyCode::BackTab,
        code => code,
    };
    Ok(Key { code, modifiers })
}

/// The conflict as an error, naming the key, the place and both actions with their tables.
fn conflict_error(conflict: &Conflict) -> KeysError {
    let row = |(context, action): (Context, Action)| {
        format!("{} in [keys.{}]", config_name(action), config_name(context))
    };
    KeysError {
        at: "[keys]".to_string(),
        problem: format!(
            "{} does two things in {}: {} and {}",
            conflict.key.label(),
            conflict.place.title(),
            row(conflict.first),
            row(conflict.second)
        ),
    }
}

/// `items` as a list for a message.
fn names(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use proptest::prelude::*;

    use crate::keymap::layers;

    /// `[keys.<place>] <action> = keys`, as `config.toml` reads it.
    fn user(place: &str, action: &str, keys: &[&str]) -> UserKeys {
        let keys = keys.iter().map(|k| k.to_string()).collect();
        UserKeys::from([(place.into(), BTreeMap::from([(action.into(), keys)]))])
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn places_and_actions_are_named_in_snake_case() {
        assert_eq!(config_name(Context::UrlBar), "url_bar");
        assert_eq!(config_name(Action::CopyCurlFilled), "copy_curl_filled");
        assert_eq!(config_name(Action::Send), "send");
    }

    #[test]
    fn no_keys_is_the_built_in_keymap() {
        assert_eq!(keymap(&UserKeys::new()), Ok(Keymap::default()));
    }

    #[test]
    fn listed_keys_replace_the_actions_built_in_ones_and_the_help_shows_them() {
        let keymap = keymap(&user("sidebar", "select_next", &["alt+n", "down"])).unwrap();
        let sidebar = layers(Context::Sidebar);
        assert_eq!(
            keymap.action(&sidebar, press(KeyCode::Char('j'), KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            keymap.action(&sidebar, press(KeyCode::Down, KeyModifiers::NONE)),
            Some(Action::SelectNext)
        );
        assert_eq!(
            keymap.action(
                &layers(Context::Response),
                press(KeyCode::Char('j'), KeyModifiers::NONE)
            ),
            Some(Action::TreeDown),
            "other places keep their keys"
        );
        assert!(
            keymap.help(&sidebar)[0]
                .1
                .contains(&("Alt+n / Down".to_string(), "Next row"))
        );
    }

    #[test]
    fn a_key_moved_off_a_shared_row_frees_it_for_a_pane() {
        let mut keys = user("panes", "new_request", &["f10"]);
        keys.extend(user("sidebar", "select_next", &["ctrl+n"]));
        let keymap = keymap(&keys).unwrap();
        let ctrl_n = press(KeyCode::Char('n'), KeyModifiers::CONTROL);
        assert_eq!(
            keymap.action(&layers(Context::Sidebar), ctrl_n),
            Some(Action::SelectNext)
        );
        assert_eq!(keymap.action(&layers(Context::UrlBar), ctrl_n), None);
    }

    #[test]
    fn an_empty_list_unbinds_the_action() {
        let keymap = keymap(&user("sidebar", "edit_url", &[])).unwrap();
        let e = press(KeyCode::Char('e'), KeyModifiers::NONE);
        assert_eq!(keymap.action(&layers(Context::Sidebar), e), None);
    }

    #[test]
    fn ctrl_c_and_f1_stay_whatever_the_list_says() {
        let mut keys = user("always", "quit", &["ctrl+q"]);
        keys.get_mut("always")
            .unwrap()
            .insert("toggle_help".into(), vec![]);
        let keymap = keymap(&keys).unwrap();
        let sidebar = layers(Context::Sidebar);
        for (code, modifiers, action) in [
            (KeyCode::Char('c'), KeyModifiers::CONTROL, Action::Quit),
            (KeyCode::Char('q'), KeyModifiers::CONTROL, Action::Quit),
            (KeyCode::F(1), KeyModifiers::NONE, Action::ToggleHelp),
        ] {
            assert_eq!(
                keymap.action(&sidebar, press(code, modifiers)),
                Some(action)
            );
        }
    }

    #[test]
    fn an_unknown_place_or_action_names_what_there_is() {
        let error = keymap(&user("side", "select_next", &["j"])).unwrap_err();
        assert_eq!(error.at, "[keys.side]");
        assert!(
            error
                .problem
                .starts_with("no such place; the places are always, panes, sidebar, url_bar,"),
            "{error}"
        );
        let error = keymap(&user("sidebar", "send", &["f10"])).unwrap_err();
        assert_eq!(
            error.to_string().split(':').next(),
            Some("[keys.sidebar] send")
        );
        assert!(
            error
                .problem
                .contains("its actions are select_next, select_previous,"),
            "{error}"
        );
    }

    #[test]
    fn a_plain_character_is_refused_where_text_is_typed() {
        let error = keymap(&user("panes", "send", &["x"])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "[keys.panes] send: \"x\" is a plain character, which could then not be typed in Every pane; hold ctrl or alt with it"
        );
        assert!(keymap(&user("panes", "send", &["alt+x"])).is_ok());
        assert!(
            keymap(&user("sidebar", "edit_url", &["x"])).is_ok(),
            "nothing is typed there"
        );
    }

    #[test]
    fn a_conflict_names_the_key_the_place_and_both_actions() {
        let error = keymap(&user("sidebar", "edit_url", &["ctrl+s"])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "[keys]: Ctrl+S does two things in Sidebar: edit_url in [keys.sidebar] and save in [keys.panes]"
        );
    }

    #[test]
    fn keys_are_read_as_the_terminal_reports_them() {
        let key = |code, modifiers| Ok(Key { code, modifiers });
        let none = KeyModifiers::NONE;
        let cases = [
            ("j", key(KeyCode::Char('j'), none)),
            ("Y", key(KeyCode::Char('Y'), none)),
            ("?", key(KeyCode::Char('?'), none)),
            ("+", key(KeyCode::Char('+'), none)),
            ("ctrl++", key(KeyCode::Char('+'), KeyModifiers::CONTROL)),
            ("Ctrl+K", key(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            (
                "ctrl+alt+x",
                key(
                    KeyCode::Char('x'),
                    KeyModifiers::CONTROL | KeyModifiers::ALT,
                ),
            ),
            (
                "ctrl+ctrl+s",
                key(KeyCode::Char('s'), KeyModifiers::CONTROL),
            ),
            ("space", key(KeyCode::Char(' '), none)),
            ("Enter", key(KeyCode::Enter, none)),
            ("ctrl+enter", key(KeyCode::Enter, KeyModifiers::CONTROL)),
            ("shift+up", key(KeyCode::Up, KeyModifiers::SHIFT)),
            ("shift+tab", key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            ("pagedown", key(KeyCode::PageDown, none)),
            ("F5", key(KeyCode::F(5), none)),
            ("f24", key(KeyCode::F(24), none)),
        ];
        for (text, want) in cases {
            assert_eq!(parse_key(text), want, "{text}");
        }
    }

    #[test]
    fn a_key_that_isnt_one_says_why() {
        let error = |text| parse_key(text).unwrap_err();
        assert_eq!(
            error("cmd+k"),
            "\"cmd+k\": \"cmd\" is not ctrl, alt or shift"
        );
        assert!(error("f25").starts_with(
            "\"f25\": \"f25\" is not a key; write one character, f1 to f24, or one of enter, esc,"
        ));
        assert!(error("ctrl+").starts_with("\"ctrl+\": \"\" is not a key"));
        assert_eq!(
            error("shift+k"),
            "\"shift+k\": write the character itself, as \"K\", without shift"
        );
    }

    #[test]
    fn a_bad_key_in_a_list_names_the_table_and_action() {
        let error = keymap(&user("sidebar", "edit_url", &["e", "hyper+e"])).unwrap_err();
        assert_eq!(error.at, "[keys.sidebar] edit_url");
        assert_eq!(
            error.problem,
            "\"hyper+e\": \"hyper\" is not ctrl, alt or shift"
        );
    }

    #[test]
    fn every_built_in_key_reads_back_from_how_the_help_writes_it() {
        for (context, place_keys) in crate::keymap::contexts().map(|c| (c, Keymap::default())) {
            for row in place_keys.in_context(context) {
                for key in &row.keys {
                    let written = key.label().replace("Space", "space");
                    assert_eq!(parse_key(&written), Ok(*key), "{written}");
                }
            }
        }
    }

    #[test]
    fn the_readme_example_is_accepted() {
        let readme = include_str!("../README.md");
        let section = &readme[readme.find("### Key bindings").unwrap()..];
        let start = section.find("```toml\n").unwrap() + "```toml\n".len();
        let example = &section[start..start + section[start..].find("```").unwrap()];
        let config = crate::config::parse(example).unwrap();
        let keymap = keymap(&config.keys).unwrap();
        let ctrl_r = press(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(
            keymap.action(&layers(Context::Editor), ctrl_r),
            Some(Action::Send)
        );
    }

    proptest! {
        #[test]
        fn binding_any_action_to_an_unused_function_key_is_accepted(pick in 0usize..1000) {
            let keymap = Keymap::default();
            let rows: Vec<(Context, Action)> = crate::keymap::contexts()
                .flat_map(|c| keymap.in_context(c).map(|r| (r.context, r.action)).collect::<Vec<_>>())
                .collect();
            let (context, action) = rows[pick % rows.len()];
            let keys = user(&config_name(context), &config_name(action), &["f13"]);
            let rebound = super::keymap(&keys).unwrap();
            let pressed = press(KeyCode::F(13), KeyModifiers::NONE);
            let place = crate::keymap::places().find(|p| layers(*p).contains(&context)).unwrap();
            prop_assert_eq!(rebound.action(&layers(place), pressed), Some(action));
        }
    }
}
