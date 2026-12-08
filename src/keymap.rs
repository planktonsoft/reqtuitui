//! Every key the app acts on, as one table: in which context, which keys, what they do,
//! and the line the `?` help shows for them.
//!
//! The rule: a key goes to the open help, else the open popup, else the focused pane (and
//! the keys every pane shares); `Ctrl+C` (quit) and `F1` (help) work everywhere. A key no
//! row binds is typed into the context's text field, if it has one. So the help, read from
//! this table, can't drift from what the keys do, and no two rows a context sees may bind
//! the same key.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Where a key is pressed: a pane, a popup, or a set of keys several of them share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Context {
    /// Everywhere, popups and help included.
    Always,
    /// Every pane, when no popup is open.
    Panes,
    Sidebar,
    UrlBar,
    Editor,
    Response,
    FilterLine,
    Environments,
    NewEnvironment,
    Variables,
    CookieJar,
    Import,
    Rename,
    History,
    Auth,
    ConfirmDelete,
    Help,
}

impl Context {
    /// The heading the help gives this context's keys.
    pub fn title(self) -> &'static str {
        TITLES
            .iter()
            .find(|(c, _)| *c == self)
            .map_or("Keys", |(_, title)| title)
    }
}

const TITLES: &[(Context, &str)] = &[
    (Context::Always, "Everywhere"),
    (Context::Panes, "Every pane"),
    (Context::Sidebar, "Sidebar"),
    (Context::UrlBar, "URL bar"),
    (Context::Editor, "Headers and body editors"),
    (Context::Response, "Response pane"),
    (Context::FilterLine, "Filter line"),
    (Context::Environments, "Environments"),
    (Context::NewEnvironment, "New environment"),
    (Context::Variables, "Environment variables"),
    (Context::CookieJar, "Cookie jar"),
    (Context::Import, "Import cURL"),
    (Context::Rename, "Rename"),
    (Context::History, "History"),
    (Context::Auth, "Auth"),
    (Context::ConfirmDelete, "Delete?"),
    (Context::Help, "Help"),
];

/// What a key does. The input module runs each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Send,
    Quit,
    ToggleHelp,
    CloseHelp,
    HelpDown,
    HelpUp,
    CycleFocus,
    NewRequest,
    NewFolder,
    Save,
    OpenEnvironments,
    OpenCookies,
    OpenImport,
    CycleMethod,
    CycleBodyType,
    Rename,
    CopyResponse,
    ToggleZoom,
    FormatBody,
    ToggleVim,
    ScrollUp,
    ScrollDown,
    SelectNext,
    SelectPrevious,
    Activate,
    AskToDelete,
    EditUrl,
    OpenHistory,
    OpenAuth,
    CopyCurl,
    CopyCurlFilled,
    LeaveUrlBar,
    CommitUrl,
    EditorEscape,
    TreeDown,
    TreeUp,
    Fold,
    SwitchView,
    OpenFilter,
    BackToSidebar,
    ApplyFilter,
    CancelFilter,
    EnvironmentDown,
    EnvironmentUp,
    ChooseEnvironment,
    OpenNewEnvironment,
    OpenVariables,
    ToggleCertChecks,
    CloseEnvironments,
    AddEnvironment,
    CloseNewEnvironment,
    SaveVariables,
    CloseVariables,
    SaveCookies,
    CloseCookies,
    ImportCurl,
    CloseImport,
    ConfirmRename,
    CloseRename,
    HistoryDown,
    HistoryUp,
    ShowPastResponse,
    CloseHistory,
    AuthUp,
    AuthDown,
    AuthLeft,
    AuthRight,
    SetAuth,
    CloseAuth,
    Delete,
    KeepNode,
}

/// A key and the modifiers held with it. A letter's case is in its character, so Shift is
/// not part of it; Shift counts for every other key (`Shift+Up` is not `Up`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

/// The modifiers that make a letter a different key. Shift is left out: it only picks the
/// letter's case, which the letter itself carries.
const HELD_WITH_LETTERS: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);

/// The modifiers that make any other key a different key.
const HELD_WITH_KEYS: KeyModifiers = HELD_WITH_LETTERS.union(KeyModifiers::SHIFT);

impl Key {
    /// The key `event` presses, in this table's form.
    pub fn of(event: KeyEvent) -> Key {
        let held = match event.code {
            KeyCode::Char(_) => HELD_WITH_LETTERS,
            _ => HELD_WITH_KEYS,
        };
        Key {
            code: event.code,
            modifiers: event.modifiers & held,
        }
    }

    /// How the help writes the key, e.g. `Ctrl+S`, `Shift+Up`, `Enter`, `j`.
    pub fn label(self) -> String {
        let name = match self.code {
            KeyCode::Char(' ') => "Space".to_string(),
            KeyCode::Char(c) if self.modifiers.contains(KeyModifiers::CONTROL) => {
                c.to_ascii_uppercase().to_string()
            }
            KeyCode::Char(c) => c.to_string(),
            KeyCode::F(n) => format!("F{n}"),
            other => format!("{other:?}"),
        };
        let held = [
            (KeyModifiers::CONTROL, "Ctrl+"),
            (KeyModifiers::ALT, "Alt+"),
            (KeyModifiers::SHIFT, "Shift+"),
        ];
        let prefix: String = held
            .iter()
            .filter(|(m, _)| self.modifiers.contains(*m))
            .map(|(_, p)| *p)
            .collect();
        prefix + &name
    }
}

const fn key(code: KeyCode) -> Key {
    Key {
        code,
        modifiers: KeyModifiers::NONE,
    }
}

const fn ch(c: char) -> Key {
    key(KeyCode::Char(c))
}

const fn ctrl(c: char) -> Key {
    Key {
        code: KeyCode::Char(c),
        modifiers: KeyModifiers::CONTROL,
    }
}

/// `code` with Ctrl held, for keys without a letter; [`ctrl`] is for letters.
const fn ctrl_key(code: KeyCode) -> Key {
    Key {
        code,
        modifiers: KeyModifiers::CONTROL,
    }
}

const fn shift(code: KeyCode) -> Key {
    Key {
        code,
        modifiers: KeyModifiers::SHIFT,
    }
}

const UP: Key = key(KeyCode::Up);
const DOWN: Key = key(KeyCode::Down);
const ENTER: Key = key(KeyCode::Enter);
const ESC: Key = key(KeyCode::Esc);

/// One row: in `context`, any of `keys` does `action`; the help says `help`.
pub struct Binding {
    pub context: Context,
    pub keys: &'static [Key],
    pub action: Action,
    pub help: &'static str,
}

const fn row(
    context: Context,
    keys: &'static [Key],
    action: Action,
    help: &'static str,
) -> Binding {
    Binding {
        context,
        keys,
        action,
        help,
    }
}

use Action as A;
use Context as C;

/// Every key the app acts on, in the order the help lists them.
pub const BINDINGS: &[Binding] = &[
    row(C::Always, &[ctrl('c')], A::Quit, "Quit"),
    row(
        C::Always,
        &[key(KeyCode::F(1))],
        A::ToggleHelp,
        "Show or hide these keys",
    ),
    // Most terminals report Ctrl+Enter as Enter, unless the shell turns on the kitty
    // keyboard protocol, which only some support: F5 sends in all of them.
    row(
        C::Panes,
        &[ctrl_key(KeyCode::Enter), key(KeyCode::F(5))],
        A::Send,
        "Send the request, with the edits not yet saved",
    ),
    row(
        C::Panes,
        &[key(KeyCode::Tab)],
        A::CycleFocus,
        "Next pane: sidebar, URL, headers, body, response",
    ),
    row(C::Panes, &[ctrl('n')], A::NewRequest, "New request"),
    row(C::Panes, &[ctrl('f')], A::NewFolder, "New folder"),
    row(C::Panes, &[ctrl('s')], A::Save, "Save the request"),
    row(C::Panes, &[ctrl('e')], A::OpenEnvironments, "Environments"),
    row(C::Panes, &[ctrl('g')], A::OpenCookies, "Cookie jar"),
    row(
        C::Panes,
        &[ctrl('o')],
        A::OpenImport,
        "Import a cURL command",
    ),
    row(C::Panes, &[ctrl('y')], A::CycleMethod, "Next HTTP method"),
    row(C::Panes, &[ctrl('b')], A::CycleBodyType, "Next body type"),
    row(
        C::Panes,
        &[ctrl('r')],
        A::Rename,
        "Rename the selected request or folder",
    ),
    row(
        C::Panes,
        &[ctrl('k')],
        A::CopyResponse,
        "Copy the response body",
    ),
    row(
        C::Panes,
        &[key(KeyCode::F(2))],
        A::ToggleZoom,
        "Zoom the headers or body editor",
    ),
    row(
        C::Panes,
        &[key(KeyCode::F(3))],
        A::FormatBody,
        "Format the JSON body",
    ),
    row(
        C::Panes,
        &[key(KeyCode::F(4))],
        A::ToggleVim,
        "Vim keys in the editors on or off",
    ),
    row(
        C::Panes,
        &[key(KeyCode::PageUp), ctrl('u'), shift(KeyCode::Up)],
        A::ScrollUp,
        "Scroll the response up",
    ),
    row(
        C::Panes,
        &[key(KeyCode::PageDown), ctrl('d'), shift(KeyCode::Down)],
        A::ScrollDown,
        "Scroll the response down",
    ),
    row(C::Sidebar, &[DOWN, ch('j')], A::SelectNext, "Next row"),
    row(
        C::Sidebar,
        &[UP, ch('k')],
        A::SelectPrevious,
        "Previous row",
    ),
    row(
        C::Sidebar,
        &[ENTER],
        A::Activate,
        "Send the request, or open or close the folder",
    ),
    row(C::Sidebar, &[ch('e')], A::EditUrl, "Edit the URL"),
    row(
        C::Sidebar,
        &[ch('a')],
        A::OpenAuth,
        "Set the auth of the request or folder",
    ),
    row(
        C::Sidebar,
        &[ch('h')],
        A::OpenHistory,
        "Past responses of the request",
    ),
    row(
        C::Sidebar,
        &[ch('y')],
        A::CopyCurl,
        "Copy as curl, {{variables}} kept",
    ),
    row(
        C::Sidebar,
        &[ch('Y')],
        A::CopyCurlFilled,
        "Copy as curl, values and cookies filled in",
    ),
    row(
        C::Sidebar,
        &[key(KeyCode::Delete), key(KeyCode::Backspace)],
        A::AskToDelete,
        "Delete, after asking",
    ),
    row(C::Sidebar, &[ch('?')], A::ToggleHelp, "These keys"),
    row(C::Sidebar, &[ch('q')], A::Quit, "Quit"),
    row(
        C::UrlBar,
        &[ENTER],
        A::CommitUrl,
        "Keep the URL and go back to the sidebar",
    ),
    row(C::UrlBar, &[ESC], A::LeaveUrlBar, "Back to the sidebar"),
    row(
        C::Editor,
        &[ESC],
        A::EditorEscape,
        "Back to the sidebar (with Vim keys: Normal mode first)",
    ),
    row(C::Response, &[DOWN, ch('j')], A::TreeDown, "Next line"),
    row(C::Response, &[UP, ch('k')], A::TreeUp, "Previous line"),
    row(C::Response, &[ENTER, ch(' ')], A::Fold, "Fold or unfold"),
    row(C::Response, &[ch('t')], A::SwitchView, "Tree or raw text"),
    row(
        C::Response,
        &[ch('/')],
        A::OpenFilter,
        "Filter with JSONPath",
    ),
    row(
        C::Response,
        &[ch('c')],
        A::CopyResponse,
        "Copy the response body",
    ),
    row(C::Response, &[ch('?')], A::ToggleHelp, "These keys"),
    row(C::Response, &[ESC], A::BackToSidebar, "Back to the sidebar"),
    row(
        C::FilterLine,
        &[ENTER],
        A::ApplyFilter,
        "Apply the query (empty clears the filter)",
    ),
    row(C::FilterLine, &[ESC], A::CancelFilter, "Close the line"),
    row(
        C::Environments,
        &[DOWN, ch('j')],
        A::EnvironmentDown,
        "Next environment",
    ),
    row(
        C::Environments,
        &[UP, ch('k')],
        A::EnvironmentUp,
        "Previous environment",
    ),
    row(
        C::Environments,
        &[ENTER],
        A::ChooseEnvironment,
        "Make it active",
    ),
    row(
        C::Environments,
        &[ch('n')],
        A::OpenNewEnvironment,
        "New environment",
    ),
    row(
        C::Environments,
        &[ch('v')],
        A::OpenVariables,
        "Edit its variables",
    ),
    row(
        C::Environments,
        &[ch('c')],
        A::ToggleCertChecks,
        "Certificate checks off or on",
    ),
    row(C::Environments, &[ESC], A::CloseEnvironments, "Close"),
    row(C::NewEnvironment, &[ENTER], A::AddEnvironment, "Add it"),
    row(C::NewEnvironment, &[ESC], A::CloseNewEnvironment, "Cancel"),
    row(C::Variables, &[ctrl('s')], A::SaveVariables, "Save"),
    row(C::Variables, &[ESC], A::CloseVariables, "Cancel"),
    row(C::CookieJar, &[ctrl('s')], A::SaveCookies, "Save"),
    row(C::CookieJar, &[ESC], A::CloseCookies, "Cancel"),
    row(C::Import, &[ctrl('s')], A::ImportCurl, "Import"),
    row(C::Import, &[ESC], A::CloseImport, "Cancel"),
    row(C::Rename, &[ENTER], A::ConfirmRename, "Rename"),
    row(C::Rename, &[ESC], A::CloseRename, "Cancel"),
    row(
        C::History,
        &[DOWN, ch('j')],
        A::HistoryDown,
        "Older response",
    ),
    row(C::History, &[UP, ch('k')], A::HistoryUp, "Newer response"),
    row(
        C::History,
        &[ENTER],
        A::ShowPastResponse,
        "Show it in the response pane",
    ),
    row(C::History, &[ESC], A::CloseHistory, "Close"),
    row(C::Auth, &[UP], A::AuthUp, "Previous row"),
    row(C::Auth, &[DOWN], A::AuthDown, "Next row"),
    row(
        C::Auth,
        &[key(KeyCode::Left)],
        A::AuthLeft,
        "On the kind: previous kind",
    ),
    row(
        C::Auth,
        &[key(KeyCode::Right)],
        A::AuthRight,
        "On the kind: next kind",
    ),
    row(C::Auth, &[ENTER], A::SetAuth, "Set the auth"),
    row(C::Auth, &[ESC], A::CloseAuth, "Cancel"),
    row(
        C::ConfirmDelete,
        &[ch('y'), ch('Y'), ENTER],
        A::Delete,
        "Delete",
    ),
    row(
        C::ConfirmDelete,
        &[ch('n'), ch('N'), ESC],
        A::KeepNode,
        "Keep it",
    ),
    row(C::Help, &[DOWN, ch('j')], A::HelpDown, "Scroll down"),
    row(C::Help, &[UP, ch('k')], A::HelpUp, "Scroll up"),
    row(C::Help, &[ESC, ch('q'), ch('?')], A::CloseHelp, "Close"),
];

/// The contexts a key is looked up in, most specific first, when `place` (a pane or a
/// popup) has focus.
pub fn layers(place: Context) -> Vec<Context> {
    let panes = [
        Context::Sidebar,
        Context::UrlBar,
        Context::Editor,
        Context::Response,
    ];
    match panes.contains(&place) {
        true => vec![place, Context::Panes, Context::Always],
        false => vec![place, Context::Always],
    }
}

/// What `event` does in `layers` (most specific first), if any row binds it.
pub fn action(layers: &[Context], event: KeyEvent) -> Option<Action> {
    let pressed = Key::of(event);
    layers.iter().find_map(|context| {
        BINDINGS
            .iter()
            .find(|b| b.context == *context && b.keys.contains(&pressed))
            .map(|b| b.action)
    })
}

/// The help's sections for `layers`: each context's title and its rows, as the keys'
/// labels joined with " / " and the row's help.
pub fn help(layers: &[Context]) -> Vec<(&'static str, Vec<(String, &'static str)>)> {
    layers
        .iter()
        .map(|context| {
            let rows = BINDINGS
                .iter()
                .filter(|b| b.context == *context)
                .map(|b| {
                    let keys: Vec<String> = b.keys.iter().map(|k| k.label()).collect();
                    (keys.join(" / "), b.help)
                })
                .collect();
            (context.title(), rows)
        })
        .collect()
}

/// How many lines the help for `layers` takes: each section's title and rows, with a blank
/// line between sections.
pub fn help_height(layers: &[Context]) -> u16 {
    let sections = help(layers);
    let rows: usize = sections.iter().map(|(_, rows)| rows.len() + 1).sum();
    let gaps = sections.len().saturating_sub(1);
    u16::try_from(rows + gaps).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Every place a key can be pressed: the panes and the popups.
    fn places() -> Vec<Context> {
        TITLES
            .iter()
            .map(|(c, _)| *c)
            .filter(|c| !matches!(c, Context::Always | Context::Panes))
            .collect()
    }

    #[test]
    fn no_key_is_bound_twice_where_it_can_be_pressed() {
        for place in places() {
            let mut seen: HashMap<Key, Action> = HashMap::new();
            for context in layers(place) {
                for binding in BINDINGS.iter().filter(|b| b.context == context) {
                    for key in binding.keys {
                        if let Some(first) = seen.insert(*key, binding.action) {
                            panic!(
                                "{place:?}: {} does both {first:?} and {:?}",
                                key.label(),
                                binding.action
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn quit_and_help_work_everywhere_and_every_context_has_a_title() {
        let press = |code, modifiers| KeyEvent::new(code, modifiers);
        for place in places() {
            let layers = layers(place);
            assert_eq!(
                action(&layers, press(KeyCode::Char('c'), KeyModifiers::CONTROL)),
                Some(Action::Quit),
                "{place:?}"
            );
            let f1 = action(&layers, press(KeyCode::F(1), KeyModifiers::NONE));
            assert!(
                matches!(f1, Some(Action::ToggleHelp | Action::CloseHelp)),
                "{place:?}"
            );
            assert_ne!(place.title(), "Keys");
        }
    }

    #[test]
    fn a_pane_sees_its_own_keys_then_the_shared_ones_and_a_popup_only_its_own() {
        let press = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        let sidebar = layers(Context::Sidebar);
        assert_eq!(action(&sidebar, press('j')), Some(Action::SelectNext));
        assert_eq!(action(&sidebar, ctrl_s), Some(Action::Save));
        assert_eq!(action(&sidebar, press('x')), None);
        let cookies = layers(Context::CookieJar);
        assert_eq!(action(&cookies, ctrl_s), Some(Action::SaveCookies));
        assert_eq!(action(&cookies, press('j')), None, "typed, not a key");
    }

    #[test]
    fn ctrl_enter_sends_where_enter_types_or_commits() {
        let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        for place in [
            Context::Sidebar,
            Context::UrlBar,
            Context::Editor,
            Context::Response,
        ] {
            assert_eq!(
                action(&layers(place), ctrl_enter),
                Some(Action::Send),
                "{place:?}"
            );
        }
        assert_eq!(
            action(&layers(Context::Editor), KeyEvent::from(KeyCode::Enter)),
            None
        );
        assert_eq!(ctrl_key(KeyCode::Enter).label(), "Ctrl+Enter");
    }

    #[test]
    fn ctrl_or_alt_with_a_key_without_a_case_is_a_different_key() {
        let sidebar = layers(Context::Sidebar);
        for held in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let pressed = KeyEvent::new(KeyCode::Down, held);
            assert_eq!(Key::of(pressed).modifiers, held);
            assert_eq!(action(&sidebar, pressed), None);
        }
    }

    #[test]
    fn shift_counts_only_for_keys_without_a_case() {
        let upper = KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT);
        let shift_up = KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT);
        let sidebar = layers(Context::Sidebar);
        assert_eq!(action(&sidebar, upper), Some(Action::CopyCurlFilled));
        assert_eq!(action(&sidebar, shift_up), Some(Action::ScrollUp));
        assert_eq!(
            action(&sidebar, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Some(Action::SelectPrevious)
        );
    }

    #[test]
    fn the_help_lists_a_places_keys_by_context_with_readable_labels() {
        let sections = help(&layers(Context::Response));
        let titles: Vec<&str> = sections.iter().map(|(t, _)| *t).collect();
        assert_eq!(titles, ["Response pane", "Every pane", "Everywhere"]);
        assert!(
            sections[0]
                .1
                .contains(&("Down / j".to_string(), "Next line"))
        );
        assert!(
            sections[0]
                .1
                .contains(&("Enter / Space".to_string(), "Fold or unfold"))
        );
        assert!(sections[1].1.contains(&(
            "PageUp / Ctrl+U / Shift+Up".to_string(),
            "Scroll the response up"
        )));
        assert_eq!(sections[2].1[0], ("Ctrl+C".to_string(), "Quit"));
    }

    #[test]
    fn the_readme_documents_ctrl_c_as_quit() {
        let readme = include_str!("../README.md");
        assert!(readme.contains("**`Ctrl + C`**: Quit"));
    }
}
