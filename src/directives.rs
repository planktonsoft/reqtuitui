//! What a request's `# @` lines ask of its send, as JetBrains HTTP Client reads them:
//! `@no-redirect`, `@no-cookie-jar`, `@timeout N`, `@connection-timeout N` and `@no-log`.
//! A line it doesn't act on is kept to be noted, never an error: the request still goes.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The directives of one request. The default asks nothing: redirects are followed, the
/// jar is used, the engine's own timeouts hold and the app keeps it in history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directives {
    /// `@no-redirect`: the 3xx response is the answer.
    #[serde(default)]
    pub no_redirect: bool,
    /// `@no-cookie-jar`: cookies that come back are not kept; the jar's cookies still go
    /// out, as in JetBrains HTTP Client.
    #[serde(default)]
    pub no_cookie_jar: bool,
    /// `@timeout N`: how long to wait for the whole response.
    #[serde(default)]
    pub timeout: Option<Duration>,
    /// `@connection-timeout N`: how long to wait for a connection.
    #[serde(default)]
    pub connection_timeout: Option<Duration>,
    /// `@no-log`: the app keeps it out of history.
    #[serde(default)]
    pub no_log: bool,
    /// `@name login`: what `run #login` calls it. The `###` title names it in the app.
    #[serde(default)]
    pub tag: Option<String>,
    /// The `# @` lines it doesn't act on, as written, to be noted.
    #[serde(default)]
    pub unused: Vec<String>,
}

/// What a known directive does to [`Directives`]: a flag it sets, or a timeout it reads
/// from its value.
#[derive(Clone, Copy)]
enum Effect {
    Flag(fn(&mut Directives)),
    Timeout(fn(&mut Directives, Duration)),
}

/// The directives reqtuitui acts on. `@name` names the request and is read elsewhere.
const KNOWN: [(&str, Effect); 5] = [
    ("no-redirect", Effect::Flag(|d| d.no_redirect = true)),
    ("no-cookie-jar", Effect::Flag(|d| d.no_cookie_jar = true)),
    ("no-log", Effect::Flag(|d| d.no_log = true)),
    ("timeout", Effect::Timeout(|d, t| d.timeout = Some(t))),
    (
        "connection-timeout",
        Effect::Timeout(|d, t| d.connection_timeout = Some(t)),
    ),
];

/// The directives in `lines`, the lines above a request line: each `# @name value` or
/// `// @name value` that names a known directive acts, the last one winning; any other
/// `@` line, or a timeout whose value can't be read, is kept in `unused`. `@name` and
/// lines that are not directives are passed over.
pub fn read<'a>(lines: impl IntoIterator<Item = &'a str>) -> Directives {
    lines
        .into_iter()
        .map(str::trim)
        // `@name` names the request, in whichever form the request reader takes it.
        .filter(|line| crate::http_file::name_directive(line).is_none())
        .filter_map(|line| directive(line).map(|parts| (line, parts)))
        .fold(
            Directives::default(),
            |mut directives, (line, (name, value))| {
                match (effect(name), value) {
                    (Some(Effect::Flag(set)), _) => set(&mut directives),
                    (Some(Effect::Timeout(set)), value) => match duration(value) {
                        Some(time) => set(&mut directives, time),
                        None => directives.unused.push(line.to_string()),
                    },
                    (None, _) => directives.unused.push(line.to_string()),
                }
                directives
            },
        )
}

/// The notes to show for `directives`: one per line it doesn't act on.
pub fn notes(directives: &Directives) -> Vec<String> {
    directives
        .unused
        .iter()
        .map(|line| format!("directive not used: {line}"))
        .collect()
}

fn effect(name: &str) -> Option<Effect> {
    KNOWN
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, effect)| *effect)
}

/// The name and value of a directive line, `# @name value` or `// @name value` (the
/// value may be empty); `None` for any other line.
fn directive(line: &str) -> Option<(&str, &str)> {
    let rest = line
        .strip_prefix("//")
        .or_else(|| line.strip_prefix('#'))?
        .trim_start()
        .strip_prefix('@')?;
    let (name, value) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
    (!name.is_empty()).then_some((name, value.trim()))
}

/// Units a timeout may be given in, as JetBrains reads them; a bare number is seconds.
const UNITS: [(&str, u64); 4] = [("ms", 1), ("s", 1_000), ("m", 60_000), ("", 1_000)];

/// A timeout's value, `600`, `600 ms`, `30s` or `2 m`; `None` for anything else.
fn duration(value: &str) -> Option<Duration> {
    let digits = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(digits);
    let number: u64 = number.parse().ok()?;
    let (_, millis) = UNITS.iter().find(|(name, _)| *name == unit.trim_start())?;
    Some(Duration::from_millis(number.checked_mul(*millis)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn each_known_directive_sets_its_part_and_others_are_kept_to_be_noted() {
        let read = read([
            "# @no-redirect",
            "// @no-cookie-jar",
            "#@no-log",
            "# @timeout 2 m",
            "# @connection-timeout 500ms",
            "# @name login",
            "# @name=login",
            "// @name\tlogin",
            "# @names",
            "# a comment",
            "@host = x",
            "# @no-auto-encoding",
            "# @timeout soon",
        ]);
        assert_eq!(
            read,
            Directives {
                tag: None,
                no_redirect: true,
                no_cookie_jar: true,
                timeout: Some(Duration::from_secs(120)),
                connection_timeout: Some(Duration::from_millis(500)),
                no_log: true,
                unused: vec![
                    "# @names".into(),
                    "# @no-auto-encoding".into(),
                    "# @timeout soon".into()
                ],
            }
        );
        assert_eq!(
            notes(&read),
            [
                "directive not used: # @names",
                "directive not used: # @no-auto-encoding",
                "directive not used: # @timeout soon"
            ]
        );
        assert_eq!(read_none(), Directives::default());
    }

    fn read_none() -> Directives {
        read(["# just a note", "// @", "#", "GET /a"])
    }

    #[test]
    fn a_timeout_reads_jetbrains_units_and_the_last_one_wins() {
        let timeout = |value: &str| read([format!("# @timeout {value}").as_str()]).timeout;
        assert_eq!(timeout("600"), Some(Duration::from_secs(600)));
        assert_eq!(timeout("600 ms"), Some(Duration::from_millis(600)));
        assert_eq!(timeout("30s"), Some(Duration::from_secs(30)));
        assert_eq!(timeout("2 m"), Some(Duration::from_secs(120)));
        for bad in ["", "m", "2 h", "-1", "1.5", "99999999999999999999"] {
            assert_eq!(timeout(bad), None, "{bad:?}");
        }
        let twice = read(["# @timeout 1", "# @timeout 2"]);
        assert_eq!(twice.timeout, Some(Duration::from_secs(2)));
        assert!(twice.unused.is_empty());
    }

    proptest! {
        /// Every line is either acted on, kept to be noted, or not a directive at all:
        /// reading never drops a directive it doesn't know.
        #[test]
        fn an_unknown_directive_is_always_noted(name in "[a-z][a-z-]{0,12}", value in "[a-z0-9 ]{0,8}") {
            prop_assume!(effect(&name).is_none() && name != "name");
            let line = format!("# @{name} {value}");
            let read = read([line.as_str()]);
            prop_assert_eq!(read.unused, vec![line.trim().to_string()]);
        }

        /// A timeout in any unit is that many milliseconds.
        #[test]
        fn a_timeout_is_its_number_times_its_unit(n in 0u64..1_000_000, unit in 0usize..4, gap in " {0,2}") {
            let (name, millis) = UNITS[unit];
            let gap = if name.is_empty() { "" } else { gap.as_str() };
            prop_assert_eq!(duration(&format!("{n}{gap}{name}")), Some(Duration::from_millis(n * millis)));
        }
    }
}
