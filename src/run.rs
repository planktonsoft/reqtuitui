//! `reqtuitui run`: the requests of `.http` files sent in order without the terminal UI, so
//! the files edited in the TUI also run in CI.
//!
//! The rule: every request of every file is sent in order (files in the order given, a
//! folder's `.http` files by path), with globals (`client.global`) kept for the whole run and
//! request variables (`{{login.response...}}`) read within the request's own file. A request
//! passes when it was sent and answered, and its response handlers ran without an error and
//! with every test passing; the run passes when every request passes. A status such as 404
//! does not fail a request by itself: a handler asserts what it expects. A `{{name}}` that
//! nothing fills stops that request, where the TUI would send it as text: in CI nobody would
//! see it go out.

use std::path::PathBuf;

use crate::dynamic;
use crate::handler::HandlerOutcome;
use crate::http_file;
use crate::models::{ApiRequest, ApiResponse, BodyType, Environment};
use crate::oauth;
use crate::parser::TemplateParser;
use crate::value_lists::{self, Turn, Variables};
use crate::variables;
use crate::workspace;

// -----------------------------------------
// Command line
// -----------------------------------------

pub const USAGE: &str = "\
usage: reqtuitui run [options] <file or folder>...

Sends the requests of .http files in order, runs their response handlers, and exits 1 if
any request or test failed (2 if the run could not start).

options:
  --env <name>               environment from http-client.env.json and
                             http-client.private.env.json
  --env-file <path>          shared environments file (default: next to the first file)
  --private-env-file <path>  private environments file (default: next to the first file)
  --report junit|tap         also write a report file
  --report-file <path>       where (default: reports/report.xml or reports/report.tap)
  -h, --help                 show this help";

/// What `reqtuitui run` was asked to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Run(Options),
}

/// How to run the given .http files.
#[derive(Debug, Default, PartialEq)]
pub struct Options {
    /// Files and folders, in the order given; never empty.
    pub paths: Vec<PathBuf>,
    pub env: Option<String>,
    pub env_file: Option<PathBuf>,
    pub private_env_file: Option<PathBuf>,
    pub report: Option<Report>,
}

/// A report file to write.
#[derive(Debug, PartialEq)]
pub struct Report {
    pub format: Format,
    pub file: PathBuf,
}

/// The kind of report file a CI system reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Format {
    Junit,
    Tap,
}

/// Each report format: its name on the command line and its default file.
const FORMATS: [(&str, Format, &str); 2] = [
    ("junit", Format::Junit, "reports/report.xml"),
    ("tap", Format::Tap, "reports/report.tap"),
];

/// The options that take a value.
const VALUE_OPTIONS: [&str; 5] = [
    "--env",
    "--env-file",
    "--private-env-file",
    "--report",
    "--report-file",
];

/// The command `args`, the words after `run`, ask for, or why they can't be read.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut read = Read::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some((name, inline)) = option(arg) else {
            read.options.paths.push(arg.into());
            continue;
        };
        if name == "-h" || name == "--help" {
            return Ok(Command::Help);
        }
        let value = value(name, inline, &mut args)?;
        read.set(name, value)?;
    }
    read.finish().map(Command::Run)
}

/// The value of option `name`: after its `=`, else the next word.
fn value<'a>(
    name: &str,
    inline: Option<&str>,
    rest: &mut impl Iterator<Item = &'a String>,
) -> Result<String, String> {
    if !VALUE_OPTIONS.contains(&name) {
        return Err(format!("unknown option {name}"));
    }
    match inline {
        Some(value) => Ok(value.to_string()),
        None => rest.next().cloned().ok_or(format!("{name} needs a value")),
    }
}

/// `arg` as an option's name and its `=value`, if it is an option.
pub(crate) fn option(arg: &str) -> Option<(&str, Option<&str>)> {
    if !arg.starts_with('-') || arg == "-" {
        return None;
    }
    Some(match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    })
}

/// The options read so far.
#[derive(Default)]
struct Read {
    options: Options,
    format: Option<Format>,
    report_file: Option<PathBuf>,
}

impl Read {
    fn set(&mut self, name: &str, value: String) -> Result<(), String> {
        match name {
            "--env" => self.options.env = Some(value),
            "--env-file" => self.options.env_file = Some(value.into()),
            "--private-env-file" => self.options.private_env_file = Some(value.into()),
            "--report" => self.format = Some(format_named(&value)?),
            _ => self.report_file = Some(value.into()),
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Options, String> {
        if self.options.paths.is_empty() {
            return Err("no .http file or folder given".into());
        }
        self.options.report = match (self.format, self.report_file) {
            (Some(format), file) => Some(Report {
                format,
                file: file.unwrap_or_else(|| default_file(format).into()),
            }),
            (None, Some(_)) => return Err("--report-file needs --report junit|tap".into()),
            (None, None) => None,
        };
        Ok(self.options)
    }
}

fn format_named(name: &str) -> Result<Format, String> {
    FORMATS
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, format, _)| *format)
        .ok_or(format!("unknown report format {name:?}; use junit or tap"))
}

fn default_file(format: Format) -> &'static str {
    FORMATS
        .iter()
        .find(|(_, f, _)| *f == format)
        .map(|(_, _, file)| *file)
        .expect("every format is in FORMATS")
}

// -----------------------------------------
// Requests
// -----------------------------------------

/// One request of a file: its name, and the request or why it can't be read.
pub type Entry = (String, Result<ApiRequest, String>);

/// The requests of `file`, whose text is `text`, in order: each as the app reads it, or why
/// it can't be read. A request's id is its file and place, so names may repeat.
pub fn requests(file: &str, text: &str) -> Vec<Entry> {
    let file_text = http_file::parse(text);
    let imports = file_text.imports();
    let in_place = file_text.in_place();
    file_text
        .requests()
        .into_iter()
        .enumerate()
        .map(|(i, request)| match request {
            Ok(request) => {
                let request = ApiRequest {
                    in_place: in_place.clone(),
                    imports: imports.clone(),
                    ..workspace::to_api(&request, format!("{file}#{i}"))
                };
                (request.name.clone(), Ok(request))
            }
            Err(e) => (format!("request {}", i + 1), Err(e.to_string())),
        })
        .collect()
}

/// `request` ready for its send `at` (from 0): `names` and request variables filled in, with
/// every `{{name}}` left one that `env` fills; else why it can't be sent.
pub fn prepare(
    request: ApiRequest,
    names: &Variables,
    at: usize,
    response_of: &dyn Fn(&str) -> Result<ApiResponse, String>,
    env: Option<&Environment>,
) -> Result<ApiRequest, String> {
    let request = variables::fill_request(request, names, at, response_of)?;
    match undefined(&request, env) {
        Some(name) => Err(undefined_message(&name, env)),
        None => Ok(request),
    }
}

/// The first `{{name}}` in the text `request` sends that `env` does not fill.
fn undefined(request: &ApiRequest, env: Option<&Environment>) -> Option<String> {
    let parser = TemplateParser::new();
    let body = match request.body.body_type {
        BodyType::None => None,
        _ => request.body.content.as_deref(),
    };
    std::iter::once(request.url.as_str())
        .chain(
            request
                .headers
                .iter()
                .flat_map(|(name, value)| [name.as_str(), value.as_str()]),
        )
        .chain(body)
        .chain(request.save_to.as_ref().map(|save| save.path.as_str()))
        .find_map(|text| {
            let filled = parser.parse_string(text, env);
            // The engine fills auth tokens, and dynamic variables are drawn as the request
            // goes out; one that can't be drawn is reported here, before anything is sent.
            variables::placeholders(&filled)
                .find(|name| oauth::token_id(name).is_none() && !is_drawn(name))
                .map(String::from)
        })
}

/// Whether `name` is a dynamic variable that can be drawn when the request is sent.
fn is_drawn(name: &str) -> bool {
    matches!(dynamic::parse(name), Some(Ok(_)))
}

fn undefined_message(name: &str, env: Option<&Environment>) -> String {
    if value_lists::is_path(name) {
        return format!(
            "{{{{{name}}}}}: a list can't be part of an in-place variable's text; \
             write it in the request itself"
        );
    }
    if name.starts_with('$') {
        return match dynamic::parse(name) {
            Some(Err(why)) => format!("{{{{{name}}}}}: {why}"),
            _ => format!("{{{{{name}}}}}: not a dynamic variable reqtuitui knows"),
        };
    }
    match env {
        Some(env) => format!(
            "{{{{{name}}}}} is not defined in environment '{}'",
            env.name
        ),
        None => format!("{{{{{name}}}}} is not defined; choose an environment with --env"),
    }
}

// -----------------------------------------
// Results
// -----------------------------------------

/// One request of the run and what came of it.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestRun {
    pub file: String,
    pub name: String,
    /// Which send of a list it is; none for a request that uses no list.
    pub turn: Option<Turn>,
    pub outcome: Outcome,
}

/// What came of one request.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The file holds a request reqtuitui can't read.
    Unreadable(String),
    /// A variable could not be filled in, so nothing was sent.
    NotSent(String),
    /// The request was sent and failed: no connection, a bad certificate, ...
    Failed(String),
    // Boxed: an answer is many times the size of the other outcomes.
    Answered(Box<Answer>),
}

/// A response to a request, with what its handlers made of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// Method and URL, as written in the .http file (variables not filled in).
    pub target: String,
    pub status: u16,
    pub duration_ms: u128,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Why each `Set-Cookie` the jar did not take was left out.
    pub cookie_notes: Vec<String>,
    /// A note for each `# @` line of the request reqtuitui doesn't act on.
    pub directive_notes: Vec<String>,
    /// The messages of a GraphQL response's `errors` array: noted, not failed, as a
    /// GraphQL server answers 200 with them.
    pub graphql_errors: Vec<String>,
    /// What the response handlers did, if the request has any.
    pub handlers: Option<HandlerOutcome>,
    /// Where a `>>` line saved the body, or why it couldn't; `None` without one.
    pub saved: Option<Result<String, String>>,
    /// A WebSocket request's conversation, in order; `None` for an HTTP request.
    pub messages: Option<Vec<crate::websocket::Message>>,
    /// A streamed response's lines and how its reading ended; `None` for any other.
    pub stream: Option<crate::stream::Record>,
}

impl RequestRun {
    /// The request's name, and which send of its list this is: "create user (2 of 3)".
    pub(crate) fn title(&self) -> String {
        match self.turn {
            Some(turn) => format!("{} ({turn})", self.name),
            None => self.name.clone(),
        }
    }

    pub fn passed(&self) -> bool {
        self.problem().is_none() && self.tests().iter().all(|t| t.passed)
    }

    /// What failed the request itself, as against one of its tests.
    pub(crate) fn problem(&self) -> Option<String> {
        match &self.outcome {
            Outcome::Unreadable(why) => Some(format!("can't be read: {why}")),
            Outcome::NotSent(why) => Some(format!("not sent: {why}")),
            Outcome::Failed(why) => Some(format!("request failed: {why}")),
            Outcome::Answered(answer) => answer
                .handlers
                .as_ref()
                .and_then(|h| h.error.as_ref())
                .map(|e| format!("handler error: {}", first_line(e)))
                .or_else(|| match &answer.saved {
                    Some(Err(why)) => Some(format!("response not saved: {why}")),
                    _ => None,
                }),
        }
    }

    /// The results of the tests its response handlers ran; none when it wasn't answered.
    pub(crate) fn tests(&self) -> &[crate::handler::TestResult] {
        match &self.outcome {
            Outcome::Answered(answer) => answer.handlers.as_ref().map_or(&[], |h| &h.tests),
            _ => &[],
        }
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// 0 if every request passed, else 1.
pub fn exit_code(runs: &[RequestRun]) -> u8 {
    u8::from(!runs.iter().all(RequestRun::passed))
}

// -----------------------------------------
// Reports
// -----------------------------------------

/// The line naming a file, before its requests' lines.
pub fn file_heading(file: &str) -> String {
    file.to_string()
}

fn mark(passed: bool) -> &'static str {
    if passed { "ok  " } else { "FAIL" }
}

/// The lines for one request: the request, then its tests, cookie notes and logs.
pub fn request_lines(run: &RequestRun) -> Vec<String> {
    let head = match (&run.outcome, run.problem()) {
        (Outcome::Answered(answer), _) => format!(
            "  {} {}: {} -> {} ({} ms)",
            mark(run.passed()),
            run.title(),
            answer.target,
            answer.status,
            answer.duration_ms
        ),
        (_, problem) => format!("  FAIL {}: {}", run.title(), problem.unwrap_or_default()),
    };
    let Outcome::Answered(answer) = &run.outcome else {
        return vec![head];
    };
    let tests = run.tests().iter().map(|t| match &t.message {
        Some(m) if !t.passed => format!("    FAIL {}: {m}", t.name),
        _ => format!("    {} {}", mark(t.passed), t.name),
    });
    let error = answer
        .handlers
        .as_ref()
        .and_then(|h| h.error.as_ref())
        .map(|e| format!("    FAIL handler error: {}", first_line(e)));
    let saved = answer.saved.as_ref().map(|saved| match saved {
        Ok(path) => format!("    note response saved to {path}"),
        Err(why) => format!("    FAIL response not saved: {why}"),
    });
    let cookies = answer
        .cookie_notes
        .iter()
        .map(|n| format!("    note cookie not stored: {n}"));
    let directives = answer
        .directive_notes
        .iter()
        .map(|n| format!("    note {n}"));
    let graphql = crate::graphql::note(&answer.graphql_errors).map(|n| format!("    note {n}"));
    let stream = (answer.stream.as_ref()).map(|record| format!("    note {}", stream_note(record)));
    let logs = answer
        .handlers
        .iter()
        .flat_map(|h| &h.logs)
        .map(|l| format!("    log  {l}"));
    std::iter::once(head)
        .chain(tests)
        .chain(error)
        .chain(saved)
        .chain(cookies)
        .chain(directives)
        .chain(graphql)
        .chain(stream)
        .chain(logs)
        .collect()
}

/// What the report says of a streamed response, e.g. "stream: 3 lines, ended by its
/// handler", so a stream cut short by its time limit is not taken for a whole one.
pub fn stream_note(record: &crate::stream::Record) -> String {
    let lines = counted(record.lines.len(), "line");
    format!("stream: {lines}, {}", record.ending)
}

/// The run's last line, counting passed and failed requests and tests, e.g.
/// "3 requests: 2 passed, 1 failed; 4 tests: 4 passed, 0 failed".
pub fn summary(runs: &[RequestRun]) -> String {
    let passed = runs.iter().filter(|r| r.passed()).count();
    let tests: Vec<_> = runs.iter().flat_map(|r| r.tests()).collect();
    let tests_passed = tests.iter().filter(|t| t.passed).count();
    format!(
        "{}: {passed} passed, {} failed; {}: {tests_passed} passed, {} failed",
        counted(runs.len(), "request"),
        runs.len() - passed,
        counted(tests.len(), "test"),
        tests.len() - tests_passed,
    )
}

fn counted(n: usize, what: &str) -> String {
    match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    }
}

/// One entry of a report: a request, or one of its tests.
struct Case {
    file: String,
    name: String,
    failure: Option<String>,
    seconds: f64,
}

/// A request's cases: the request itself, then each of its tests as "request > test".
fn cases(run: &RequestRun) -> Vec<Case> {
    let seconds = match &run.outcome {
        Outcome::Answered(answer) => answer.duration_ms as f64 / 1000.0,
        _ => 0.0,
    };
    let request = Case {
        file: run.file.clone(),
        name: run.title(),
        failure: run.problem(),
        seconds,
    };
    let tests = run.tests().iter().map(|t| Case {
        file: run.file.clone(),
        name: format!("{} > {}", run.title(), t.name),
        failure: (!t.passed).then(|| t.message.clone().unwrap_or("failed".into())),
        seconds: 0.0,
    });
    std::iter::once(request).chain(tests).collect()
}

/// The report in `format`.
pub fn report(format: Format, runs: &[RequestRun]) -> String {
    let cases: Vec<Case> = runs.iter().flat_map(cases).collect();
    match format {
        Format::Junit => junit(&cases),
        Format::Tap => tap(&cases),
    }
}

/// JUnit XML: one test suite per file, one test case per request and per test.
fn junit(cases: &[Case]) -> String {
    let mut files: Vec<&str> = vec![];
    for case in cases {
        if !files.contains(&case.file.as_str()) {
            files.push(&case.file);
        }
    }
    let suites: String = files
        .iter()
        .map(|file| {
            let in_file: Vec<&Case> = cases.iter().filter(|c| c.file == *file).collect();
            suite(file, &in_file)
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <testsuites name=\"reqtuitui\" tests=\"{}\" failures=\"{}\">\n{suites}</testsuites>\n",
        cases.len(),
        failures(cases.iter()),
    )
}

fn failures<'a>(cases: impl Iterator<Item = &'a Case>) -> usize {
    cases.filter(|c| c.failure.is_some()).count()
}

fn suite(file: &str, cases: &[&Case]) -> String {
    let body: String = cases.iter().map(|case| test_case(case)).collect();
    format!(
        "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\">\n{body}  </testsuite>\n",
        xml(file),
        cases.len(),
        failures(cases.iter().copied()),
    )
}

fn test_case(case: &Case) -> String {
    let open = format!(
        "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\"",
        xml(&case.file),
        xml(&case.name),
        case.seconds
    );
    match &case.failure {
        None => format!("{open}/>\n"),
        Some(why) => format!(
            "{open}>\n      <failure message=\"{}\"/>\n    </testcase>\n",
            xml(why)
        ),
    }
}

/// `text` safe in XML text and attributes.
fn xml(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&apos;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// TAP version 13: one test point per request and per test, the failure as YAML.
fn tap(cases: &[Case]) -> String {
    let points: String = cases
        .iter()
        .enumerate()
        .map(|(i, case)| {
            // `#` starts a directive (`# SKIP`) in a TAP description.
            let name = format!("{} > {}", case.file, case.name).replace('#', "\\#");
            let line = format!("{} - {name}", i + 1);
            match &case.failure {
                None => format!("ok {line}\n"),
                Some(why) => format!(
                    "not ok {line}\n  ---\n  message: {}\n  ...\n",
                    serde_json::to_string(why).expect("strings always serialize")
                ),
            }
        })
        .collect();
    format!("TAP version 13\n1..{}\n{points}", cases.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::TestResult;
    use crate::models::{EnvVariable, HttpMethod};

    fn args(words: &str) -> Vec<String> {
        words.split_whitespace().map(String::from).collect()
    }

    fn run_options(words: &str) -> Options {
        match parse_args(&args(words)) {
            Ok(Command::Run(options)) => options,
            other => panic!("{words}: {other:?}"),
        }
    }

    #[test]
    fn options_and_paths_are_read_in_any_order() {
        let options = run_options("a.http --env dev http --report=junit --env-file e.json");
        assert_eq!(
            options,
            Options {
                paths: vec!["a.http".into(), "http".into()],
                env: Some("dev".into()),
                env_file: Some("e.json".into()),
                private_env_file: None,
                report: Some(Report {
                    format: Format::Junit,
                    file: "reports/report.xml".into()
                }),
            }
        );
        let tap = run_options("x --report tap --report-file out/r.tap --private-env-file p.json");
        assert_eq!(
            tap.report,
            Some(Report {
                format: Format::Tap,
                file: "out/r.tap".into()
            })
        );
        assert_eq!(tap.private_env_file, Some("p.json".into()));
        assert_eq!(run_options("-").paths, [PathBuf::from("-")]);
        assert_eq!(parse_args(&args("x --help")), Ok(Command::Help));
        assert_eq!(parse_args(&args("-h")), Ok(Command::Help));
    }

    #[test]
    fn bad_arguments_say_what_is_wrong() {
        let cases = [
            ("", "no .http file or folder given"),
            ("--env dev", "no .http file or folder given"),
            ("a --env", "--env needs a value"),
            (
                "a --report xml",
                "unknown report format \"xml\"; use junit or tap",
            ),
            (
                "a --report-file r.xml",
                "--report-file needs --report junit|tap",
            ),
            ("a --verbose", "unknown option --verbose"),
            ("a -v", "unknown option -v"),
        ];
        for (words, why) in cases {
            assert_eq!(parse_args(&args(words)), Err(why.to_string()), "{words}");
        }
    }

    #[test]
    fn a_files_requests_come_in_order_with_their_names_or_why_not() {
        let text =
            "### login\nPOST http://h/login\n\n### \nGET http://h/me\n\n### bad\nTRACE http://h/\n";
        let got = requests("api.http", text);
        let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["login", "http://h/me", "request 3"]);
        assert_eq!(got[0].1.as_ref().unwrap().id, "api.http#0");
        assert_eq!(got[1].1.as_ref().unwrap().method, HttpMethod::GET);
        assert!(
            got[2].1.as_ref().unwrap_err().contains("TRACE"),
            "{:?}",
            got[2].1
        );
    }

    fn env(vars: &[(&str, &str)]) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            id: "dev".into(),
            name: "dev".into(),
            accept_invalid_certs: false,
            variables: vars
                .iter()
                .map(|(k, v)| EnvVariable {
                    key: k.to_string(),
                    value: v.to_string(),
                    enabled: true,
                    private: false,
                })
                .collect(),
        }
    }

    fn request(url: &str, header: &str, body: Option<&str>) -> ApiRequest {
        let text = format!(
            "POST {url}\nX-A: {header}\n{}",
            body.map(|b| format!("\n{b}\n")).unwrap_or_default()
        );
        requests("f.http", &text).remove(0).1.unwrap()
    }

    fn no_response(name: &str) -> Result<ApiResponse, String> {
        Err(format!("'{name}' has no response yet; send it first"))
    }

    #[test]
    fn a_request_is_sent_only_once_every_placeholder_is_filled() {
        let globals = Variables::from([("token".to_string(), "t".into())]);
        let dev = env(&[("host", "http://h")]);
        let ready = prepare(
            request("{{host}}/a", "{{token}}", Some("{}")),
            &globals,
            0,
            &no_response,
            Some(&dev),
        )
        .unwrap();
        assert_eq!(
            (ready.url.as_str(), ready.headers["X-A"].as_str()),
            ("{{host}}/a", "t")
        );

        let cases = [
            (
                request("{{host}}/a", "1", None),
                None,
                "{{host}} is not defined; choose an environment with --env",
            ),
            (
                request("http://h", "{{nope}}", None),
                Some(&dev),
                "{{nope}} is not defined in environment 'dev'",
            ),
            (
                request("http://h", "1", Some("{{ id }}")),
                Some(&dev),
                "{{id}} is not defined in environment 'dev'",
            ),
            (
                {
                    let mut req = request("http://h", "1", None);
                    req.headers.insert("X-{{side}}".into(), "1".into());
                    req
                },
                Some(&dev),
                "{{side}} is not defined in environment 'dev'",
            ),
            (
                request("http://h/{{$nope}}", "1", None),
                Some(&dev),
                "{{$nope}}: not a dynamic variable reqtuitui knows",
            ),
            (
                request("http://h", "{{$randomInt 1}}", None),
                None,
                "{{$randomInt 1}}: takes two bounds, from and to, or none",
            ),
            (
                request("http://h/{{$auth.secret}}", "1", None),
                Some(&dev),
                "{{$auth.secret}}: not a dynamic variable reqtuitui knows",
            ),
            (
                request("http://h", "{{a.response.body.*}}", None),
                Some(&dev),
                "{{a.response.body.*}}: 'a' has no response yet; send it first",
            ),
        ];
        for (req, env, why) in cases {
            assert_eq!(
                prepare(req, &globals, 0, &no_response, env).err(),
                Some(why.to_string())
            );
        }
    }

    #[test]
    fn a_dynamic_variable_is_left_to_be_drawn_as_the_request_goes_out() {
        let req = request("http://h/{{$uuid}}", "{{ $random.integer(1, 7) }}", None);
        let ready = prepare(req, &Variables::new(), 0, &no_response, None).unwrap();
        assert_eq!(ready.url, "http://h/{{$uuid}}");
        assert_eq!(ready.headers["X-A"], "{{ $random.integer(1, 7) }}");
    }

    #[test]
    fn an_auth_token_placeholder_is_left_for_the_engine() {
        let dev = env(&[]);
        let req = request("http://h", "Bearer {{ $auth.token(\"api\") }}", None);
        let ready = prepare(req, &Variables::new(), 0, &no_response, Some(&dev)).unwrap();
        assert_eq!(ready.headers["X-A"], "Bearer {{ $auth.token(\"api\") }}");
    }

    #[test]
    fn a_body_that_is_not_sent_is_not_checked() {
        let mut req = request("http://h", "1", Some("{{unused}}"));
        req.body.body_type = BodyType::None;
        assert!(prepare(req, &Variables::new(), 0, &no_response, None).is_ok());
    }

    fn test(name: &str, passed: bool, message: Option<&str>) -> TestResult {
        TestResult {
            name: name.into(),
            passed,
            message: message.map(Into::into),
        }
    }

    fn answered(name: &str, tests: Vec<TestResult>, error: Option<&str>) -> RequestRun {
        RequestRun {
            file: "api.http".into(),
            name: name.into(),
            turn: None,
            outcome: Outcome::Answered(Box::new(Answer {
                saved: None,
                messages: None,
                stream: None,
                target: "GET http://h/x".into(),
                status: 200,
                duration_ms: 12,
                headers: vec![("content-type".into(), "application/json".into())],
                body: r#"{"ok":true}"#.into(),
                cookie_notes: vec![],
                directive_notes: vec![],
                graphql_errors: vec![],
                handlers: Some(HandlerOutcome {
                    changes: vec![],
                    tests,
                    logs: vec!["hi".into()],
                    error: error.map(Into::into),
                }),
            })),
        }
    }

    fn other(name: &str, outcome: Outcome) -> RequestRun {
        RequestRun {
            file: "b.http".into(),
            name: name.into(),
            turn: None,
            outcome,
        }
    }

    /// One of each: a pass, a failed test, a handler error, and the three ways not to be answered.
    fn mixed() -> Vec<RequestRun> {
        vec![
            answered("login", vec![test("ok", true, None)], None),
            answered(
                "me",
                vec![
                    test("auth", true, None),
                    test("path", false, Some("was /me")),
                ],
                None,
            ),
            answered("broken", vec![], Some("TypeError: x\n  at <main>")),
            other(
                "gone",
                Outcome::Failed("send GET http://h/: refused".into()),
            ),
            other("vars", Outcome::NotSent("{{x}} is not defined".into())),
            other(
                "request 3",
                Outcome::Unreadable("TRACE is not supported".into()),
            ),
        ]
    }

    #[test]
    fn a_request_passes_only_when_answered_without_error_or_failed_test() {
        let passed: Vec<bool> = mixed().iter().map(RequestRun::passed).collect();
        assert_eq!(passed, [true, false, false, false, false, false]);
        assert_eq!(exit_code(&mixed()), 1);
        assert_eq!(exit_code(&mixed()[..1]), 0);
        assert_eq!(exit_code(&[]), 0);
        let no_handlers = RequestRun {
            outcome: Outcome::Answered(Box::new(Answer {
                handlers: None,
                status: 500,
                ..match answered("x", vec![], None).outcome {
                    Outcome::Answered(a) => *a,
                    _ => unreachable!(),
                }
            })),
            ..answered("x", vec![], None)
        };
        assert!(no_handlers.passed(), "a status alone fails nothing");
    }

    #[test]
    fn each_request_prints_its_result_then_its_tests_notes_and_logs() {
        let mut runs = mixed();
        if let Outcome::Answered(a) = &mut runs[0].outcome {
            a.cookie_notes = vec!["Secure over HTTP".into()];
        }
        let lines: Vec<String> = runs.iter().flat_map(request_lines).collect();
        assert_eq!(
            lines,
            [
                "  ok   login: GET http://h/x -> 200 (12 ms)",
                "    ok   ok",
                "    note cookie not stored: Secure over HTTP",
                "    log  hi",
                "  FAIL me: GET http://h/x -> 200 (12 ms)",
                "    ok   auth",
                "    FAIL path: was /me",
                "    log  hi",
                "  FAIL broken: GET http://h/x -> 200 (12 ms)",
                "    FAIL handler error: TypeError: x",
                "    log  hi",
                "  FAIL gone: request failed: send GET http://h/: refused",
                "  FAIL vars: not sent: {{x}} is not defined",
                "  FAIL request 3: can't be read: TRACE is not supported",
            ]
        );
        assert_eq!(
            summary(&runs),
            "6 requests: 1 passed, 5 failed; 3 tests: 2 passed, 1 failed"
        );
        assert_eq!(
            summary(&runs[..1]),
            "1 request: 1 passed, 0 failed; 1 test: 1 passed, 0 failed"
        );
        assert_eq!(file_heading("api.http"), "api.http");
        let kept = answered("x", vec![test("left", true, Some("stale"))], None);
        assert_eq!(
            request_lines(&kept)[1],
            "    ok   left",
            "a passed test's message is not a failure"
        );
    }

    #[test]
    fn a_streamed_answer_notes_its_lines_and_how_it_ended() {
        use crate::stream::{Ending, Line, Record};
        let mut run = answered("events", vec![], None);
        let line = |text: &str| Line {
            text: text.into(),
            elapsed_ms: 1,
        };
        if let Outcome::Answered(answer) = &mut run.outcome {
            answer.stream = Some(Record {
                lines: vec![line("a"), line("b")],
                ending: Ending::TimedOut,
            });
        }
        assert_eq!(
            request_lines(&run)[1],
            "    note stream: 2 lines, stopped at its time limit"
        );
        let one = Record {
            lines: vec![line("a")],
            ending: Ending::Closed,
        };
        assert_eq!(stream_note(&one), "stream: 1 line, ended by the server");
    }

    #[test]
    fn junit_has_a_suite_per_file_and_a_case_per_request_and_test() {
        let mut runs = mixed();
        runs[0].name = "a <&> \"b\" 'c'".into();
        assert_eq!(
            report(Format::Junit, &runs),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="reqtuitui" tests="9" failures="5">
  <testsuite name="api.http" tests="6" failures="2">
    <testcase classname="api.http" name="a &lt;&amp;&gt; &quot;b&quot; &apos;c&apos;" time="0.012"/>
    <testcase classname="api.http" name="a &lt;&amp;&gt; &quot;b&quot; &apos;c&apos; &gt; ok" time="0.000"/>
    <testcase classname="api.http" name="me" time="0.012"/>
    <testcase classname="api.http" name="me &gt; auth" time="0.000"/>
    <testcase classname="api.http" name="me &gt; path" time="0.000">
      <failure message="was /me"/>
    </testcase>
    <testcase classname="api.http" name="broken" time="0.012">
      <failure message="handler error: TypeError: x"/>
    </testcase>
  </testsuite>
  <testsuite name="b.http" tests="3" failures="3">
    <testcase classname="b.http" name="gone" time="0.000">
      <failure message="request failed: send GET http://h/: refused"/>
    </testcase>
    <testcase classname="b.http" name="vars" time="0.000">
      <failure message="not sent: {{x}} is not defined"/>
    </testcase>
    <testcase classname="b.http" name="request 3" time="0.000">
      <failure message="can&apos;t be read: TRACE is not supported"/>
    </testcase>
  </testsuite>
</testsuites>
"#
        );
    }

    #[test]
    fn tap_has_a_point_per_request_and_test_with_failures_as_yaml() {
        let mut runs = mixed()[1..2].to_vec();
        runs.push(answered("#1", vec![test("t", false, None)], None));
        assert_eq!(
            report(Format::Tap, &runs),
            "TAP version 13\n1..5\n\
             ok 1 - api.http > me\n\
             ok 2 - api.http > me > auth\n\
             not ok 3 - api.http > me > path\n  ---\n  message: \"was /me\"\n  ...\n\
             ok 4 - api.http > \\#1\n\
             not ok 5 - api.http > \\#1 > t\n  ---\n  message: \"failed\"\n  ...\n"
        );
    }
    #[test]
    fn a_send_of_a_list_is_named_by_its_turn_in_every_report() {
        let failing = TestResult {
            name: "t".into(),
            passed: false,
            message: None,
        };
        let run = RequestRun {
            turn: Some(Turn { at: 1, of: 3 }),
            ..answered("add", vec![failing], None)
        };
        assert_eq!(
            request_lines(&run)[0],
            "  FAIL add (2 of 3): GET http://h/x -> 200 (12 ms)"
        );
        let tap = report(Format::Tap, std::slice::from_ref(&run));
        assert!(tap.contains("ok 1 - api.http > add (2 of 3)\n"), "{tap}");
        assert!(
            tap.contains("not ok 2 - api.http > add (2 of 3) > t\n"),
            "{tap}"
        );
        let unsent = RequestRun {
            outcome: Outcome::NotSent("no".into()),
            ..run
        };
        assert_eq!(
            request_lines(&unsent),
            ["  FAIL add (2 of 3): not sent: no"]
        );
    }

    #[test]
    fn a_list_inside_an_in_place_variables_text_is_refused_as_that() {
        let why = prepare(
            request("http://h/{{$.ids}}", "x", None),
            &Variables::from([("ids".into(), "{{$.other}}".into())]),
            0,
            &no_response,
            None,
        );
        assert_eq!(
            why.unwrap_err(),
            "{{$.other}}: a list can't be part of an in-place variable's text; write it in the request itself"
        );
    }
}
