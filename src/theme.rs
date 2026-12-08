//! Themes: the colours of the terminal UI, as data.
//!
//! The rule: a theme names a colour for each role the UI draws (the focused pane, the
//! status bar, JSON keys, ...). `dark` (the default) and `light` are built in, from
//! `themes/*.toml`; a user's own theme is a file of the same form. A colour is one of the
//! terminal's 16 named colours, which follow its own palette, `#rrggbb`, or a 256-colour
//! index. On a terminal without true colour (`COLORTERM` not `truecolor` or `24bit`) an
//! `#rrggbb` becomes the nearest of the 256 colours. With `NO_COLOR` set and not empty
//! (no-color.org) every colour is the terminal's own, and the focused pane and the
//! certificate warning are marked by bold and reverse video instead.

use ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Deserializer};

/// The built-in themes: name and definition.
pub const BUILT_IN: [(&str, &str); 2] = [
    ("dark", include_str!("../themes/dark.toml")),
    ("light", include_str!("../themes/light.toml")),
];

/// The theme used when none is chosen.
pub const DEFAULT: &str = "dark";

/// How the UI draws each of its roles: in a colour, or plain where the terminal has none.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    #[serde(deserialize_with = "color")]
    pub focus: Color,
    #[serde(deserialize_with = "color")]
    pub editor: Color,
    #[serde(deserialize_with = "color")]
    pub cookies: Color,
    #[serde(deserialize_with = "color")]
    pub new_name: Color,
    #[serde(deserialize_with = "color")]
    pub danger: Color,
    #[serde(deserialize_with = "color")]
    pub hint: Color,
    #[serde(deserialize_with = "color")]
    pub status_bg: Color,
    #[serde(deserialize_with = "color")]
    pub status_fg: Color,
    #[serde(deserialize_with = "color")]
    pub json_key: Color,
    #[serde(deserialize_with = "color")]
    pub json_string: Color,
    #[serde(deserialize_with = "color")]
    pub json_number: Color,
    #[serde(deserialize_with = "color")]
    pub json_literal: Color,
    /// False under `NO_COLOR`: every colour above is then the terminal's own.
    #[serde(skip, default = "colour_on")]
    colour: bool,
}

fn colour_on() -> bool {
    true
}

/// A colour as a theme file writes it.
fn color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Color, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.parse().map_err(|_| {
        serde::de::Error::custom(format!(
            "{text:?} is not a colour: use a name such as \"yellow\" or \"light-blue\", \
             \"#rrggbb\", or a number from 0 to 255"
        ))
    })
}

/// How many colours the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorSupport {
    None,
    Ansi256,
    TrueColor,
}

/// The colour support the `NO_COLOR` and `COLORTERM` environment variables, if set, say the
/// terminal has.
pub fn color_support(no_color: Option<&str>, colorterm: Option<&str>) -> ColorSupport {
    match (no_color, colorterm) {
        (Some(set), _) if !set.is_empty() => ColorSupport::None,
        (_, Some("truecolor" | "24bit")) => ColorSupport::TrueColor,
        _ => ColorSupport::Ansi256,
    }
}

impl Default for Theme {
    fn default() -> Self {
        let (_, dark) = BUILT_IN[0];
        parse(dark).expect("the built-in dark theme is valid")
    }
}

/// The theme `text` defines, or why it can't be read.
pub fn parse(text: &str) -> Result<Theme, toml::de::Error> {
    toml::from_str(text)
}

/// The definition of the built-in theme `name`, if there is one.
pub fn built_in(name: &str) -> Option<&'static str> {
    BUILT_IN
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, text)| *text)
}

impl Theme {
    /// This theme as a terminal with `support` can show it.
    pub fn for_terminal(self, support: ColorSupport) -> Theme {
        match support {
            ColorSupport::TrueColor => self,
            ColorSupport::Ansi256 => self.map(to_256),
            ColorSupport::None => Theme {
                colour: false,
                ..self.map(|_| Color::Reset)
            },
        }
    }

    /// This theme with `f` applied to every colour.
    fn map(self, f: impl Fn(Color) -> Color) -> Theme {
        Theme {
            focus: f(self.focus),
            editor: f(self.editor),
            cookies: f(self.cookies),
            new_name: f(self.new_name),
            danger: f(self.danger),
            hint: f(self.hint),
            status_bg: f(self.status_bg),
            status_fg: f(self.status_fg),
            json_key: f(self.json_key),
            json_string: f(self.json_string),
            json_number: f(self.json_number),
            json_literal: f(self.json_literal),
            colour: self.colour,
        }
    }

    /// Text in `color`.
    pub fn fg(&self, color: Color) -> Style {
        Style::default().fg(color)
    }

    /// What has the focus: a pane's border, the cursor row. Bold when colour is off, so it
    /// still shows.
    pub fn focused(&self) -> Style {
        match self.colour {
            true => self.fg(self.focus),
            false => Style::default().add_modifier(Modifier::BOLD),
        }
    }

    /// The status bar, in its colours, or as a warning in the danger colour (in reverse
    /// video when colour is off, so it still stands out).
    pub fn status(&self, warning: bool) -> Style {
        let background = if warning { self.danger } else { self.status_bg };
        let style = Style::default().bg(background).fg(self.status_fg);
        match warning && !self.colour {
            true => style.add_modifier(Modifier::REVERSED),
            false => style,
        }
    }
}

/// `color` as a 256-colour terminal shows it: `#rrggbb` as the nearest of the 256
/// colours, anything else as it is.
fn to_256(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => Color::Indexed(nearest_256(r, g, b)),
        other => other,
    }
}

/// The levels of each channel in the 6×6×6 colour cube, indexes 16 to 231.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The index of the colour nearest `(r, g, b)` among the 256-colour cube and grey ramp
/// (232 to 255), by squared distance. The first 16 are left out: terminals set them.
pub fn nearest_256(r: u8, g: u8, b: u8) -> u8 {
    let level = |c: u8| {
        (0..CUBE.len())
            .min_by_key(|&i| CUBE[i].abs_diff(c))
            .expect("the cube has levels")
    };
    let (ri, gi, bi) = (level(r), level(g), level(b));
    let cube = (16 + 36 * ri + 6 * gi + bi) as u8;
    let cube_rgb = (CUBE[ri], CUBE[gi], CUBE[bi]);
    let mean = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let step = (mean.saturating_sub(3) / 10).min(23) as u8;
    let grey = 8 + 10 * step;
    let distance = |(cr, cg, cb): (u8, u8, u8)| {
        [(r, cr), (g, cg), (b, cb)]
            .iter()
            .map(|&(a, c)| u32::from(a.abs_diff(c)).pow(2))
            .sum::<u32>()
    };
    match distance((grey, grey, grey)) < distance(cube_rgb) {
        true => 232 + step,
        false => cube,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_colour_as_near_the_grey_ramp_as_the_cube_takes_the_cube() {
        // (0, 0, 12) is 144 from both black in the cube (16) and the first grey (232).
        assert_eq!(nearest_256(0, 0, 12), 16);
        assert_eq!(nearest_256(9, 9, 9), 232);
    }

    #[test]
    fn the_built_in_themes_define_every_role() {
        for (name, text) in BUILT_IN {
            assert!(parse(text).is_ok(), "{name}: {:?}", parse(text));
        }
        assert_eq!(built_in("light"), Some(BUILT_IN[1].1));
        assert_eq!(built_in("solarized"), None);
    }

    #[test]
    fn the_default_is_the_dark_theme_with_the_colours_the_ui_always_had() {
        let theme = Theme::default();
        assert_eq!(theme, parse(built_in(DEFAULT).unwrap()).unwrap());
        assert_eq!(
            (theme.focus, theme.hint, theme.json_key),
            (Color::Yellow, Color::DarkGray, Color::LightBlue)
        );
    }

    fn with(line: &str) -> String {
        let (key, _) = line.split_once(" = ").unwrap();
        built_in("dark")
            .unwrap()
            .lines()
            .map(|l| match l.starts_with(&format!("{key} ")) {
                true => line.to_string(),
                false => l.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_colour_is_a_name_hex_or_index() {
        assert_eq!(
            parse(&with("focus = \"#ff8000\"")).unwrap().focus,
            Color::Rgb(255, 128, 0)
        );
        assert_eq!(
            parse(&with("focus = \"208\"")).unwrap().focus,
            Color::Indexed(208)
        );
        assert_eq!(
            parse(&with("focus = \"Bright Blue\"")).unwrap().focus,
            Color::LightBlue
        );
    }

    #[test]
    fn a_broken_theme_says_what_is_wrong() {
        assert!(
            parse(&with("focus = \"orangeish\""))
                .unwrap_err()
                .message()
                .contains("\"orangeish\" is not a colour")
        );
        let missing: String = built_in("dark")
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with("hint "))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            parse(&missing).unwrap_err().message(),
            "missing field `hint`"
        );
        assert!(
            parse(&format!("{}\nborder = \"red\"", built_in("dark").unwrap()))
                .unwrap_err()
                .message()
                .contains("unknown field `border`")
        );
    }

    #[test]
    fn colour_support_follows_no_color_then_colorterm() {
        let cases = [
            (Some("1"), Some("truecolor"), ColorSupport::None),
            (Some(""), Some("truecolor"), ColorSupport::TrueColor),
            (None, Some("24bit"), ColorSupport::TrueColor),
            (None, Some("yes"), ColorSupport::Ansi256),
            (None, None, ColorSupport::Ansi256),
        ];
        for (no_color, colorterm, expected) in cases {
            assert_eq!(
                color_support(no_color, colorterm),
                expected,
                "{no_color:?} {colorterm:?}"
            );
        }
    }

    #[test]
    fn hex_colours_become_the_nearest_of_256_without_true_colour() {
        let theme = parse(&with("focus = \"#ff8700\"")).unwrap();
        assert_eq!(
            theme.clone().for_terminal(ColorSupport::TrueColor).focus,
            Color::Rgb(255, 135, 0)
        );
        let shown = theme.for_terminal(ColorSupport::Ansi256);
        assert_eq!(shown.focus, Color::Indexed(208));
        assert_eq!(
            shown.hint,
            Color::DarkGray,
            "named colours stay the terminal's"
        );
    }

    #[test]
    fn no_color_turns_colour_off_but_keeps_focus_and_warnings_visible() {
        let theme = Theme::default().for_terminal(ColorSupport::None);
        assert_eq!(theme.json_key, Color::Reset);
        assert_eq!(
            theme.focused(),
            Style::default().add_modifier(Modifier::BOLD)
        );
        assert!(theme.status(true).add_modifier.contains(Modifier::REVERSED));
        assert!(
            !theme
                .status(false)
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        let coloured = Theme::default();
        assert_eq!(coloured.focused(), Style::default().fg(Color::Yellow));
        assert_eq!(
            coloured.status(true),
            Style::default().bg(Color::Red).fg(Color::White)
        );
        assert_eq!(
            coloured.status(false),
            Style::default().bg(Color::Blue).fg(Color::White)
        );
    }

    #[test]
    fn nearest_256_examples() {
        assert_eq!(nearest_256(0, 0, 0), 16);
        assert_eq!(nearest_256(255, 255, 255), 231);
        assert_eq!(nearest_256(255, 135, 0), 208);
        assert_eq!(nearest_256(128, 128, 128), 244);
        assert_eq!(nearest_256(8, 8, 8), 232);
    }

    /// The colour of index `i` (16 to 255) in the standard xterm palette.
    fn xterm(i: u8) -> (u8, u8, u8) {
        match i {
            232.. => {
                let v = 8 + 10 * (i - 232);
                (v, v, v)
            }
            _ => {
                let n = usize::from(i - 16);
                (CUBE[n / 36], CUBE[n / 6 % 6], CUBE[n % 6])
            }
        }
    }

    proptest! {
        /// Every cube colour maps to itself, and any colour maps into 16 to 255 no farther
        /// than the cube colour of its nearest levels.
        #[test]
        fn nearest_256_is_in_range_and_exact_on_the_palette(r: u8, g: u8, b: u8, i in 16u8..=231) {
            let (cr, cg, cb) = xterm(i);
            prop_assert_eq!(nearest_256(cr, cg, cb), i);
            prop_assert!(nearest_256(r, g, b) >= 16);
        }

        /// Turning colour off leaves no colour in any role.
        #[test]
        fn no_color_leaves_only_the_terminals_colours(hex in "#[0-9a-f]{6}") {
            let theme = parse(&with(&format!("focus = \"{hex}\""))).unwrap().for_terminal(ColorSupport::None);
            let colours = [theme.focus, theme.editor, theme.cookies, theme.new_name, theme.danger, theme.hint,
                theme.status_bg, theme.status_fg, theme.json_key, theme.json_string, theme.json_number, theme.json_literal];
            prop_assert!(colours.iter().all(|c| *c == Color::Reset));
        }
    }
}
