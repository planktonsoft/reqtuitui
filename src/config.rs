//! The user's settings: `config.toml` in reqtuitui's folder under the OS config folder
//! (`~/.config/reqtuitui` on Linux), and the environment variables that override it.
//!
//! The rule: the theme is `REQTUITUI_THEME` if set and not empty, else `theme` in
//! `config.toml`, else `dark`. A name that isn't built in is the user's own theme,
//! `themes/<name>.toml` in the same folder. A missing `config.toml` is no settings; one
//! that can't be read, an unknown setting, or a theme that can't be found or read stops
//! the app with the reason, as a silent fallback would hide a typo.
//!
//! The `[keys.<place>]` tables rebind keys; [`crate::user_keys`] reads them.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::errors::{file_error, parse_error};
use crate::keymap::Keymap;
use crate::theme::{self, Theme};
use crate::user_keys::{self, UserKeys};

/// reqtuitui's folder in the OS config folder.
pub const FOLDER: &str = "reqtuitui";

/// The settings file's name in reqtuitui's config folder.
pub const FILE: &str = "config.toml";

/// The folder of the user's own themes, in reqtuitui's config folder.
pub const THEMES: &str = "themes";

/// The environment variable that chooses the theme for one run.
pub const THEME_VAR: &str = "REQTUITUI_THEME";

/// What `config.toml` sets.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub theme: Option<String>,
    /// Whether the app takes the mouse when it starts; on unless set to `false`.
    pub mouse: Option<bool>,
    #[serde(default)]
    pub keys: UserKeys,
}

/// The settings the app runs with.
#[derive(Debug)]
pub struct Settings {
    pub theme: Theme,
    pub keymap: Keymap,
    /// Whether the app takes the mouse when it starts.
    pub mouse: bool,
}

/// The settings `text` holds, or why it can't be read.
pub fn parse(text: &str) -> Result<Config, toml::de::Error> {
    toml::from_str(text)
}

/// The theme to use: `from_env` if set and not empty, else `config`'s, else the default.
pub fn theme_name<'a>(from_env: Option<&'a str>, config: &'a Config) -> &'a str {
    from_env
        .filter(|name| !name.is_empty())
        .or(config.theme.as_deref())
        .unwrap_or(theme::DEFAULT)
}

/// Where the theme `name` is defined: built in, or a file in `dir`, the user's themes
/// folder, if there is one. A name that would reach outside that folder is refused.
pub fn theme_source(name: &str, dir: Option<&Path>) -> Result<Source, String> {
    if let Some(text) = theme::built_in(name) {
        return Ok(Source::BuiltIn(text));
    }
    let Some(dir) = dir else {
        return Err(format!(
            "no theme {name:?}: it is not built in (dark, light) and there is no config folder for your own"
        ));
    };
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    match plain {
        true => Ok(Source::File(dir.join(format!("{name}.toml")))),
        false => Err(format!(
            "theme {name:?}: a theme name is letters, digits, '-' and '_'"
        )),
    }
}

/// Where a theme's definition is.
#[derive(Debug, PartialEq)]
pub enum Source {
    BuiltIn(&'static str),
    File(PathBuf),
}

/// The settings in `dir` (reqtuitui's config folder, if the OS has one) and the
/// environment as `var` reads it.
pub fn load(
    dir: Option<&Path>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<Settings, Box<dyn Error>> {
    let path = dir.map(|d| d.join(FILE));
    let config = path
        .as_deref()
        .map_or_else(|| Ok(Config::default()), read_config)?;
    let theme = load_theme(&config, dir, var)?;
    let keymap = user_keys::keymap(&config.keys)
        .map_err(|e| parse_error("read keys", path.as_deref().unwrap_or(Path::new(FILE)))(e))?;
    Ok(Settings {
        theme,
        keymap,
        mouse: config.mouse.unwrap_or(true),
    })
}

/// The theme to draw with, from `config`, the themes in `dir` and the environment as `var`
/// reads it, shown as the terminal can.
fn load_theme(
    config: &Config,
    dir: Option<&Path>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<Theme, Box<dyn Error>> {
    let from_env = var(THEME_VAR);
    let name = theme_name(from_env.as_deref(), config);
    let themes = dir.map(|d| d.join(THEMES));
    let theme = named_theme(name, themes.as_deref())?;
    let support = theme::color_support(var("NO_COLOR").as_deref(), var("COLORTERM").as_deref());
    Ok(theme.for_terminal(support))
}

/// The theme `name`, built in or the user's own in `themes`.
fn named_theme(name: &str, themes: Option<&Path>) -> Result<Theme, Box<dyn Error>> {
    match theme_source(name, themes)? {
        Source::BuiltIn(text) => Ok(theme::parse(text)?),
        Source::File(path) => read_theme(name, &path),
    }
}

/// The user's theme `name`, defined in `path`.
fn read_theme(name: &str, path: &Path) -> Result<Theme, Box<dyn Error>> {
    let text = fs::read_to_string(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => format!(
            "no theme {name:?}: it is not built in (dark, light) and {} does not exist",
            path.display()
        )
        .into(),
        _ => Box::new(file_error("read theme", path)(e)) as Box<dyn Error>,
    })?;
    Ok(theme::parse(&text).map_err(parse_error("parse theme", path))?)
}

/// The settings in `path`; none if it doesn't exist.
fn read_config(path: &Path) -> Result<Config, Box<dyn Error>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(parse(&text).map_err(parse_error("parse settings", path))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(Box::new(file_error("read settings", path)(e))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::chain;
    use ratatui::style::Color;
    use std::collections::HashMap;

    #[test]
    fn settings_hold_a_theme_name_and_nothing_unknown() {
        assert_eq!(parse("").unwrap(), Config::default());
        assert_eq!(
            parse("theme = \"light\"").unwrap(),
            Config {
                theme: Some("light".into()),
                mouse: None,
                keys: UserKeys::new(),
            }
        );
        assert!(
            parse("colour = \"x\"")
                .unwrap_err()
                .message()
                .contains("unknown field `colour`")
        );
    }

    #[test]
    fn the_environment_wins_then_the_file_then_dark() {
        let set = Config {
            theme: Some("light".into()),
            mouse: None,
            keys: UserKeys::new(),
        };
        assert_eq!(theme_name(Some("mine"), &set), "mine");
        assert_eq!(theme_name(Some(""), &set), "light");
        assert_eq!(theme_name(None, &set), "light");
        assert_eq!(theme_name(None, &Config::default()), "dark");
    }

    #[test]
    fn a_theme_is_built_in_or_a_plain_named_file_in_the_themes_folder() {
        let dir = Some(Path::new("/c/themes"));
        assert_eq!(
            theme_source("light", None),
            Ok(Source::BuiltIn(theme::built_in("light").unwrap()))
        );
        assert_eq!(
            theme_source("my-theme_2", dir),
            Ok(Source::File(Path::new("/c/themes/my-theme_2.toml").into()))
        );
        assert!(
            theme_source("mine", None)
                .unwrap_err()
                .contains("there is no config folder")
        );
        for name in ["../x", "a/b", "", "x.toml"] {
            assert!(theme_source(name, dir).is_err(), "{name}");
        }
    }

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-config-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(dir.join(THEMES)).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn settings(dir: &TempDir, env: &[(&str, &str)]) -> Result<Settings, String> {
        super::load(Some(&dir.0), &vars(env)).map_err(|e| chain(e.as_ref()))
    }

    fn load(dir: &TempDir, env: &[(&str, &str)]) -> Result<Theme, String> {
        settings(dir, env).map(|s| s.theme)
    }

    #[test]
    fn the_theme_comes_from_the_settings_the_environment_or_a_users_file() {
        let dir = TempDir::new();
        assert_eq!(load(&dir, &[]), Ok(Theme::default()));
        let none = super::load(None, &vars(&[])).unwrap();
        assert_eq!(
            (none.theme, none.keymap),
            (Theme::default(), Keymap::default())
        );
        fs::write(dir.0.join(FILE), "theme = \"light\"").unwrap();
        let light = theme::parse(theme::built_in("light").unwrap()).unwrap();
        assert_eq!(load(&dir, &[]), Ok(light));
        let mine = theme::built_in("dark")
            .unwrap()
            .replace("focus = \"yellow\"", "focus = \"#ff8700\"");
        fs::write(dir.0.join(THEMES).join("mine.toml"), mine).unwrap();
        let loaded = load(&dir, &[(THEME_VAR, "mine"), ("COLORTERM", "truecolor")]).unwrap();
        assert_eq!(loaded.focus, Color::Rgb(255, 135, 0));
        assert_eq!(
            load(&dir, &[(THEME_VAR, "mine")]).unwrap().focus,
            Color::Indexed(208)
        );
        let plain = load(&dir, &[("NO_COLOR", "1")]).unwrap();
        assert_eq!(plain.focus, Color::Reset);
    }

    #[test]
    fn a_bad_setting_or_theme_stops_with_the_reason() {
        let dir = TempDir::new();
        let error = load(&dir, &[(THEME_VAR, "nope")]).unwrap_err();
        assert!(
            error.starts_with("no theme \"nope\": it is not built in (dark, light) and "),
            "{error}"
        );
        fs::write(dir.0.join(THEMES).join("bad.toml"), "focus = 1").unwrap();
        let error = load(&dir, &[(THEME_VAR, "bad")]).unwrap_err();
        assert!(
            error.starts_with("parse theme ")
                && error.contains("bad.toml")
                && error.contains("line 1"),
            "{error}"
        );
        fs::write(dir.0.join(FILE), "them = \"light\"").unwrap();
        let error = load(&dir, &[]).unwrap_err();
        assert!(
            error.starts_with("parse settings ")
                && error.contains("config.toml")
                && error.contains("unknown field `them`"),
            "{error}"
        );
        fs::remove_file(dir.0.join(FILE)).unwrap();
        fs::create_dir(dir.0.join(FILE)).unwrap();
        assert!(load(&dir, &[]).unwrap_err().contains("read settings"));
    }

    #[test]
    fn the_mouse_is_on_unless_the_file_turns_it_off() {
        let dir = TempDir::new();
        assert!(settings(&dir, &[]).unwrap().mouse);
        assert!(super::load(None, &vars(&[])).unwrap().mouse);
        fs::write(dir.0.join(FILE), "mouse = false\n").unwrap();
        assert!(!settings(&dir, &[]).unwrap().mouse);
        fs::write(dir.0.join(FILE), "mouse = true\n").unwrap();
        assert!(settings(&dir, &[]).unwrap().mouse);
        fs::write(dir.0.join(FILE), "mouse = \"off\"\n").unwrap();
        assert!(settings(&dir, &[]).is_err(), "only true or false");
    }

    #[test]
    fn the_keys_tables_rebind_keys_and_a_bad_one_names_the_file() {
        use crate::keymap::{Action, Context, layers};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let dir = TempDir::new();
        fs::write(
            dir.0.join(FILE),
            "[keys.sidebar]\nedit_url = [\"ctrl+l\"]\n",
        )
        .unwrap();
        let keymap = settings(&dir, &[]).unwrap().keymap;
        let ctrl_l = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
        assert_eq!(
            keymap.action(&layers(Context::Sidebar), ctrl_l),
            Some(Action::EditUrl)
        );
        fs::write(dir.0.join(FILE), "[keys.sidebar]\nedit = [\"e\"]\n").unwrap();
        let error = settings(&dir, &[]).unwrap_err();
        assert!(
            error.starts_with("read keys ")
                && error.contains("config.toml")
                && error.contains("[keys.sidebar] edit: no such action here"),
            "{error}"
        );
    }
}
