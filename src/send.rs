//! `reqtuitui send`: one request of a `.http` file (or all of them) sent without the
//! terminal UI, with its whole response printed, for people and coding agents.
//!
//! The rule: `send <file>#<name>` sends the request named `name` and, before it, only the
//! requests it reads a response from (`{{login.response...}}`), and theirs, in file order;
//! `send <file>` sends every request of the file. The requests asked for print in full:
//! status, timing, headers, body and test results; a request sent only for its response
//! prints one line. With `--json` each request sent prints one JSON object per line instead.
//! Sending is as in `reqtuitui run`, and so is the exit status: 0 when every request passed,
//! 1 when one failed, 2 when nothing could be sent.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::formatter::prettify_json;
use crate::models::{ApiRequest, HttpMethod};
use crate::reuse;
use crate::run::{self, Entry, Outcome, RequestRun};
use crate::variables;

// -----------------------------------------
// Command line
// -----------------------------------------

pub const USAGE: &str = "\
usage: reqtuitui send [options] <file>[#<request name>]

Sends the named request of a .http file, after the requests it reads a response from, and
prints its response; with no name, sends every request of the file. Exits 1 if a request
or test failed (2 if nothing could be sent).

options:
  --env <name>               environment from http-client.env.json and
                             http-client.private.env.json
  --env-file <path>          shared environments file (default: next to the file)
  --private-env-file <path>  private environments file (default: next to the file)
  --json                     one JSON object per request sent, one per line
  -h, --help                 show this help";

/// The version of the `--json` objects. A new version only adds fields.
pub const JSON_VERSION: u32 = 1;

/// What `reqtuitui send` was asked to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Send(Options),
}

/// The request to send and how. An agent's ask to a window carries it as JSON
/// ([`crate::remote`]), so a new option only adds a field.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    pub file: PathBuf,
    /// The request's name; `None` sends every request of the file.
    pub name: Option<String>,
    pub env: Option<String>,
    pub env_file: Option<PathBuf>,
    pub private_env_file: Option<PathBuf>,
    pub json: bool,
}

/// The command `args`, the words after `send`, ask for, or why they can't be read.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut options = Options::default();
    let mut targets = vec![];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match run::option(arg) {
            None => targets.push(arg),
            Some(("-h" | "--help", _)) => return Ok(Command::Help),
            Some((name, inline)) => read_option(&mut options, name, inline, &mut args)?,
        }
    }
    let (file, name) = split_target(one_target(&targets)?)?;
    Ok(Command::Send(Options {
        file,
        name,
        ..options
    }))
}

/// The one file (and request name) given.
fn one_target<'a>(targets: &[&'a String]) -> Result<&'a str, String> {
    match targets {
        [] => Err("no .http file given".into()),
        [target] => Ok(target),
        [_, second, ..] => Err(format!("only one file can be sent; {second:?} is a second")),
    }
}

/// Reads option `name` into `options`, taking its value from `inline` or the next word.
fn read_option<'a>(
    options: &mut Options,
    name: &str,
    inline: Option<&str>,
    rest: &mut impl Iterator<Item = &'a String>,
) -> Result<(), String> {
    match (name, inline) {
        ("--json", None) => options.json = true,
        ("--json", Some(_)) => return Err("--json takes no value".into()),
        _ => set(options, name, value(name, inline, rest)?)?,
    }
    Ok(())
}

/// The value of option `name`: after its `=`, else the next word.
fn value<'a>(
    name: &str,
    inline: Option<&str>,
    rest: &mut impl Iterator<Item = &'a String>,
) -> Result<String, String> {
    match inline {
        Some(value) => Ok(value.to_string()),
        None => rest.next().cloned().ok_or(format!("{name} needs a value")),
    }
}

/// Stores the value of option `name` in `options`.
fn set(options: &mut Options, name: &str, value: String) -> Result<(), String> {
    match name {
        "--env" => options.env = Some(value),
        "--env-file" => options.env_file = Some(value.into()),
        "--private-env-file" => options.private_env_file = Some(value.into()),
        _ => return Err(format!("unknown option {name}")),
    }
    Ok(())
}

/// `file#name` as the file and the request's name. The name follows the last `#`, as a
/// file name may hold one.
fn split_target(target: &str) -> Result<(PathBuf, Option<String>), String> {
    match target.rsplit_once('#') {
        None => Ok((target.into(), None)),
        Some((_, "")) => Err(format!("no request name after '#' in {target:?}")),
        Some(("", _)) => Err(format!("no file before '#' in {target:?}")),
        Some((file, name)) => Ok((file.into(), Some(name.to_string()))),
    }
}

// -----------------------------------------
// Which requests
// -----------------------------------------

/// One request to send: its index in the file and whether it was asked for, so prints in
/// full.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chosen {
    pub index: usize,
    pub asked: bool,
}

/// The requests to send of `planned`: the `own` ones of the file, as [`run::requests`]
/// reads them, then those of the files it reaches. With no `name`, every one of the file's
/// own; else its first named `name` and the requests it reads a response from, and
/// theirs: those of other files first, each after what it reads, then the file's own in
/// file order. Why not, when the file has no request of that name.
pub fn chosen(planned: &[Entry], own: usize, name: Option<&str>) -> Result<Vec<Chosen>, String> {
    let Some(name) = name else {
        return Ok((0..own)
            .map(|index| Chosen { index, asked: true })
            .collect());
    };
    let asked = planned[..own]
        .iter()
        .position(|(n, r)| n == name && r.is_ok())
        .ok_or_else(|| no_such_request(&planned[..own], name))?;
    let mut needed = vec![];
    bring(planned, asked, &mut BTreeSet::new(), &mut needed);
    // A stable sort: those of other files keep their order.
    needed.sort_by_key(|&index| if index < own { index + 1 } else { 0 });
    Ok(needed
        .into_iter()
        .map(|index| Chosen {
            index,
            asked: index == asked,
        })
        .collect())
}

/// Adds the request at `index` to `needed` after every request it reads from, and those
/// they read from; `seen` holds the ones already met, so two that read each other end.
fn bring(planned: &[Entry], index: usize, seen: &mut BTreeSet<usize>, needed: &mut Vec<usize>) {
    if !seen.insert(index) {
        return;
    }
    for read in reads(planned, index) {
        bring(planned, read, seen, needed);
    }
    needed.push(index);
}

/// The places of the requests whose responses the one at `index` reads. A `run` block reads
/// what the requests it sends read, but for those it has sent itself by then.
fn reads(planned: &[Entry], index: usize) -> Vec<usize> {
    let request = match &planned[index].1 {
        Err(_) => return vec![],
        Ok(block) if block.method == HttpMethod::RUN => return block_reads(planned, block),
        Ok(request) => request,
    };
    read_by_name(planned, request).collect()
}

/// The places of the requests that those `block` sends read, but for ones it has sent by
/// then.
fn block_reads(planned: &[Entry], block: &ApiRequest) -> Vec<usize> {
    let files = |path: &str| {
        let of_file = |(_, r): &&Entry| r.as_ref().is_ok_and(|r| reuse::file_of(&r.id) == path);
        Ok(planned.iter().filter(of_file).cloned().collect())
    };
    let mut sent: BTreeSet<String> = BTreeSet::new();
    let mut found = vec![];
    for request in reuse::steps(block, &files)
        .into_iter()
        .flat_map(|s| s.request)
    {
        found.extend(read_by_name(planned, &request).filter(|&read| {
            let id = planned[read].1.as_ref().map(|r| r.id.as_str());
            id.is_ok_and(|id| !sent.contains(id))
        }));
        sent.insert(request.id);
    }
    found
}

/// The places of the requests `request` names in its `{{name.response...}}`s.
fn read_by_name(planned: &[Entry], request: &ApiRequest) -> impl Iterator<Item = usize> {
    read_from(request).filter_map(|name| read_by(planned, request, &name))
}

/// The request `name` means in `request`, as request variables find it: the first of its
/// own file, else of the files it imports, in order.
fn read_by(planned: &[Entry], request: &ApiRequest, name: &str) -> Option<usize> {
    let own = reuse::file_of(&request.id);
    std::iter::once(own)
        .chain(reuse::imported_paths(request))
        .find_map(|file| {
            planned.iter().position(|(n, r)| {
                n == name && r.as_ref().is_ok_and(|r| reuse::file_of(&r.id) == file)
            })
        })
}

/// Why `name` names no request, listing the names there are.
fn no_such_request(planned: &[Entry], name: &str) -> String {
    let names: Vec<&str> = planned
        .iter()
        .filter(|(_, r)| r.is_ok())
        .map(|(n, _)| n.as_str())
        .collect();
    let found = match names.is_empty() {
        true => "none".to_string(),
        false => names.join(", "),
    };
    format!("no request named {name:?} (found: {found})")
}

/// The names of the requests whose responses `request` reads, from its URL, headers and
/// body.
fn read_from(request: &ApiRequest) -> impl Iterator<Item = String> + '_ {
    let headers = request
        .headers
        .iter()
        .flat_map(|(name, value)| [name.as_str(), value.as_str()]);
    std::iter::once(request.url.as_str())
        .chain(headers)
        .chain(request.body.content.as_deref())
        .flat_map(variables::placeholders)
        .filter_map(|inner| variables::request_variable(inner)?.ok())
        .map(|variable| variable.request)
}

// -----------------------------------------
// Output
// -----------------------------------------

/// What to print for `run`, the request sent after `printed` others: a JSON line, or its
/// text, set apart by a blank line when it prints in full after others.
pub fn output(run: &RequestRun, asked: bool, json_lines: bool, printed: usize) -> Vec<String> {
    match json_lines {
        true => vec![json(run, asked)],
        false if asked && printed > 0 => std::iter::once(String::new())
            .chain(text(run, asked))
            .collect(),
        false => text(run, asked),
    }
}

/// The text lines for `run`, one per item: in full when it was asked for, with a blank line
/// before its body and before its tests and notes; else the one line `reqtuitui run` prints.
pub fn text(run: &RequestRun, asked: bool) -> Vec<String> {
    match (&run.outcome, asked) {
        (Outcome::Answered(answer), true) => {
            let head = [
                format!("{} {}: {}", mark(run), run.title(), answer.target),
                format!("{} ({} ms)", answer.status, answer.duration_ms),
            ];
            let headers = answer.headers.iter().map(|(n, v)| format!("{n}: {v}"));
            let body: Vec<String> = prettify_json(&answer.body)
                .lines()
                .map(String::from)
                .collect();
            let notes: Vec<String> = run::request_lines(run).into_iter().skip(1).collect();
            head.into_iter()
                .chain(headers)
                .chain(paragraph(body))
                .chain(paragraph(notes))
                .collect()
        }
        _ => run::request_lines(run),
    }
}

/// `lines` after a blank line, or nothing when there are none.
fn paragraph(lines: Vec<String>) -> Vec<String> {
    match lines.is_empty() {
        true => lines,
        false => std::iter::once(String::new()).chain(lines).collect(),
    }
}

/// The word that opens a request's full output: whether it passed.
fn mark(run: &RequestRun) -> &'static str {
    match run.passed() {
        true => "ok",
        false => "FAIL",
    }
}

/// `run` as one line of JSON: version, file, name, whether it was asked for, whether it
/// passed, why it failed, and, when answered, the request sent and the whole response
/// with its test results, cookie notes and logs.
pub fn json(run: &RequestRun, asked: bool) -> String {
    let mut object = json!({
        "version": JSON_VERSION,
        "file": run.file,
        "name": run.name,
        "asked": asked,
        "passed": run.passed(),
        "error": run.problem(),
        "tests": run.tests().iter().map(|t| json!({
            "name": t.name,
            "passed": t.passed,
            "message": t.message,
        })).collect::<Vec<Value>>(),
    });
    // Version 1 adds these two, only for a request sent once per value of a list: which send
    // this is, from 0 as in `request.iteration()`, and how many there are.
    if let Some(turn) = run.turn {
        object["iteration"] = json!(turn.at);
        object["iterations"] = json!(turn.of);
    }
    if let Outcome::Answered(answer) = &run.outcome {
        let response = json!({
            "request": answer.target,
            "status": answer.status,
            "duration_ms": answer.duration_ms,
            "headers": answer.headers.iter().map(|(n, v)| json!({"name": n, "value": v})).collect::<Vec<Value>>(),
            "body": answer.body,
            "cookie_notes": answer.cookie_notes,
            "logs": answer.handlers.iter().flat_map(|h| &h.logs).collect::<Vec<_>>(),
            // Version 1 adds this field: where `>>` saved the body (`null` when nothing was).
            "saved_to": answer.saved.as_ref().and_then(|s| s.as_ref().ok()),
            // And this one: a note for each `# @` line it doesn't act on.
            "directive_notes": answer.directive_notes,
            // And this one: the messages of a GraphQL response's `errors` array.
            "graphql_errors": answer.graphql_errors,
            // And this one: a WebSocket request's conversation (`null` for HTTP).
            "messages": answer.messages,
            // And this one: a streamed response's lines and how its reading ended
            // (`null` for any other).
            "stream": answer.stream,
        });
        if let (Value::Object(object), Value::Object(response)) = (&mut object, response) {
            object.extend(response);
        }
    }
    object.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::{HandlerOutcome, TestResult};
    use crate::run::Answer;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn options(words: &[&str]) -> Options {
        match parse_args(&args(words)) {
            Ok(Command::Send(options)) => options,
            other => panic!("{words:?}: {other:?}"),
        }
    }

    #[test]
    fn a_file_and_an_optional_request_name_with_options_in_any_order() {
        assert_eq!(
            options(&[
                "--json",
                "api/a#b.http#get user",
                "--env=dev",
                "--env-file",
                "e.json"
            ]),
            Options {
                file: "api/a#b.http".into(),
                name: Some("get user".into()),
                env: Some("dev".into()),
                env_file: Some("e.json".into()),
                private_env_file: None,
                json: true,
            }
        );
        assert_eq!(
            options(&["a.http", "--private-env-file=p.json"]),
            Options {
                file: "a.http".into(),
                private_env_file: Some("p.json".into()),
                ..Options::default()
            }
        );
        assert_eq!(parse_args(&args(&["x", "-h"])), Ok(Command::Help));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Command::Help));
    }

    #[test]
    fn bad_arguments_say_what_is_wrong() {
        let error = |words: &[&str]| parse_args(&args(words)).unwrap_err();
        assert_eq!(error(&[]), "no .http file given");
        assert_eq!(
            error(&["a.http", "b.http"]),
            "only one file can be sent; \"b.http\" is a second"
        );
        assert_eq!(error(&["a.http", "--env"]), "--env needs a value");
        assert_eq!(error(&["a.http", "--json=yes"]), "--json takes no value");
        assert_eq!(
            error(&["a.http", "--report", "tap"]),
            "unknown option --report"
        );
        assert_eq!(
            error(&["a.http#"]),
            "no request name after '#' in \"a.http#\""
        );
        assert_eq!(error(&["#x"]), "no file before '#' in \"#x\"");
    }

    const FILE: &str = "### login
POST http://h/login

### profile
GET http://h/me
Authorization: Bearer {{login.response.body.$.token}}

### other
DELETE http://h/all

### orders
GET http://h/orders/{{profile.response.body.$.id}}?t={{ login.response.headers.X }}

### bad
NOPE
";

    fn planned() -> Vec<(String, Result<ApiRequest, String>)> {
        run::requests("a.http", FILE)
    }

    fn picked(name: Option<&str>) -> Vec<(usize, bool)> {
        chosen(&planned(), planned().len(), name)
            .unwrap()
            .into_iter()
            .map(|c| (c.index, c.asked))
            .collect()
    }

    #[test]
    fn a_named_request_brings_only_the_requests_it_reads_and_theirs_in_file_order() {
        assert_eq!(picked(Some("login")), [(0, true)]);
        assert_eq!(picked(Some("profile")), [(0, false), (1, true)]);
        assert_eq!(picked(Some("orders")), [(0, false), (1, false), (3, true)]);
    }

    #[test]
    fn no_name_sends_every_request_asked_for() {
        let all = picked(None);
        assert_eq!(all.len(), planned().len());
        assert!(
            all.iter()
                .enumerate()
                .all(|(i, &(index, asked))| index == i && asked)
        );
    }

    #[test]
    fn an_unknown_name_lists_the_requests_there_are() {
        let names = planned()
            .iter()
            .filter(|(_, r)| r.is_ok())
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(
            chosen(&planned(), planned().len(), Some("nope")),
            Err(format!("no request named \"nope\" (found: {names})"))
        );
        assert_eq!(
            chosen(&[], 0, Some("x")),
            Err("no request named \"x\" (found: none)".to_string())
        );
    }

    #[test]
    fn a_request_that_reads_itself_or_a_missing_one_brings_nothing_more() {
        let planned = run::requests(
            "a.http",
            "### a\nGET http://h/{{a.response.body.*}}/{{ghost.response.body.*}}\n",
        );
        assert_eq!(
            chosen(&planned, planned.len(), Some("a")).unwrap(),
            [Chosen {
                index: 0,
                asked: true
            }]
        );
    }

    fn answered(tests: Vec<TestResult>) -> RequestRun {
        RequestRun {
            file: "a.http".into(),
            name: "login".into(),
            turn: None,
            outcome: Outcome::Answered(Box::new(Answer {
                saved: None,
                messages: None,
                stream: None,
                target: "POST http://h/login".into(),
                status: 201,
                duration_ms: 7,
                headers: vec![("content-type".into(), "application/json".into())],
                body: r#"{"token":"t"}"#.into(),
                cookie_notes: vec!["x: no domain".into()],
                directive_notes: vec!["directive not used: # @what".into()],
                graphql_errors: vec!["no user".into()],
                handlers: Some(HandlerOutcome {
                    changes: vec![],
                    tests,
                    logs: vec!["hi".into()],
                    error: None,
                }),
            })),
        }
    }

    fn test(name: &str, passed: bool) -> TestResult {
        TestResult {
            name: name.into(),
            passed,
            message: (!passed).then(|| "expected 1".into()),
        }
    }

    #[test]
    fn a_request_asked_for_prints_status_headers_body_and_its_tests() {
        let run = answered(vec![test("has a token", true), test("is one", false)]);
        assert!(text(&run, true).iter().all(|line| !line.contains('\n')));
        assert_eq!(
            text(&run, true).join("\n"),
            "FAIL login: POST http://h/login
201 (7 ms)
content-type: application/json

{
  \"token\": \"t\"
}

    ok   has a token
    FAIL is one: expected 1
    note cookie not stored: x: no domain
    note directive not used: # @what
    note GraphQL errors: no user
    log  hi"
        );
    }

    #[test]
    fn a_request_sent_for_its_response_or_not_answered_prints_one_line() {
        let run = answered(vec![]);
        assert_eq!(text(&run, false), run::request_lines(&run));
        let not_sent = RequestRun {
            outcome: Outcome::NotSent("{{x}} is not defined".into()),
            ..run
        };
        assert_eq!(
            text(&not_sent, true),
            ["  FAIL login: not sent: {{x}} is not defined"]
        );
    }

    #[test]
    fn an_answer_with_no_body_or_notes_prints_just_its_head() {
        let mut run = answered(vec![]);
        if let Outcome::Answered(answer) = &mut run.outcome {
            answer.body.clear();
            answer.headers.clear();
            answer.directive_notes.clear();
            answer.graphql_errors.clear();
            answer.cookie_notes.clear();
            answer.handlers = None;
        }
        assert_eq!(
            text(&run, true),
            ["ok login: POST http://h/login", "201 (7 ms)"]
        );
    }

    #[test]
    fn only_a_request_in_full_after_others_is_set_apart_and_json_never_is() {
        let run = answered(vec![]);
        let starts_blank = |asked, printed| output(&run, asked, false, printed)[0].is_empty();
        assert!(starts_blank(true, 1));
        assert!(!starts_blank(true, 0));
        assert!(!starts_blank(false, 1));
        assert_eq!(output(&run, true, true, 1), [json(&run, true)]);
    }

    #[test]
    fn json_is_one_versioned_line_with_the_whole_response() {
        let line = json(&answered(vec![test("is one", false)]), true);
        assert!(!line.contains('\n'));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            value,
            json!({
                "version": 1,
                "file": "a.http",
                "name": "login",
                "asked": true,
                "passed": false,
                "error": null,
                "tests": [{"name": "is one", "passed": false, "message": "expected 1"}],
                "request": "POST http://h/login",
                "status": 201,
                "duration_ms": 7,
                "headers": [{"name": "content-type", "value": "application/json"}],
                "body": "{\"token\":\"t\"}",
                "cookie_notes": ["x: no domain"],
                "logs": ["hi"],
                "saved_to": null,
                "directive_notes": ["directive not used: # @what"],
                "graphql_errors": ["no user"],
                "messages": null,
                "stream": null,
            })
        );
        let mut talked = answered(vec![]);
        if let Outcome::Answered(answer) = &mut talked.outcome {
            use crate::websocket::{Direction, Message};
            answer.messages = Some(vec![Message::new(Direction::Received, "hi")]);
        }
        let value: Value = serde_json::from_str(&json(&talked, true)).unwrap();
        assert_eq!(
            value["messages"],
            json!([{"direction": "received", "text": "hi"}])
        );
        let mut saved = answered(vec![]);
        if let Outcome::Answered(answer) = &mut saved.outcome {
            answer.saved = Some(Ok("out/a-1.json".into()));
        }
        let value: Value = serde_json::from_str(&json(&saved, true)).unwrap();
        assert_eq!(value["saved_to"], "out/a-1.json");
        if let Outcome::Answered(answer) = &mut saved.outcome {
            answer.saved = Some(Err("write out/a.json: denied".into()));
        }
        let value: Value = serde_json::from_str(&json(&saved, true)).unwrap();
        assert_eq!(value["saved_to"], Value::Null);
        assert_eq!(
            value["error"],
            "response not saved: write out/a.json: denied"
        );
        assert_eq!(
            text(&saved, false)[1],
            "    FAIL response not saved: write out/a.json: denied"
        );
    }

    #[test]
    fn json_for_a_request_not_answered_has_its_error_and_no_response() {
        let run = RequestRun {
            file: "a.http".into(),
            name: "down".into(),
            turn: None,
            outcome: Outcome::Failed("send GET: refused".into()),
        };
        let value: Value = serde_json::from_str(&json(&run, false)).unwrap();
        assert_eq!(
            value,
            json!({
                "version": 1,
                "file": "a.http",
                "name": "down",
                "asked": false,
                "passed": false,
                "error": "request failed: send GET: refused",
                "tests": [],
            })
        );
    }

    /// The ids sent for `name` of `a.http`, in order, when `texts` are the files in reach.
    fn ids_for(texts: &[(&str, &str)], name: &str) -> Vec<String> {
        let own = run::requests(texts[0].0, texts[0].1);
        let count = own.len();
        let library = reuse::load(texts[0].0, &own, |path| {
            let found = texts.iter().find(|(p, _)| *p == path);
            found.map(|(_, t)| t.to_string()).ok_or("gone".to_string())
        });
        let planned = [own, reuse::others(&library, texts[0].0)].concat();
        chosen(&planned, count, Some(name))
            .unwrap()
            .into_iter()
            .map(|c| planned[c.index].1.clone().unwrap().id)
            .collect()
    }

    const ME: &str = "import b.http\n\n### own\nGET /\n\n### me\nGET /{{login.response.body.*}}/{{own.response.body.*}}\n";

    #[test]
    fn an_imported_request_it_reads_goes_first_after_what_that_reads() {
        let b = "### key\nGET /\n\n### login\nGET /{{key.response.body.*}}\n";
        assert_eq!(
            ids_for(&[("a.http", ME), ("b.http", b)], "me"),
            ["b.http#0", "b.http#1", "a.http#0", "a.http#1"]
        );
        // Though the file's own, its first request included, is read before it.
        let own_first = "import b.http\n\n### own\nGET /\n\n### me\nGET /{{own.response.body.*}}/{{login.response.body.*}}\n";
        assert_eq!(
            ids_for(&[("a.http", own_first), ("b.http", b)], "me"),
            ["b.http#0", "b.http#1", "a.http#0", "a.http#1"]
        );
        // The file's own request of a name wins over an imported one.
        let own = "import b.http\n\n### me\nGET /{{login.response.body.*}}\n\n### login\nGET /\n";
        assert_eq!(
            ids_for(&[("a.http", own), ("b.http", b)], "me"),
            ["a.http#0", "a.http#1"]
        );
    }

    #[test]
    fn a_run_block_brings_what_its_requests_read_but_not_what_it_sends_itself() {
        let b = "### login\nGET /\n\n### me\nGET /{{login.response.body.*}}\n";
        let sent = |lines: &str| {
            let a = format!("import b.http\n\n### go\n{lines}\n");
            ids_for(&[("a.http", &a), ("b.http", b)], "go")
        };
        assert_eq!(sent("run #me"), ["b.http#0", "a.http#0"]);
        assert_eq!(sent("run ./b.http"), ["a.http#0"]);
        assert_eq!(sent("run #me\nrun #login"), ["b.http#0", "a.http#0"]);
        assert_eq!(sent("run #nope"), ["a.http#0"]);
    }
    #[test]
    fn a_send_of_a_list_says_which_it_is() {
        let run = RequestRun {
            turn: Some(crate::value_lists::Turn { at: 1, of: 3 }),
            ..answered(vec![])
        };
        let value: Value = serde_json::from_str(&json(&run, true)).unwrap();
        assert_eq!(
            (&value["iteration"], &value["iterations"]),
            (&json!(1), &json!(3))
        );
        assert_eq!(
            value["name"],
            run.name.as_str(),
            "the name stays the request's own"
        );
        assert!(text(&run, true)[0].contains(&format!("{} (2 of 3): ", run.name)));
    }
}
