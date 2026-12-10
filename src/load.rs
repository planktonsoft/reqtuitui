//! `reqtuitui load`: one request of a `.http` file sent at a fixed rate for a fixed time,
//! for a smoke-load step in CI.
//!
//! The rule: `load <file>#<name> --rate N/s --duration T` sends the requests `name` reads
//! from once, as `send` does, then schedules `name` at `start + i / rate` for every `i` that
//! falls inside `T`, and times each from its scheduled moment, so a slow server cannot hide
//! its delay by slowing the client down (an open model). A request scheduled while
//! `--max-in-flight` requests are still waiting is skipped and counted: the client, not the
//! server, was the limit then. An error is a request that got no answer or an answer with
//! status 400 or above. Latency percentiles are over the answered requests. The run passes
//! when every threshold given holds; it exits 0 then, 1 when one fails, 2 when it could not
//! start.

use std::fmt;
use std::time::Duration;

use serde_json::{Value, json};

use crate::run;
use crate::send;

pub const USAGE: &str = "\
usage: reqtuitui load [options] <file>#<request name> --rate <n>/s --duration <time>

Sends the named request of a .http file at a fixed rate for a fixed time, after sending
the requests it reads a response from once, and prints the latency percentiles and the
error rate. Exits 1 if a threshold fails (2 if the load could not start).

load:
  --rate <n>/s | <n>/m       requests per second or per minute (required)
  --duration <time>          how long to send, e.g. 30s, 500ms, 2m (required)
  --max-in-flight <n>        requests waiting at once before more are skipped (default 256)

thresholds (each fails the run when exceeded):
  --p50, --p90, --p95, --p99, --max <time>
                             latency of the answered requests, e.g. --p95 300ms
  --max-errors <percent>     share of requests with no answer or status >= 400, e.g. 1%

options:
  --env <name>               environment from http-client.env.json and
                             http-client.private.env.json
  --env-file <path>          shared environments file (default: next to the file)
  --private-env-file <path>  private environments file (default: next to the file)
  --json                     the report as one JSON object
  -h, --help                 show this help";

/// The version of the `--json` report. A new version only adds fields.
pub const JSON_VERSION: u32 = 1;

/// Requests waiting at once before more are skipped, unless `--max-in-flight` says.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 256;

// -----------------------------------------
// Values only their parsers build
// -----------------------------------------

/// Requests per period: `count` every `per`. Both are above zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    count: u64,
    per: Duration,
}

impl Rate {
    /// The rate `text` gives as `<n>/s` or `<n>/m`, e.g. `50/s`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad = || format!("rate {text:?} is not <n>/s or <n>/m, e.g. 50/s");
        let (count, unit) = text.split_once('/').ok_or_else(bad)?;
        let per = match unit {
            "s" => Duration::from_secs(1),
            "m" => Duration::from_secs(60),
            _ => return Err(bad()),
        };
        match count.parse::<u64>() {
            Ok(count) if count > 0 => Ok(Self { count, per }),
            _ => Err(bad()),
        }
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unit = if self.per.as_secs() == 60 { "m" } else { "s" };
        write!(f, "{}/{unit}", self.count)
    }
}

/// Builds a length of time from a count of one unit.
type Unit = fn(u64) -> Duration;

/// A length of time written `500ms`, `30s` or `2m`, above zero.
pub fn parse_time(text: &str) -> Result<Duration, String> {
    let bad = || format!("time {text:?} is not a whole number of ms, s or m, e.g. 30s");
    let units: [(&str, Unit); 3] = [
        ("ms", Duration::from_millis),
        ("s", Duration::from_secs),
        ("m", |n| Duration::from_secs(n * 60)),
    ];
    let (number, unit) = units
        .iter()
        .find_map(|(suffix, unit)| text.strip_suffix(suffix).map(|n| (n, unit)))
        .ok_or_else(bad)?;
    match number.parse::<u64>() {
        Ok(n) if n > 0 => Ok(unit(n)),
        _ => Err(bad()),
    }
}

/// A share from 0% to 100%.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Percent(f64);

impl Percent {
    /// The share `text` gives as a percentage from `0%` to `100%`, e.g. `0.5%`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value = text.strip_suffix('%').and_then(|n| n.parse::<f64>().ok());
        match value {
            Some(p) if (0.0..=100.0).contains(&p) => Ok(Self(p)),
            _ => Err(format!(
                "{text:?} is not a percentage from 0% to 100%, e.g. 1%"
            )),
        }
    }
}

impl fmt::Display for Percent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.0)
    }
}

// -----------------------------------------
// Command line
// -----------------------------------------

/// A latency statistic: the percentile it is, 100 for the slowest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat(u32);

/// Each statistic the report shows and a threshold can bound: its name and percentile.
pub const STATS: [(&str, Stat); 5] = [
    ("p50", Stat(50)),
    ("p90", Stat(90)),
    ("p95", Stat(95)),
    ("p99", Stat(99)),
    ("max", Stat(100)),
];

/// A bound the run must keep.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Threshold {
    /// The statistic, by its index in [`STATS`], at most this long.
    Latency(usize, Duration),
    /// At most this share of the sent requests are errors.
    Errors(Percent),
}

/// What `reqtuitui load` was asked to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Load(Box<Options>),
}

/// The request to load and how.
#[derive(Debug, PartialEq)]
pub struct Options {
    /// The file, request name (always set) and environment, as `send` reads them.
    pub target: send::Options,
    pub rate: Rate,
    pub duration: Duration,
    pub max_in_flight: usize,
    pub thresholds: Vec<Threshold>,
    pub json: bool,
}

/// The load options read so far; the rest go to `send`'s parser.
#[derive(Default)]
struct Read {
    rate: Option<Rate>,
    duration: Option<Duration>,
    max_in_flight: Option<usize>,
    thresholds: Vec<Threshold>,
    json: bool,
    rest: Vec<String>,
}

/// The `send` options that take a value, which is forwarded with them.
const SEND_VALUED: [&str; 3] = ["--env", "--env-file", "--private-env-file"];

/// The command `args`, the words after `load`, ask for, or why they can't be read.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut read = Read::default();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match run::option(word) {
            Some(("-h" | "--help", _)) => return Ok(Command::Help),
            Some((name, inline)) => read_option(&mut read, word, name, inline, &mut words)?,
            None => read.rest.push(word.clone()),
        }
    }
    finish(read).map(|options| Command::Load(Box::new(options)))
}

/// Reads option `name` (the word `word`) into `read`, taking its value from `inline` or
/// the next of `words`.
fn read_option<'a>(
    read: &mut Read,
    word: &str,
    name: &str,
    inline: Option<&str>,
    words: &mut impl Iterator<Item = &'a String>,
) -> Result<(), String> {
    if name == "--json" {
        return json_flag(read, inline);
    }
    if SEND_VALUED.contains(&name) {
        forward(read, word, inline, words);
        return Ok(());
    }
    let (_, set) = LOAD_OPTIONS
        .iter()
        .find(|(option, _)| *option == name)
        .ok_or(format!("unknown option {name}"))?;
    let value = match inline {
        Some(value) => value.to_string(),
        None => words
            .next()
            .cloned()
            .ok_or(format!("{name} needs a value"))?,
    };
    set(read, &value).map_err(|e| format!("{name}: {e}"))
}

/// Turns on `--json`, which takes no value.
fn json_flag(read: &mut Read, inline: Option<&str>) -> Result<(), String> {
    match inline {
        None => {
            read.json = true;
            Ok(())
        }
        Some(_) => Err("--json takes no value".into()),
    }
}

/// Hands a `send` option and its value to `send`'s parser.
fn forward<'a>(
    read: &mut Read,
    word: &str,
    inline: Option<&str>,
    words: &mut impl Iterator<Item = &'a String>,
) {
    read.rest.push(word.to_string());
    if inline.is_none() {
        read.rest.extend(words.next().cloned());
    }
}

/// Stores an option's value in the options read so far, or says why it can't.
type Setter = fn(&mut Read, &str) -> Result<(), String>;

/// The options `load` adds to `send`'s, each with what it stores. The latency thresholds
/// follow [`STATS`]' order.
const LOAD_OPTIONS: [(&str, Setter); 9] = [
    ("--rate", |read, v| {
        read.rate = Some(Rate::parse(v)?);
        Ok(())
    }),
    ("--duration", |read, v| {
        read.duration = Some(parse_time(v)?);
        Ok(())
    }),
    ("--max-in-flight", |read, v| {
        read.max_in_flight = Some(positive(v)?);
        Ok(())
    }),
    ("--max-errors", |read, v| {
        bound(read, Threshold::Errors(Percent::parse(v)?))
    }),
    ("--p50", |read, v| {
        bound(read, Threshold::Latency(0, parse_time(v)?))
    }),
    ("--p90", |read, v| {
        bound(read, Threshold::Latency(1, parse_time(v)?))
    }),
    ("--p95", |read, v| {
        bound(read, Threshold::Latency(2, parse_time(v)?))
    }),
    ("--p99", |read, v| {
        bound(read, Threshold::Latency(3, parse_time(v)?))
    }),
    ("--max", |read, v| {
        bound(read, Threshold::Latency(4, parse_time(v)?))
    }),
];

/// Adds `threshold` to those read.
fn bound(read: &mut Read, threshold: Threshold) -> Result<(), String> {
    read.thresholds.push(threshold);
    Ok(())
}

/// `value` as a whole number above zero.
fn positive(value: &str) -> Result<usize, String> {
    match value.parse::<usize>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("{value:?} is not a whole number above 0")),
    }
}

/// The options `read` holds, once the required ones are there.
fn finish(read: Read) -> Result<Options, String> {
    let target = match send::parse_args(&read.rest)? {
        send::Command::Send(target) => target,
        send::Command::Help => unreachable!("help is caught before send's parser runs"),
    };
    if target.name.is_none() {
        let file = target.file.display();
        return Err(format!("name the request to load: {file}#<request name>"));
    }
    Ok(Options {
        target,
        rate: read.rate.ok_or("--rate is required, e.g. --rate 50/s")?,
        duration: read
            .duration
            .ok_or("--duration is required, e.g. --duration 30s")?,
        max_in_flight: read.max_in_flight.unwrap_or(DEFAULT_MAX_IN_FLIGHT),
        thresholds: read.thresholds,
        json: read.json,
    })
}

// -----------------------------------------
// Schedule
// -----------------------------------------

/// How many requests `rate` schedules inside `duration`: those at `i / rate` before its end.
pub fn scheduled(rate: Rate, duration: Duration) -> u64 {
    let count = duration.as_nanos() * u128::from(rate.count);
    let per = rate.per.as_nanos();
    // A request falling exactly on the end is outside it.
    u64::try_from(count.div_ceil(per)).unwrap_or(u64::MAX)
}

/// When request `i` is due, after the start.
pub fn due(rate: Rate, i: u64) -> Duration {
    let nanos = rate.per.as_nanos() * u128::from(i) / u128::from(rate.count);
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

// -----------------------------------------
// Results
// -----------------------------------------

/// What came of one scheduled request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sample {
    /// Answered with this status, this long after it was due.
    Answered { status: u16, latency: Duration },
    /// No answer: the connection, the send or reading the body failed.
    Failed,
    /// Not sent: `--max-in-flight` requests were still waiting when it was due.
    Skipped,
}

/// The latency of `sample`, if it was answered.
fn latency(sample: &Sample) -> Option<Duration> {
    match sample {
        Sample::Answered { latency, .. } => Some(*latency),
        _ => None,
    }
}

/// The value at percentile `p` (1 to 100) of `sorted`, by nearest rank: the smallest value
/// that at least `p` percent of the values are at or below. `None` when there are none.
pub fn percentile(sorted: &[Duration], p: u32) -> Option<Duration> {
    let n = sorted.len();
    let rank = (n * p as usize).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

/// What a load run came to.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub scheduled: usize,
    pub skipped: usize,
    pub failed: usize,
    pub status_errors: usize,
    /// Each statistic of [`STATS`], in order, over the answered requests; empty when none were.
    pub latencies: Vec<Duration>,
    /// From the start until the last request was sent, and at least the duration asked for.
    pub elapsed: Duration,
}

impl Summary {
    /// Summarises `samples`, taken over `elapsed`.
    pub fn of(samples: &[Sample], elapsed: Duration) -> Self {
        let count = |keep: fn(&Sample) -> bool| samples.iter().filter(|s| keep(s)).count();
        let mut sorted: Vec<Duration> = samples.iter().filter_map(latency).collect();
        sorted.sort_unstable();
        Self {
            scheduled: samples.len(),
            skipped: count(|s| *s == Sample::Skipped),
            failed: count(|s| *s == Sample::Failed),
            status_errors: count(
                |s| matches!(s, Sample::Answered { status, .. } if *status >= 400),
            ),
            latencies: STATS
                .iter()
                .filter_map(|(_, Stat(p))| percentile(&sorted, *p))
                .collect(),
            elapsed,
        }
    }

    /// The requests sent: those scheduled and not skipped.
    pub fn sent(&self) -> usize {
        self.scheduled - self.skipped
    }

    /// The errors: the sent requests with no answer or a status of 400 or above.
    pub fn errors(&self) -> usize {
        self.failed + self.status_errors
    }

    /// The share of the sent requests that were errors, in percent; 100 when none were sent,
    /// as a run that sent nothing has shown nothing to be right.
    pub fn error_percent(&self) -> f64 {
        match self.sent() {
            0 => 100.0,
            sent => self.errors() as f64 * 100.0 / sent as f64,
        }
    }

    /// The requests sent per second over the run.
    pub fn achieved(&self) -> f64 {
        match self.elapsed.as_secs_f64() {
            secs if secs > 0.0 => self.sent() as f64 / secs,
            _ => 0.0,
        }
    }
}

/// What came of a request sent `latency` before its answer, `answer` its status, or `Err`
/// when it got none.
pub fn sample(answer: Result<u16, ()>, latency: Duration) -> Sample {
    match answer {
        Ok(status) => Sample::Answered { status, latency },
        Err(()) => Sample::Failed,
    }
}

// -----------------------------------------
// Thresholds
// -----------------------------------------

/// Each of `thresholds` that `summary` breaks, as a line saying how.
pub fn broken(summary: &Summary, thresholds: &[Threshold]) -> Vec<String> {
    thresholds
        .iter()
        .filter_map(|threshold| breach(summary, *threshold))
        .collect()
}

/// How `summary` breaks `threshold`, if it does.
fn breach(summary: &Summary, threshold: Threshold) -> Option<String> {
    match threshold {
        Threshold::Latency(index, bound) => {
            let name = STATS[index].0;
            match summary.latencies.get(index) {
                None => Some(format!("{name}: no answered requests to measure")),
                Some(&got) if got > bound => {
                    Some(format!("{name} {} > {}", millis(got), millis(bound)))
                }
                Some(_) => None,
            }
        }
        Threshold::Errors(Percent(bound)) => {
            let got = summary.error_percent();
            (got > bound).then(|| format!("errors {got:.2}% > {bound}%"))
        }
    }
}

// -----------------------------------------
// Report
// -----------------------------------------

/// What was loaded, for the report's first line: the request's name and target.
pub struct Loaded<'a> {
    pub name: &'a str,
    pub target: &'a str,
    pub rate: Rate,
    pub duration: Duration,
    pub max_in_flight: usize,
}

/// `duration` in milliseconds, to a tenth below 10 ms.
fn millis(duration: Duration) -> String {
    // Rounded to the tenth first, so 9.95 ms shows as 10 ms, not 10.0 ms.
    let ms = (duration.as_secs_f64() * 10_000.0).round() / 10.0;
    match ms < 10.0 {
        true => format!("{ms:.1} ms"),
        false => format!("{ms:.0} ms"),
    }
}

/// `duration` as [`parse_time`] reads it, in the largest unit that holds it whole.
fn span(duration: Duration) -> String {
    let ms = duration.as_millis();
    match (ms % 60_000, ms % 1000) {
        (0, _) => format!("{}m", ms / 60_000),
        (_, 0) => format!("{}s", ms / 1000),
        _ => format!("{ms}ms"),
    }
}

/// The text report: what was sent, the errors, the latencies, and each broken threshold.
pub fn text(loaded: &Loaded, summary: &Summary, broken: &[String]) -> Vec<String> {
    let mut lines = vec![
        format!("load {}: {}", loaded.name, loaded.target),
        format!(
            "{} scheduled at {} for {}, {} sent, {:.1}/s achieved",
            summary.scheduled,
            loaded.rate,
            span(loaded.duration),
            summary.sent(),
            summary.achieved()
        ),
        format!(
            "errors {} ({:.2}%): {} without an answer, {} with status >= 400",
            summary.errors(),
            summary.error_percent(),
            summary.failed,
            summary.status_errors
        ),
        latency_line(summary),
    ];
    if summary.skipped > 0 {
        lines.push(format!(
            "the client was the limit: {} skipped with {} requests waiting",
            summary.skipped, loaded.max_in_flight
        ));
    }
    lines.extend(broken.iter().map(|b| format!("FAIL {b}")));
    lines
}

/// The latency percentiles on one line.
fn latency_line(summary: &Summary) -> String {
    match summary.latencies.is_empty() {
        true => "latency: no answered requests".into(),
        false => {
            let stats: Vec<String> = STATS
                .iter()
                .zip(&summary.latencies)
                .map(|((name, _), got)| format!("{name} {}", millis(*got)))
                .collect();
            format!("latency: {}", stats.join(", "))
        }
    }
}

/// The report as one JSON object: version, what was loaded, the counts, the latencies in
/// milliseconds, and each broken threshold.
pub fn json(loaded: &Loaded, summary: &Summary, broken: &[String]) -> String {
    let latency: serde_json::Map<String, Value> = STATS
        .iter()
        .zip(&summary.latencies)
        .map(|((name, _), got)| (name.to_string(), json!(got.as_secs_f64() * 1000.0)))
        .collect();
    json!({
        "version": JSON_VERSION,
        "name": loaded.name,
        "request": loaded.target,
        "rate": loaded.rate.to_string(),
        "duration_ms": loaded.duration.as_millis() as u64,
        "max_in_flight": loaded.max_in_flight,
        "scheduled": summary.scheduled,
        "sent": summary.sent(),
        "skipped": summary.skipped,
        "achieved_per_second": summary.achieved(),
        "errors": summary.errors(),
        "without_answer": summary.failed,
        "status_errors": summary.status_errors,
        "error_percent": summary.error_percent(),
        "latency_ms": latency,
        "passed": broken.is_empty(),
        "broken": broken,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::path::PathBuf;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn parsed(w: &[&str]) -> Options {
        match parse_args(&words(w)) {
            Ok(Command::Load(options)) => *options,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rates_times_and_percents_read_their_units() {
        assert_eq!(Rate::parse("50/s").unwrap().to_string(), "50/s");
        assert_eq!(Rate::parse("600/m").unwrap().to_string(), "600/m");
        for bad in ["0/s", "50", "50/h", "x/s", "-1/s", ""] {
            assert!(Rate::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_time("500ms"), Ok(ms(500)));
        assert_eq!(parse_time("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_time("2m"), Ok(Duration::from_secs(120)));
        for bad in ["0s", "30", "1.5s", "s", "3h"] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
        assert_eq!(Percent::parse("0.5%"), Ok(Percent(0.5)));
        assert_eq!(Percent::parse("100%"), Ok(Percent(100.0)));
        assert_eq!(Percent::parse("0%").unwrap().to_string(), "0%");
        for bad in ["1", "101%", "-1%", "x%"] {
            assert!(Percent::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_command_line_reads_load_and_send_options_in_any_order() {
        let options = parsed(&[
            "--env",
            "ci",
            "--rate=50/s",
            "api.http#me",
            "--p95",
            "300ms",
            "--duration",
            "30s",
            "--max-errors=1%",
            "--env-file=e.json",
            "--json",
            "--max-in-flight",
            "8",
            "--max",
            "1s",
        ]);
        assert_eq!(options.target.file, PathBuf::from("api.http"));
        assert_eq!(options.target.name.as_deref(), Some("me"));
        assert_eq!(options.target.env.as_deref(), Some("ci"));
        assert_eq!(options.target.env_file, Some(PathBuf::from("e.json")));
        assert_eq!(options.rate, Rate::parse("50/s").unwrap());
        assert_eq!(options.duration, Duration::from_secs(30));
        assert_eq!(options.max_in_flight, 8);
        assert!(options.json);
        assert_eq!(
            options.thresholds,
            [
                Threshold::Latency(2, ms(300)),
                Threshold::Errors(Percent(1.0)),
                Threshold::Latency(4, Duration::from_secs(1)),
            ]
        );
        let plain = parsed(&["a.http#x", "--rate", "1/s", "--duration", "1s"]);
        assert_eq!(plain.max_in_flight, DEFAULT_MAX_IN_FLIGHT);
        assert!(!plain.json && plain.thresholds.is_empty());
        assert_eq!(parse_args(&words(&["x", "-h"])), Ok(Command::Help));
    }

    #[test]
    fn each_latency_option_bounds_its_statistic() {
        for (index, (stat, _)) in STATS.iter().enumerate() {
            let option = format!("--{stat}");
            let options = parsed(&[
                "a.http#x",
                "--rate",
                "1/s",
                "--duration",
                "1s",
                &option,
                "7ms",
            ]);
            assert_eq!(
                options.thresholds,
                [Threshold::Latency(index, ms(7))],
                "{option}"
            );
        }
    }

    #[test]
    fn a_missing_or_bad_option_says_which() {
        let cases: [(&[&str], &str); 9] = [
            (&["a.http#x", "--duration", "1s"], "--rate is required"),
            (&["a.http#x", "--rate", "1/s"], "--duration is required"),
            (
                &["a.http", "--rate", "1/s", "--duration", "1s"],
                "name the request to load",
            ),
            (&["a.http#x", "--rate", "1/x"], "--rate: rate \"1/x\""),
            (&["a.http#x", "--p99"], "--p99 needs a value"),
            (
                &["a.http#x", "--max-in-flight", "0"],
                "--max-in-flight: \"0\" is not",
            ),
            (&["a.http#x", "--json=yes"], "--json takes no value"),
            (&["a.http#x", "--nope"], "unknown option --nope"),
            (
                &["--rate", "1/s", "--duration", "1s"],
                "no .http file given",
            ),
        ];
        for (w, expected) in cases {
            let error = parse_args(&words(w)).unwrap_err();
            assert!(error.contains(expected), "{w:?}: {error}");
        }
    }

    #[test]
    fn requests_are_due_evenly_inside_the_duration() {
        let rate = Rate::parse("4/s").unwrap();
        assert_eq!(scheduled(rate, Duration::from_secs(1)), 4);
        assert_eq!(scheduled(rate, ms(1100)), 5);
        assert_eq!(scheduled(rate, ms(1)), 1);
        let due: Vec<Duration> = (0..5).map(|i| super::due(rate, i)).collect();
        assert_eq!(due, [ms(0), ms(250), ms(500), ms(750), ms(1000)]);
        let per_minute = Rate::parse("120/m").unwrap();
        assert_eq!(scheduled(per_minute, Duration::from_secs(60)), 120);
        assert_eq!(super::due(per_minute, 3), ms(1500));
    }

    #[test]
    fn percentiles_are_by_nearest_rank() {
        let sorted: Vec<Duration> = (1..=10).map(ms).collect();
        assert_eq!(percentile(&sorted, 50), Some(ms(5)));
        assert_eq!(percentile(&sorted, 90), Some(ms(9)));
        assert_eq!(percentile(&sorted, 95), Some(ms(10)));
        assert_eq!(percentile(&sorted, 100), Some(ms(10)));
        assert_eq!(percentile(&sorted, 1), Some(ms(1)));
        assert_eq!(percentile(&[], 50), None);
    }

    fn summary_of(samples: &[Sample]) -> Summary {
        Summary::of(samples, Duration::from_secs(2))
    }

    fn answered(status: u16, latency: u64) -> Sample {
        Sample::Answered {
            status,
            latency: ms(latency),
        }
    }

    #[test]
    fn errors_are_no_answer_or_status_400_and_up_and_skips_are_apart() {
        let summary = summary_of(&[
            answered(200, 10),
            answered(404, 30),
            answered(503, 20),
            Sample::Failed,
            Sample::Skipped,
            answered(399, 40),
        ]);
        assert_eq!(
            (summary.scheduled, summary.sent(), summary.skipped),
            (6, 5, 1)
        );
        assert_eq!(
            (summary.errors(), summary.failed, summary.status_errors),
            (3, 1, 2)
        );
        assert_eq!(summary.error_percent(), 60.0);
        assert_eq!(summary.achieved(), 2.5);
        assert_eq!(summary.latencies, [ms(20), ms(40), ms(40), ms(40), ms(40)]);
        assert_eq!(sample(Ok(201), ms(3)), answered(201, 3));
        assert_eq!(sample(Err(()), ms(3)), Sample::Failed);
    }

    #[test]
    fn a_run_that_sent_nothing_has_all_errors_and_no_latency() {
        let summary = Summary::of(&[Sample::Skipped], Duration::ZERO);
        assert_eq!(summary.error_percent(), 100.0);
        assert_eq!(summary.achieved(), 0.0);
        assert!(summary.latencies.is_empty());
        let thresholds = [
            Threshold::Latency(2, ms(300)),
            Threshold::Errors(Percent(100.0)),
        ];
        assert_eq!(
            broken(&summary, &thresholds),
            ["p95: no answered requests to measure"]
        );
    }

    #[test]
    fn a_threshold_breaks_only_when_exceeded() {
        let summary = summary_of(&[answered(200, 100), answered(200, 300), Sample::Failed]);
        let thresholds = [
            Threshold::Latency(0, ms(100)),
            Threshold::Latency(4, ms(299)),
            Threshold::Errors(Percent(33.0)),
            Threshold::Errors(Percent(34.0)),
            Threshold::Latency(3, ms(300)),
        ];
        assert_eq!(
            broken(&summary, &thresholds),
            ["max 300 ms > 299 ms", "errors 33.33% > 33%"]
        );
    }

    fn loaded() -> Loaded<'static> {
        Loaded {
            name: "me",
            target: "GET http://h/me",
            rate: Rate::parse("50/s").unwrap(),
            duration: Duration::from_secs(2),
            max_in_flight: 256,
        }
    }

    #[test]
    fn a_span_reads_back_as_it_was_written() {
        for written in ["2m", "90s", "1500ms", "1s", "1ms"] {
            assert_eq!(span(parse_time(written).unwrap()), written);
        }
    }

    #[test]
    fn times_under_10_ms_show_a_tenth() {
        assert_eq!(millis(Duration::from_micros(9_940)), "9.9 ms");
        assert_eq!(millis(Duration::from_micros(9_950)), "10 ms");
        assert_eq!(millis(ms(10)), "10 ms");
        assert_eq!(millis(Duration::from_micros(12_400)), "12 ms");
    }

    #[test]
    fn the_text_report_says_what_was_sent_and_what_broke() {
        let summary = summary_of(&[answered(200, 5), answered(500, 12), Sample::Skipped]);
        let lines = text(&loaded(), &summary, &["p95 12 ms > 10 ms".into()]);
        assert_eq!(
            lines,
            [
                "load me: GET http://h/me",
                "3 scheduled at 50/s for 2s, 2 sent, 1.0/s achieved",
                "errors 1 (50.00%): 0 without an answer, 1 with status >= 400",
                "latency: p50 5.0 ms, p90 12 ms, p95 12 ms, p99 12 ms, max 12 ms",
                "the client was the limit: 1 skipped with 256 requests waiting",
                "FAIL p95 12 ms > 10 ms",
            ]
        );
        let none = text(&loaded(), &summary_of(&[Sample::Failed]), &[]);
        assert_eq!(none[3], "latency: no answered requests");
        assert_eq!(none.len(), 4);
    }

    #[test]
    fn the_json_report_is_one_versioned_object() {
        let summary = summary_of(&[answered(200, 5), Sample::Failed]);
        let value: Value = serde_json::from_str(&json(&loaded(), &summary, &[])).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["rate"], "50/s");
        assert_eq!(value["duration_ms"], 2000);
        assert_eq!(value["sent"], 2);
        assert_eq!(value["errors"], 1);
        assert_eq!(value["without_answer"], 1);
        assert_eq!(value["error_percent"], 50.0);
        assert_eq!(value["latency_ms"]["p95"], 5.0);
        assert_eq!(value["passed"], true);
        let failing = json(&loaded(), &summary, &["x".into()]);
        let value: Value = serde_json::from_str(&failing).unwrap();
        assert_eq!(
            (value["passed"].clone(), value["broken"][0].clone()),
            (json!(false), json!("x"))
        );
    }

    /// The spec: the smallest value that at least `p` percent of the values are at or below.
    fn spec(values: &[Duration], p: u32) -> Option<Duration> {
        let n = values.len();
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted
            .iter()
            .copied()
            .find(|v| values.iter().filter(|x| *x <= v).count() * 100 >= p as usize * n)
    }

    proptest! {
        #[test]
        fn a_percentile_is_the_spec_bounded_and_rises_with_p(
            values in prop::collection::vec(0u64..1000, 0..60),
            p in 1u32..=100,
            q in 1u32..=100,
        ) {
            let values: Vec<Duration> = values.into_iter().map(ms).collect();
            let mut sorted = values.clone();
            sorted.sort_unstable();
            prop_assert_eq!(percentile(&sorted, p), spec(&values, p));
            if let (Some(a), Some(b)) = (percentile(&sorted, p.min(q)), percentile(&sorted, p.max(q))) {
                prop_assert!(a <= b);
                prop_assert!(sorted[0] <= a && b <= sorted[sorted.len() - 1]);
            }
        }

        #[test]
        fn every_scheduled_request_is_due_before_the_end_and_in_order(
            count in 1u64..500,
            per_minute in any::<bool>(),
            millis in 1u64..5000,
        ) {
            let rate = Rate::parse(&format!("{count}/{}", if per_minute { "m" } else { "s" })).unwrap();
            let duration = ms(millis);
            let n = scheduled(rate, duration);
            prop_assert!(n >= 1);
            prop_assert!(due(rate, n - 1) < duration);
            prop_assert!(due(rate, n) >= duration);
            for i in 1..n.min(50) {
                prop_assert!(due(rate, i - 1) < due(rate, i));
            }
        }

        #[test]
        fn errors_and_skips_partition_the_scheduled(
            kinds in prop::collection::vec((0u8..3, 100u16..600, 0u64..100), 0..80),
        ) {
            let samples: Vec<Sample> = kinds.iter().map(|(kind, status, latency)| match kind {
                0 => answered(*status, *latency),
                1 => Sample::Failed,
                _ => Sample::Skipped,
            }).collect();
            let summary = summary_of(&samples);
            let answered_ok = samples.iter().filter(|s| matches!(s, Sample::Answered { status, .. } if *status < 400)).count();
            prop_assert_eq!(summary.sent() + summary.skipped, summary.scheduled);
            prop_assert_eq!(summary.errors() + answered_ok, summary.sent());
            let failed = samples.iter().filter(|s| **s == Sample::Failed).count();
            prop_assert_eq!(summary.errors(), failed + summary.status_errors);
        }
    }
}
