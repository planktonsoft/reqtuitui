//! Dynamic variables: `{{$uuid}}`, `{{$timestamp}}`, `{{$random.integer(1, 7)}}` and the
//! rest of the JetBrains HTTP Client and VS Code REST Client built-ins, filled in as a
//! request goes out.
//!
//! The rule: every `{{$...}}` in a request is replaced by a value of its kind, each
//! occurrence its own (so `{{$uuid}}` twice gives two ids), drawn when the request is sent.
//! A name this module doesn't know, or bad arguments, stops the request and says why.
//!
//! Everything here is pure: the clock, the random numbers and the process environment come
//! from a [`Source`], which the shell makes live and the tests make fixed.

use std::collections::HashMap;

use regex::{Captures, Regex};

use crate::models::{ApiRequest, Environment};

/// Where generated values come from.
pub trait Source {
    /// Milliseconds since the Unix epoch, UTC.
    fn now_ms(&self) -> i64;
    /// The next uniformly random 64 bits.
    fn next(&mut self) -> u64;
    /// The process environment variable `name`, if set.
    fn env(&self, name: &str) -> Option<String>;
}

/// One dynamic variable, read from what is inside its `{{ }}`.
#[derive(Debug, Clone, PartialEq)]
pub enum Dynamic {
    /// A random (version 4) UUID.
    Uuid,
    /// The time as `format` writes it, moved by `offset_ms`.
    Time { format: TimeFormat, offset_ms: i64 },
    /// An integer in `from..to`.
    Integer { from: i64, to: i64 },
    /// A number in `from..to`.
    Float { from: f64, to: f64 },
    /// `len` characters drawn from `set`.
    Chars { set: &'static str, len: usize },
    /// A random address at `example.com`.
    Email,
    /// The process environment variable of this name.
    ProcessEnv(String),
}

/// How [`Dynamic::Time`] writes the time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimeFormat {
    /// Unix seconds: `1797240605`
    Unix,
    /// `2026-12-14T09:30:00.123Z`
    Iso8601,
    /// `Mon, 14 Dec 2026 09:30:00 GMT`
    Rfc1123,
}

const LETTERS: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const LOWER: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
/// JetBrains' alphanumeric includes the underscore.
const ALPHANUMERIC: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";
const HEX: &str = "0123456789abcdef";

/// `$randomInt` and friends without bounds, as JetBrains draws them.
const DEFAULT_RANGE: (i64, i64) = (0, 1000);

/// The longest random text one variable makes: a typo such as `(100000000)` should fail,
/// not fill memory.
const MAX_LENGTH: usize = 10_000;

/// The largest bound of `$random.float`.
const MAX_BOUND: f64 = 1e300;

/// A dynamic variable's name and how it reads its arguments.
type Reader = fn(&[&str]) -> Result<Dynamic, String>;

/// Every name, JetBrains' and REST Client's, and how each reads its arguments.
const NAMES: &[(&str, Reader)] = &[
    ("$uuid", |args| no_args(args, Dynamic::Uuid)),
    ("$random.uuid", |args| no_args(args, Dynamic::Uuid)),
    ("$guid", |args| no_args(args, Dynamic::Uuid)),
    ("$timestamp", |args| {
        offset(args).map(|offset_ms| Dynamic::Time {
            format: TimeFormat::Unix,
            offset_ms,
        })
    }),
    ("$isoTimestamp", |args| {
        no_args(
            args,
            Dynamic::Time {
                format: TimeFormat::Iso8601,
                offset_ms: 0,
            },
        )
    }),
    ("$datetime", datetime),
    ("$randomInt", integer),
    ("$random.integer", integer),
    ("$random.float", float),
    ("$random.alphabetic", |args| chars(args, LETTERS)),
    ("$random.alphanumeric", |args| chars(args, ALPHANUMERIC)),
    ("$random.hexadecimal", |args| chars(args, HEX)),
    ("$random.email", |args| no_args(args, Dynamic::Email)),
    ("$processEnv", process_env),
];

/// The units an offset counts in, as REST Client writes them, in milliseconds. Months and
/// years have no fixed length, so they are left out rather than guessed.
const UNITS: &[(&str, i64)] = &[
    ("ms", 1),
    ("s", 1_000),
    ("m", 60_000),
    ("h", 3_600_000),
    ("d", 86_400_000),
    ("w", 604_800_000),
];

// -----------------------------------------
// Reading
// -----------------------------------------

/// The dynamic variable `inner` (what is inside `{{ }}`) names, or why it can't be one;
/// none when `inner` doesn't start with `$`, or is an auth token (`$auth.token("id")`),
/// which the engine fills itself. Arguments come in JetBrains' form,
/// `$random.integer(1, 7)`, or REST Client's, `$randomInt 1 7`.
pub fn parse(inner: &str) -> Option<Result<Dynamic, String>> {
    let inner = inner.trim();
    (inner.starts_with('$') && !inner.starts_with("$auth.")).then(|| {
        let (name, args) = split(inner)?;
        let read = NAMES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, read)| read)
            .ok_or("not a dynamic variable reqtuitui knows")?;
        read(&args)
    })
}

/// `inner`'s name and arguments.
fn split(inner: &str) -> Result<(&str, Vec<&str>), String> {
    match inner.split_once('(') {
        Some((name, rest)) => {
            let args = rest
                .strip_suffix(')')
                .ok_or("a ')' should end the arguments")?;
            let args = args.split(',').map(str::trim).filter(|a| !a.is_empty());
            Ok((name.trim(), args.collect()))
        }
        None => {
            let mut words = inner.split_whitespace();
            let name = words.next().unwrap_or_default();
            Ok((name, words.collect()))
        }
    }
}

fn no_args(args: &[&str], dynamic: Dynamic) -> Result<Dynamic, String> {
    match args {
        [] => Ok(dynamic),
        _ => Err("takes no arguments".into()),
    }
}

/// An offset such as `-1 d`, or none.
fn offset(args: &[&str]) -> Result<i64, String> {
    match args {
        [] => Ok(0),
        [amount, unit] => {
            let amount: i64 = amount
                .parse()
                .map_err(|_| format!("the offset {amount:?} is not a whole number"))?;
            let (_, ms) = UNITS
                .iter()
                .find(|(name, _)| name == unit)
                .ok_or_else(|| format!("the unit {unit:?} is not one of ms, s, m, h, d, w"))?;
            amount
                .checked_mul(*ms)
                .ok_or_else(|| format!("the offset {amount} {unit} is too large"))
        }
        _ => Err("takes an offset as a number and a unit, such as -1 d".into()),
    }
}

/// `$datetime iso8601|rfc1123 [offset unit]`.
fn datetime(args: &[&str]) -> Result<Dynamic, String> {
    let (format, rest) = args
        .split_first()
        .ok_or("needs a format: iso8601 or rfc1123")?;
    let format = match *format {
        "iso8601" => TimeFormat::Iso8601,
        "rfc1123" => TimeFormat::Rfc1123,
        other => return Err(format!("the format {other} is not iso8601 or rfc1123")),
    };
    let offset_ms = offset(rest)?;
    Ok(Dynamic::Time { format, offset_ms })
}

/// An integer range `from to`, or the default one.
fn integer(args: &[&str]) -> Result<Dynamic, String> {
    let (from, to) = bounds(args, DEFAULT_RANGE, number)?;
    Ok(Dynamic::Integer { from, to })
}

/// A number range `from to`, or the default one.
fn float(args: &[&str]) -> Result<Dynamic, String> {
    let default = (DEFAULT_RANGE.0 as f64, DEFAULT_RANGE.1 as f64);
    let (from, to) = bounds(args, default, decimal)?;
    Ok(Dynamic::Float { from, to })
}

/// Two bounds `from to` read by `read`, `from` below `to`; `default` when there are none.
fn bounds<T: PartialOrd + std::fmt::Display>(
    args: &[&str],
    default: (T, T),
    read: fn(&str) -> Result<T, String>,
) -> Result<(T, T), String> {
    let (from, to) = match args {
        [] => default,
        [from, to] => (read(from)?, read(to)?),
        _ => return Err("takes two bounds, from and to, or none".into()),
    };
    match from < to {
        true => Ok((from, to)),
        false => Err(format!("{from} is not below {to}")),
    }
}

fn number(text: &str) -> Result<i64, String> {
    text.parse()
        .map_err(|_| format!("{text:?} is not a whole number"))
}

/// A number small enough that the width of any range of them is finite too.
fn decimal(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .ok()
        .filter(|n| n.abs() <= MAX_BOUND)
        .ok_or_else(|| format!("{text:?} is not a number between -1e300 and 1e300"))
}

/// A length, for text drawn from `set`.
fn chars(args: &[&str], set: &'static str) -> Result<Dynamic, String> {
    let [len] = args else {
        return Err("takes the length".into());
    };
    match len.parse::<usize>() {
        Ok(len) if len <= MAX_LENGTH => Ok(Dynamic::Chars { set, len }),
        _ => Err(format!(
            "the length {len:?} is not a number up to {MAX_LENGTH}"
        )),
    }
}

/// `$processEnv NAME`.
fn process_env(args: &[&str]) -> Result<Dynamic, String> {
    match args {
        [name] => Ok(Dynamic::ProcessEnv(name.to_string())),
        _ => Err("takes the name of an environment variable".into()),
    }
}

// -----------------------------------------
// Making values
// -----------------------------------------

/// A value of the kind `dynamic` names, drawn from `source`, or why there is none.
pub fn value(dynamic: &Dynamic, source: &mut impl Source) -> Result<String, String> {
    match dynamic {
        Dynamic::Uuid => Ok(uuid(source)),
        Dynamic::Time { format, offset_ms } => Ok(time(*format, moved(source, *offset_ms))),
        Dynamic::Integer { from, to } => Ok(between(*from, *to, source.next()).to_string()),
        Dynamic::Float { from, to } => Ok((from + unit(source.next()) * (to - from)).to_string()),
        Dynamic::Chars { set, len } => Ok(text(set, *len, source)),
        Dynamic::Email => Ok(format!("{}@example.com", text(LOWER, 10, source))),
        Dynamic::ProcessEnv(name) => source.env(name).ok_or_else(|| format!("{name} is not set")),
    }
}

/// The source's clock moved by `offset_ms`.
fn moved(source: &impl Source, offset_ms: i64) -> i64 {
    source.now_ms().saturating_add(offset_ms)
}

/// A version 4 UUID from 128 random bits.
fn uuid(source: &mut impl Source) -> String {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&source.next().to_be_bytes());
    bytes[8..].copy_from_slice(&source.next().to_be_bytes());
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// An integer in `from..to` from 64 random bits. The modulo leans toward small values by at
/// most `(to - from) / 2^64`, too little to matter for test data.
fn between(from: i64, to: i64, bits: u64) -> i64 {
    let span = (i128::from(to) - i128::from(from)) as u128;
    let pick = u128::from(bits) % span;
    (i128::from(from) + pick as i128) as i64
}

/// A number in `0..1` from the top 53 random bits, the precision of an `f64`.
fn unit(bits: u64) -> f64 {
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

/// `len` characters drawn from `set`.
fn text(set: &str, len: usize, source: &mut impl Source) -> String {
    let set = set.as_bytes();
    (0..len)
        .map(|_| char::from(set[(source.next() % set.len() as u64) as usize]))
        .collect()
}

/// The instant `ms` after the Unix epoch, as `format` writes it, in UTC.
fn time(format: TimeFormat, ms: i64) -> String {
    let (secs, millis) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, time) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = crate::history::civil_from_days(days);
    let (h, m, s) = (time / 3600, time % 3600 / 60, time % 60);
    match format {
        TimeFormat::Unix => secs.to_string(),
        TimeFormat::Iso8601 => {
            format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{millis:03}Z")
        }
        TimeFormat::Rfc1123 => {
            // 1970-01-01 was a Thursday.
            let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];
            let month = MONTHS[(month - 1) as usize];
            format!("{weekday}, {day:02} {month} {year:04} {h:02}:{m:02}:{s:02} GMT")
        }
    }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

// -----------------------------------------
// Filling
// -----------------------------------------

/// `text` with every `{{$...}}` replaced by a fresh value from `source`, or why the first
/// that can't be filled can't; other `{{placeholders}}` are left as they are. Times are
/// read in UTC, and number ranges are half-open: `$randomInt 1 10` gives 1 to 9.
pub fn fill(text: &str, source: &mut impl Source) -> Result<String, String> {
    let mut failure = None;
    let filled = placeholder().replace_all(text, |caps: &Captures| {
        let made = parse(&caps[1]).map(|dynamic| dynamic.and_then(|d| value(&d, source)));
        match made {
            Some(Ok(value)) => value,
            Some(Err(why)) => {
                failure.get_or_insert_with(|| format!("{}: {why}", &caps[0]));
                caps[0].to_string()
            }
            None => caps[0].to_string(),
        }
    });
    match failure {
        Some(why) => Err(why),
        None => Ok(filled.into_owned()),
    }
}

/// `req` with dynamic variables filled into its URL, headers and body, or why one can't be.
pub fn fill_request(mut req: ApiRequest, source: &mut impl Source) -> Result<ApiRequest, String> {
    req.url = crate::sent_url::fill_each(&req.url, |p| fill(p, source))?;
    let mut headers = HashMap::with_capacity(req.headers.len());
    for (name, value) in std::mem::take(&mut req.headers) {
        headers.insert(fill(&name, source)?, fill(&value, source)?);
    }
    req.headers = headers;
    if let Some(body) = &req.body.content {
        req.body.content = Some(fill(body, source)?);
    }
    Ok(req)
}

/// `req` and `env` as they go out: with fresh values for their dynamic variables, or why
/// one can't be filled. The engine fills the environment in later, so the environment's
/// values are filled here too. Times are UTC; number ranges include `from` but not `to`.
pub fn for_send(
    req: ApiRequest,
    env: Option<Environment>,
    source: &mut impl Source,
) -> Result<(ApiRequest, Option<Environment>), String> {
    let req = fill_request(req, source)?;
    let env = env.map(|env| fill_environment(env, source)).transpose()?;
    Ok((req, env))
}

/// `env` with dynamic variables filled into its values, so `"id": "{{$uuid}}"` in an env
/// file gives a fresh id; each variable is filled once per request.
pub fn fill_environment(
    mut env: Environment,
    source: &mut impl Source,
) -> Result<Environment, String> {
    for variable in &mut env.variables {
        variable.value = fill(&variable.value, source)
            .map_err(|why| format!("environment variable {}: {why}", variable.key))?;
    }
    Ok(env)
}

/// `{{ ... }}`, as the environment's substitution reads it.
fn placeholder() -> &'static Regex {
    static PLACEHOLDER: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PLACEHOLDER.get_or_init(|| Regex::new(r"\{\{(.+?)\}\}").expect("a valid regex"))
}

// -----------------------------------------
// The live source
// -----------------------------------------

/// The real clock, the operating system's random numbers and the process environment.
pub struct Live {
    now_ms: i64,
}

impl Live {
    /// A source whose clock reads now, for one request: every time variable in it agrees.
    pub fn now() -> Self {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        Self { now_ms }
    }
}

impl Source for Live {
    fn now_ms(&self) -> i64 {
        self.now_ms
    }

    fn next(&mut self) -> u64 {
        // A v4 UUID is 122 bits from the OS's random source, without a new dependency.
        uuid::Uuid::new_v4().as_u64_pair().0
    }

    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A fixed clock, a counting "random" source and one environment variable.
    struct Fixed {
        now_ms: i64,
        bits: u64,
    }

    impl Source for Fixed {
        fn now_ms(&self) -> i64 {
            self.now_ms
        }
        fn next(&mut self) -> u64 {
            // A step that visits every residue, so draws differ.
            self.bits = self
                .bits
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            self.bits
        }
        fn env(&self, name: &str) -> Option<String> {
            (name == "HOME_TEAM").then(|| "blue".to_string())
        }
    }

    /// 2026-12-14T09:30:05.123Z, a Monday.
    const NOW: i64 = 1_797_240_605_123;

    fn fixed() -> Fixed {
        Fixed {
            now_ms: NOW,
            bits: 7,
        }
    }

    fn request(url: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "r".into(),
            name: "r".into(),
            url: url.into(),
            method: crate::models::HttpMethod::POST,
            headers: HashMap::new(),
            body: crate::models::RequestBody {
                body_type: crate::models::BodyType::RawJson,
                content: None,
            },
            response_handlers: vec![],
            pre_request: vec![],
            save_to: None,
            directives: Default::default(),
        }
    }

    fn made(inner: &str) -> Result<String, String> {
        parse(inner)
            .expect("a dynamic variable")
            .and_then(|d| value(&d, &mut fixed()))
    }

    #[test]
    fn each_name_reads_its_arguments_in_either_form() {
        let cases: &[(&str, Dynamic)] = &[
            ("$uuid", Dynamic::Uuid),
            ("$random.uuid", Dynamic::Uuid),
            (" $guid ", Dynamic::Uuid),
            (
                "$timestamp",
                Dynamic::Time {
                    format: TimeFormat::Unix,
                    offset_ms: 0,
                },
            ),
            (
                "$timestamp -1 d",
                Dynamic::Time {
                    format: TimeFormat::Unix,
                    offset_ms: -86_400_000,
                },
            ),
            (
                "$timestamp 90 s",
                Dynamic::Time {
                    format: TimeFormat::Unix,
                    offset_ms: 90_000,
                },
            ),
            (
                "$isoTimestamp",
                Dynamic::Time {
                    format: TimeFormat::Iso8601,
                    offset_ms: 0,
                },
            ),
            (
                "$datetime rfc1123",
                Dynamic::Time {
                    format: TimeFormat::Rfc1123,
                    offset_ms: 0,
                },
            ),
            (
                "$datetime iso8601 2 h",
                Dynamic::Time {
                    format: TimeFormat::Iso8601,
                    offset_ms: 7_200_000,
                },
            ),
            ("$randomInt", Dynamic::Integer { from: 0, to: 1000 }),
            ("$randomInt -5 5", Dynamic::Integer { from: -5, to: 5 }),
            ("$random.integer(1, 7)", Dynamic::Integer { from: 1, to: 7 }),
            ("$random.integer()", Dynamic::Integer { from: 0, to: 1000 }),
            (
                "$random.float(0.5, 1.5)",
                Dynamic::Float { from: 0.5, to: 1.5 },
            ),
            (
                "$random.float",
                Dynamic::Float {
                    from: 0.0,
                    to: 1000.0,
                },
            ),
            (
                "$random.alphabetic(3)",
                Dynamic::Chars {
                    set: LETTERS,
                    len: 3,
                },
            ),
            (
                "$random.alphanumeric(0)",
                Dynamic::Chars {
                    set: ALPHANUMERIC,
                    len: 0,
                },
            ),
            (
                "$random.hexadecimal(8)",
                Dynamic::Chars { set: HEX, len: 8 },
            ),
            ("$random.email", Dynamic::Email),
            (
                "$processEnv HOME_TEAM",
                Dynamic::ProcessEnv("HOME_TEAM".into()),
            ),
            (
                "$timestamp 1 ms",
                Dynamic::Time {
                    format: TimeFormat::Unix,
                    offset_ms: 1,
                },
            ),
            (
                "$timestamp 1 m",
                Dynamic::Time {
                    format: TimeFormat::Unix,
                    offset_ms: 60_000,
                },
            ),
            (
                "$timestamp 1 w",
                Dynamic::Time {
                    format: TimeFormat::Unix,
                    offset_ms: 604_800_000,
                },
            ),
        ];
        for (inner, expected) in cases {
            assert_eq!(parse(inner), Some(Ok(expected.clone())), "{inner}");
        }
        assert_eq!(parse("host"), None, "not a dynamic variable");
        assert_eq!(parse("login.response.body.$.token"), None);
        assert_eq!(parse("$auth.token(\"api\")"), None, "the engine's");
    }

    #[test]
    fn a_name_or_arguments_it_cannot_read_say_why() {
        let unknown = "not a dynamic variable reqtuitui knows";
        let bounds = "takes two bounds, from and to, or none";
        let length = |n: &str| format!("the length \"{n}\" is not a number up to 10000");
        let cases = [
            ("$uuidd", unknown.to_string()),
            ("$random.name", unknown.to_string()),
            ("$uuid 1", "takes no arguments".into()),
            ("$random.email(1)", "takes no arguments".into()),
            ("$isoTimestamp x", "takes no arguments".into()),
            (
                "$random.integer(1, 7",
                "a ')' should end the arguments".into(),
            ),
            ("$random.integer(7, 1)", "7 is not below 1".into()),
            ("$random.integer(1, 1)", "1 is not below 1".into()),
            ("$randomInt 1", bounds.into()),
            ("$randomInt a 2", "\"a\" is not a whole number".into()),
            ("$random.float(2, 1)", "2 is not below 1".into()),
            (
                "$random.float(1, x)",
                "\"x\" is not a number between -1e300 and 1e300".into(),
            ),
            (
                "$random.float(1, inf)",
                "\"inf\" is not a number between -1e300 and 1e300".into(),
            ),
            ("$random.float(1)", bounds.into()),
            ("$random.alphabetic()", "takes the length".into()),
            ("$random.hexadecimal(-1)", length("-1")),
            ("$random.hexadecimal(10001)", length("10001")),
            (
                "$timestamp 1",
                "takes an offset as a number and a unit, such as -1 d".into(),
            ),
            (
                "$timestamp x d",
                "the offset \"x\" is not a whole number".into(),
            ),
            (
                "$timestamp 1 M",
                "the unit \"M\" is not one of ms, s, m, h, d, w".into(),
            ),
            (
                "$timestamp 9223372036854775807 d",
                "the offset 9223372036854775807 d is too large".into(),
            ),
            ("$datetime", "needs a format: iso8601 or rfc1123".into()),
            (
                "$datetime \"YYYY\"",
                "the format \"YYYY\" is not iso8601 or rfc1123".into(),
            ),
            (
                "$processEnv",
                "takes the name of an environment variable".into(),
            ),
        ];
        for (inner, why) in cases {
            assert_eq!(parse(inner), Some(Err(why)), "{inner}");
        }
    }

    #[test]
    fn values_follow_the_clock_and_the_environment() {
        assert_eq!(made("$timestamp"), Ok("1797240605".into()));
        assert_eq!(made("$timestamp -1 d"), Ok("1797154205".into()));
        assert_eq!(made("$isoTimestamp"), Ok("2026-12-14T09:30:05.123Z".into()));
        assert_eq!(
            made("$datetime rfc1123"),
            Ok("Mon, 14 Dec 2026 09:30:05 GMT".into())
        );
        assert_eq!(
            made("$datetime iso8601 -1 w"),
            Ok("2026-12-07T09:30:05.123Z".into())
        );
        assert_eq!(made("$processEnv HOME_TEAM"), Ok("blue".into()));
        let id = made("$guid").unwrap();
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
        let n: f64 = made("$random.float(0.5, 0.75)").unwrap().parse().unwrap();
        assert!((0.5..0.75).contains(&n), "{n}");
        let hex = made("$random.hexadecimal(12)").unwrap();
        assert!(
            hex.len() == 12 && hex.chars().all(|c| HEX.contains(c)),
            "{hex}"
        );
        assert_eq!(
            made("$random.float(1, 1e301)").unwrap_err(),
            "\"1e301\" is not a number between -1e300 and 1e300"
        );
        assert_eq!(made("$processEnv NOPE"), Err("NOPE is not set".into()));
        // Before the epoch too: 1969-12-31T23:59:59.999Z was a Wednesday.
        assert_eq!(time(TimeFormat::Iso8601, -1), "1969-12-31T23:59:59.999Z");
        assert_eq!(
            time(TimeFormat::Rfc1123, -1),
            "Wed, 31 Dec 1969 23:59:59 GMT"
        );
    }

    #[test]
    fn a_text_fills_each_dynamic_variable_afresh_and_leaves_the_rest() {
        let filled = fill("{{$uuid}} {{host}} {{ $uuid }}", &mut fixed()).unwrap();
        let words: Vec<&str> = filled.split(' ').collect();
        assert_eq!(words[1], "{{host}}");
        assert_ne!(words[0], words[2], "each occurrence its own value");
        for id in [words[0], words[2]] {
            let id = uuid::Uuid::parse_str(id).unwrap();
            assert_eq!(id.get_version_num(), 4);
        }
        let err = fill("a {{$nope}} b {{$uuid 1}}", &mut fixed()).unwrap_err();
        assert_eq!(
            err, "{{$nope}}: not a dynamic variable reqtuitui knows",
            "the first"
        );
        let email = made("$random.email").unwrap();
        let (user, domain) = email.split_once('@').unwrap();
        assert_eq!(domain, "example.com");
        assert!(
            user.len() == 10 && user.chars().all(|c| LOWER.contains(c)),
            "{email}"
        );
    }

    #[test]
    fn a_request_and_an_environment_are_filled_everywhere_they_send_text() {
        let mut req = request("http://h/{{$randomInt 5 6}}");
        req.headers
            .insert("X-{{$randomInt 1 2}}".into(), "{{$randomInt 2 3}}".into());
        req.body.content = Some("{\"n\": {{$randomInt 3 4}}}".into());
        let req = fill_request(req, &mut fixed()).unwrap();
        assert_eq!(crate::sent_url::sent(&req.url), "http://h/5");
        assert_eq!(req.headers.get("X-1").map(String::as_str), Some("2"));
        assert_eq!(req.body.content.as_deref(), Some("{\"n\": 3}"));
        let bad = request("{{$nope}}");
        assert!(fill_request(bad, &mut fixed()).is_err());
        for (name, value) in [("{{$nope}}", "v"), ("n", "{{$nope}}")] {
            let mut bad = request("");
            bad.headers.insert(name.into(), value.into());
            assert!(fill_request(bad, &mut fixed()).is_err(), "{name}: {value}");
        }
        let mut bad = request("");
        bad.body.content = Some("{{$nope}}".into());
        assert!(fill_request(bad, &mut fixed()).is_err());

        let env = Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "e".into(),
            name: "e".into(),
            variables: vec![crate::models::EnvVariable {
                key: "id".into(),
                value: "u-{{$randomInt 9 10}}".into(),
                enabled: true,
                private: false,
            }],
            accept_invalid_certs: false,
            auth: Default::default(),
        };
        let filled = fill_environment(env.clone(), &mut fixed()).unwrap();
        assert_eq!(filled.variables[0].value, "u-9");
        let mut broken = env;
        broken.variables[0].value = "{{$nope}}".into();
        assert_eq!(
            fill_environment(broken, &mut fixed()).unwrap_err(),
            "environment variable id: {{$nope}}: not a dynamic variable reqtuitui knows"
        );
    }

    #[test]
    fn the_live_source_reads_the_clock_and_draws_new_bits() {
        let mut live = Live::now();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert!((now - live.now_ms()).abs() < 60_000);
        assert_ne!(live.next(), live.next());
        assert_eq!(live.env("REQTUITUI_SURELY_UNSET_VARIABLE"), None);
        assert!(live.env("PATH").is_some());
    }

    /// Hands out the given bits in order.
    struct Scripted(Vec<u64>);

    impl Source for Scripted {
        fn now_ms(&self) -> i64 {
            0
        }
        fn next(&mut self) -> u64 {
            self.0.remove(0)
        }
        fn env(&self, _: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn a_uuid_is_its_random_bits_in_order_marked_version_4() {
        let mut bits = Scripted(vec![0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210]);
        // Byte 6 takes the version (4) and byte 8 the variant (10xx) over the drawn bits.
        assert_eq!(uuid(&mut bits), "01234567-89ab-4def-bedc-ba9876543210");
    }

    #[test]
    fn the_unit_number_uses_the_top_53_bits() {
        assert_eq!(unit(0), 0.0);
        assert_eq!(unit(1 << 63), 0.5);
        assert_eq!(unit(u64::MAX), 1.0 - f64::EPSILON / 2.0);
        assert_eq!(unit((1 << 11) - 1), 0.0, "the low 11 bits don't count");
    }

    proptest! {
        #[test]
        fn integers_stay_in_their_range(from in any::<i64>(), span in 1u64.., bits in any::<u64>()) {
            let to = from.saturating_add(i64::try_from(span).unwrap_or(i64::MAX));
            prop_assume!(from < to);
            let n = between(from, to, bits);
            prop_assert!(from <= n && n < to, "{from} <= {n} < {to}");
        }

        #[test]
        fn floats_stay_in_their_range(from in -1e9f64..1e9, width in 1e-6f64..1e9, bits in any::<u64>()) {
            let u = unit(bits);
            prop_assert!((0.0..1.0).contains(&u));
            let n = from + u * width;
            prop_assert!(from <= n && n <= from + width);
        }

        #[test]
        fn random_text_has_its_length_and_its_set(len in 0usize..64, seed in any::<u64>(), set in 0usize..3) {
            let set = [LETTERS, ALPHANUMERIC, HEX][set];
            let made = text(set, len, &mut Fixed { now_ms: 0, bits: seed });
            prop_assert_eq!(made.chars().count(), len);
            prop_assert!(made.chars().all(|c| set.contains(c)));
        }

        #[test]
        fn dates_agree_with_the_history_clock(ms in -10_000_000_000_000i64..10_000_000_000_000) {
            let iso = time(TimeFormat::Iso8601, ms);
            let seconds = crate::history::utc(ms.div_euclid(1000));
            // `YYYY-MM-DD HH:MM:SSZ` and `YYYY-MM-DDTHH:MM:SS.mmmZ` share the date and time.
            prop_assert_eq!(&iso[..10], &seconds[..10]);
            prop_assert_eq!(&iso[11..19], &seconds[11..19]);
            let rfc = time(TimeFormat::Rfc1123, ms);
            prop_assert!(rfc.ends_with(" GMT") && rfc.len() == 29, "{}", rfc);
        }

        #[test]
        fn text_without_dynamic_variables_is_left_as_it_is(text in "[a-z{} $.]{0,40}") {
            // Any blanks may stand between the braces and the `$`.
            let dynamic = regex::Regex::new(r"\{\{\s*\$").unwrap();
            prop_assume!(!dynamic.is_match(&text));
            prop_assert_eq!(fill(&text, &mut fixed()), Ok(text.clone()));
        }
    }
}
