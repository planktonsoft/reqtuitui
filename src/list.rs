//! `reqtuitui list`: the requests of `.http` files and the environments beside them, for a
//! person or a coding agent choosing what to send.
//!
//! The rule: each request is listed by file, name, method and URL as written, with the
//! requests it reads a response from and the variables it needs from an environment. A
//! variable is needed unless it is a request variable (`{{login.response...}}`), a built-in
//! (`{{$...}}`), or a global an inline handler in the same file sets
//! (`client.global.set("name", ...)`). Each environment is listed by name with the names of
//! the variables it sets, each marked private when it comes from the private env file;
//! values are never listed. A request or env file that can't be read is listed with why.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::models::{ApiRequest, Environment, Handler};
use crate::run;
use crate::value_lists;
use crate::variables;

pub const USAGE: &str = "\
usage: reqtuitui list [--json] [<files or folders>...]

Lists the requests of .http files (default: ./http, as the app keeps them) with the
requests each reads a response from and the variables each needs from an environment, then
the environments in the env files beside them, with the names of their variables (never
their values). Exits 1 if a request or env file could not be read, 2 if a path is missing.

options:
  --json      the list as one JSON object
  -h, --help  show this help";

/// The version of the `--json` object. A new version only adds fields.
pub const JSON_VERSION: u32 = 1;

/// Where requests are listed from when no path is given: where the app keeps them.
pub const DEFAULT_PATH: &str = "http";

// -----------------------------------------
// Command line
// -----------------------------------------

/// What `reqtuitui list` was asked to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    List(Options),
}

/// What to list and how.
#[derive(Debug, PartialEq)]
pub struct Options {
    /// Files and folders, in the order given; [`DEFAULT_PATH`] when none were.
    pub paths: Vec<PathBuf>,
    pub json: bool,
}

/// The command `args`, the words after `list`, ask for, or why they can't be read.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut options = Options {
        paths: vec![],
        json: false,
    };
    for arg in args {
        match run::option(arg) {
            None => options.paths.push(arg.into()),
            Some(("-h" | "--help", _)) => return Ok(Command::Help),
            Some(("--json", None)) => options.json = true,
            Some(("--json", Some(_))) => return Err("--json takes no value".into()),
            Some((name, _)) => return Err(format!("unknown option {name}")),
        }
    }
    if options.paths.is_empty() {
        options.paths.push(DEFAULT_PATH.into());
    }
    Ok(Command::List(options))
}

// -----------------------------------------
// Requests
// -----------------------------------------

/// One request as listed: what identifies it and what it needs, or why it can't be read.
#[derive(Debug, PartialEq)]
pub enum Entry {
    Request {
        name: String,
        method: String,
        url: String,
        /// The requests whose responses it reads, in the order it first names them.
        reads: Vec<String>,
        /// The variables an environment must set, sorted.
        needs: Vec<String>,
        /// A note for each `# @` line above it that reqtuitui doesn't act on.
        notes: Vec<String>,
    },
    Unreadable {
        name: String,
        error: String,
    },
}

/// A `.http` file's requests as listed.
#[derive(Debug, PartialEq)]
pub struct FileEntry {
    pub file: String,
    pub requests: Vec<Entry>,
}

/// The requests of the file `file`, whose text is `text`.
pub fn file_entry(file: &str, text: &str) -> FileEntry {
    let planned = run::requests(file, text);
    let readable: Vec<&ApiRequest> = planned
        .iter()
        .filter_map(|(_, r)| r.as_ref().ok())
        .collect();
    let globals = globals_set(&readable);
    let requests = planned
        .iter()
        .map(|(name, request)| match request {
            Ok(request) => entry(request, &globals),
            Err(error) => Entry::Unreadable {
                name: name.clone(),
                error: error.clone(),
            },
        })
        .collect();
    FileEntry {
        file: file.to_string(),
        requests,
    }
}

/// The values of the in-place variables `request` uses, directly or through another one's
/// value, in the order they are found.
fn used_in_place_values(request: &ApiRequest) -> Vec<&str> {
    let mut wanted: Vec<&str> = variables::texts(request)
        .flat_map(variables::placeholders)
        .collect();
    let mut values = vec![];
    let mut seen = BTreeSet::new();
    while let Some(name) = wanted.pop() {
        let found = request.in_place.iter().find(|(n, _)| n == name);
        if let Some((_, value)) = found.filter(|(n, _)| seen.insert(n.as_str())) {
            values.push(value.as_str());
            wanted.extend(variables::placeholders(value));
        }
    }
    values
}

/// `request` as listed, given the `globals` its file's scripts set.
fn entry(request: &ApiRequest, globals: &BTreeSet<String>) -> Entry {
    let mut reads = vec![];
    let mut needs = BTreeSet::new();
    // What its own pre-request scripts set fills it like a global.
    let mut globals = globals.clone();
    globals.extend(set_by(&request.pre_request, "request.variables.set("));
    // An in-place variable fills it too, but its value may need the environment itself.
    globals.extend(request.in_place.iter().map(|(name, _)| name.clone()));
    let globals = &globals;
    let in_place = used_in_place_values(request);
    for inner in variables::texts(request)
        .chain(in_place)
        .flat_map(variables::placeholders)
    {
        match variables::request_variable(inner) {
            Some(Ok(variable)) if !reads.contains(&variable.request) => {
                reads.push(variable.request)
            }
            Some(_) => {}
            None => needs.extend(needed(inner, globals)),
        }
    }
    Entry::Request {
        name: request.name.clone(),
        method: format!("{:?}", request.method),
        url: request.url.trim().to_string(),
        reads,
        needs: needs.into_iter().collect(),
        notes: crate::directives::notes(&request.directives),
    }
}

/// The variable an environment must set for the placeholder `inner`: none for a built-in
/// (`$...`) or a global the file's handlers set. Of a path into a list or object
/// (`$.users..name`, `users[0]`) it is the name the path starts at; a dotted name may be one
/// variable or a path, so it is given whole.
fn needed(inner: &str, globals: &BTreeSet<String>) -> Option<String> {
    let inner = inner.trim();
    let root = value_lists::root(inner);
    let name = match value_lists::is_path(inner) || inner.contains('[') {
        true => root,
        false => inner,
    };
    let set = globals.contains(name) || globals.contains(root);
    (!name.is_empty() && !name.starts_with('$') && !set).then(|| name.to_string())
}

/// The globals the inline handlers and pre-request scripts of `requests` set with
/// `client.global.set("name", ...)`.
fn globals_set(requests: &[&ApiRequest]) -> BTreeSet<String> {
    requests
        .iter()
        .flat_map(|r| r.response_handlers.iter().chain(&r.pre_request))
        .flat_map(|script| set_by(std::slice::from_ref(script), "client.global.set("))
        .collect()
}

/// The names the inline `scripts` pass to `call` (such as `client.global.set(`) as a
/// quoted first argument.
fn set_by<'a>(scripts: &'a [Handler], call: &'a str) -> impl Iterator<Item = String> + 'a {
    scripts
        .iter()
        .filter_map(|handler| match handler {
            Handler::Script(script) => Some(script.as_str()),
            Handler::File(_) => None,
        })
        .flat_map(move |script| names_passed(script, call))
}

/// The names `script` passes to `call` as a quoted first argument.
fn names_passed<'a>(script: &'a str, call: &'a str) -> impl Iterator<Item = String> + 'a {
    script.split(call).skip(1).filter_map(|call| {
        let call = call.trim_start();
        let quote = call.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let rest = &call[1..];
        rest.find(quote).map(|end| rest[..end].to_string())
    })
}

// -----------------------------------------
// Environments
// -----------------------------------------

/// An environment as listed: its name and the names of its variables, each with whether it
/// comes from the private env file.
#[derive(Debug, PartialEq)]
pub struct EnvEntry {
    pub name: String,
    pub variables: Vec<(String, bool)>,
}

/// The env files of one folder as listed: their environments, or why they can't be read.
#[derive(Debug, PartialEq)]
pub struct EnvFolder {
    pub folder: String,
    pub environments: Result<Vec<EnvEntry>, String>,
}

/// `env` as listed, without its values.
pub fn env_entry(env: &Environment) -> EnvEntry {
    EnvEntry {
        name: env.name.clone(),
        variables: env
            .variables
            .iter()
            .filter(|v| !env.structured.contains_key(&v.key))
            .map(|v| (v.key.clone(), v.private))
            .chain((env.structured.iter()).map(|(name, held)| (name.clone(), held.private)))
            .collect(),
    }
}

// -----------------------------------------
// Output
// -----------------------------------------

/// Whether anything listed could not be read.
pub fn has_errors(files: &[FileEntry], envs: &[EnvFolder]) -> bool {
    let unreadable = |entry: &Entry| matches!(entry, Entry::Unreadable { .. });
    files.iter().flat_map(|f| &f.requests).any(unreadable)
        || envs.iter().any(|e| e.environments.is_err())
}

/// The list as text: each file and its requests, then each folder's environments.
pub fn text(files: &[FileEntry], envs: &[EnvFolder]) -> Vec<String> {
    let requests = files.iter().flat_map(|file| {
        std::iter::once(file.file.clone()).chain(file.requests.iter().flat_map(request_lines))
    });
    let environments = envs.iter().flat_map(|folder| {
        let heading = format!("environments in {}", folder.folder);
        std::iter::once(heading).chain(env_lines(&folder.environments))
    });
    requests.chain(environments).collect()
}

/// One request's line, then a line for each of its notes.
fn request_lines(entry: &Entry) -> Vec<String> {
    let notes = match entry {
        Entry::Request { notes, .. } => notes.as_slice(),
        Entry::Unreadable { .. } => &[],
    };
    std::iter::once(request_line(entry))
        .chain(notes.iter().map(|note| format!("    note {note}")))
        .collect()
}

/// One request's line: name, method and URL, then what it reads and needs.
fn request_line(entry: &Entry) -> String {
    match entry {
        Entry::Request {
            name,
            method,
            url,
            reads,
            needs,
            ..
        } => {
            let mut line = format!("  {name}: {method} {url}");
            if !reads.is_empty() {
                line.push_str(&format!("  reads {}", reads.join(", ")));
            }
            if !needs.is_empty() {
                line.push_str(&format!("  needs {}", needs.join(", ")));
            }
            line
        }
        Entry::Unreadable { name, error } => format!("  {name}: cannot read: {error}"),
    }
}

/// A folder's environment lines, or why its env files can't be read.
fn env_lines(environments: &Result<Vec<EnvEntry>, String>) -> Vec<String> {
    match environments {
        Err(error) => vec![format!("  cannot read: {error}")],
        Ok(envs) if envs.is_empty() => vec!["  none".into()],
        Ok(envs) => envs.iter().map(env_line).collect(),
    }
}

/// One environment's line: its name and its variables' names, private ones marked.
fn env_line(env: &EnvEntry) -> String {
    let names: Vec<String> = env
        .variables
        .iter()
        .map(|(name, private)| match private {
            true => format!("{name} (private)"),
            false => name.clone(),
        })
        .collect();
    match names.is_empty() {
        true => format!("  {}", env.name),
        false => format!("  {}: {}", env.name, names.join(", ")),
    }
}

/// The list as one JSON object: version, files with their requests, and env folders with
/// their environments.
pub fn json(files: &[FileEntry], envs: &[EnvFolder]) -> String {
    json!({
        "version": JSON_VERSION,
        "files": files.iter().map(file_json).collect::<Vec<Value>>(),
        "environments": envs.iter().map(folder_json).collect::<Vec<Value>>(),
    })
    .to_string()
}

fn file_json(file: &FileEntry) -> Value {
    json!({
        "file": file.file,
        "requests": file.requests.iter().map(entry_json).collect::<Vec<Value>>(),
    })
}

fn entry_json(entry: &Entry) -> Value {
    match entry {
        Entry::Request {
            name,
            method,
            url,
            reads,
            needs,
            notes,
        } => json!({
            "name": name, "method": method, "url": url, "reads": reads, "needs": needs,
            "directive_notes": notes,
        }),
        Entry::Unreadable { name, error } => json!({"name": name, "error": error}),
    }
}

fn folder_json(folder: &EnvFolder) -> Value {
    match &folder.environments {
        Ok(envs) => json!({
            "folder": folder.folder,
            "environments": envs.iter().map(|env| json!({
                "name": env.name,
                "variables": env.variables.iter().map(|(name, private)| json!({
                    "name": name,
                    "private": private,
                })).collect::<Vec<Value>>(),
            })).collect::<Vec<Value>>(),
        }),
        Err(error) => json!({"folder": folder.folder, "error": error}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_file;
    use proptest::prelude::*;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn paths_default_to_the_apps_folder_and_json_is_a_flag() {
        assert_eq!(
            parse_args(&[]),
            Ok(Command::List(Options {
                paths: vec![PathBuf::from("http")],
                json: false
            }))
        );
        assert_eq!(
            parse_args(&words(&["a.http", "--json", "api"])),
            Ok(Command::List(Options {
                paths: vec!["a.http".into(), "api".into()],
                json: true
            }))
        );
        assert_eq!(parse_args(&words(&["x", "--help"])), Ok(Command::Help));
        assert_eq!(parse_args(&words(&["-h"])), Ok(Command::Help));
        assert_eq!(
            parse_args(&words(&["--json=1"])),
            Err("--json takes no value".into())
        );
        assert_eq!(
            parse_args(&words(&["--env", "dev"])),
            Err("unknown option --env".into())
        );
    }

    const API: &str = r#"### login
POST https://{{host}}/login
Content-Type: application/json

{"user": "{{user}}", "password": "{{password}}", "sig": "{{sig}}"}

> {%
    client.global.set("session", response.body.session);
    client.global.set( 'other' , 1);
%}

### me
GET https://{{host}}/me?id={{$random.uuid}}
Authorization: Bearer {{login.response.body.$.token}}
X-Session: {{session}}
X-Trace: {{login.response.headers.X-Trace}}
X-Stamp: {{stamp}}

### orders
< {% request.variables.set("sig", 1); client.global.set("stamp", 2); %}
GET https://{{ host }}/orders/{{me.response.body.$.id}}
Authorization: {{$auth.token("api")}}
X-Sig: {{sig}}

>> ./out/{{login.response.body.$.id}}-{{dir}}-{{$timestamp}}.json
"#;

    fn request(name: &str, method: &str, url: &str, reads: &[&str], needs: &[&str]) -> Entry {
        Entry::Request {
            name: name.into(),
            method: method.into(),
            url: url.into(),
            reads: reads.iter().map(|s| s.to_string()).collect(),
            needs: needs.iter().map(|s| s.to_string()).collect(),
            notes: vec![],
        }
    }

    #[test]
    fn a_websocket_request_is_listed_with_its_method() {
        let listed = file_entry(
            "w.http",
            "### chat\nWEBSOCKET ws://{{host}}/chat\n\n===\nhi\n",
        );
        assert_eq!(
            text(&[listed], &[]),
            ["w.http", "  chat: WEBSOCKET ws://{{host}}/chat  needs host"]
        );
    }

    #[test]
    fn a_directive_it_does_not_act_on_is_noted_under_its_request() {
        let listed = file_entry("d.http", "### a\n# @no-log\n# @what\nGET /a\n");
        assert_eq!(
            text(&[listed], &[]),
            [
                "d.http",
                "  a: GET /a",
                "    note directive not used: # @what"
            ]
        );
        let listed = file_entry("d.http", "### a\n# @what\nGET /a\n");
        assert_eq!(
            entry_json(&listed.requests[0])["directive_notes"],
            json!(["directive not used: # @what"])
        );
    }

    #[test]
    fn a_request_lists_what_it_reads_and_what_an_environment_must_set() {
        let listed = file_entry("api.http", API);
        assert_eq!(listed.file, "api.http");
        assert_eq!(
            listed.requests,
            [
                request(
                    "login",
                    "POST",
                    "https://{{host}}/login",
                    &[],
                    &["host", "password", "sig", "user"]
                ),
                request(
                    "me",
                    "GET",
                    "https://{{host}}/me?id={{$random.uuid}}",
                    &["login"],
                    &["host"]
                ),
                request(
                    "orders",
                    "GET",
                    "https://{{ host }}/orders/{{me.response.body.$.id}}",
                    &["me", "login"],
                    &["dir", "host"]
                ),
            ]
        );
    }

    #[test]
    fn globals_are_the_quoted_names_set_by_inline_handlers() {
        let names: Vec<String> = names_passed(
            "client.global.set(\"a\", 1); client.global.set( 'b' ,2); client.global.set(x, 3); client.global.set(\"open",
            "client.global.set(",
        )
        .collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(needed(" host ", &BTreeSet::new()).as_deref(), Some("host"));
        assert_eq!(needed("$uuid", &BTreeSet::new()), None);
        assert_eq!(needed("  ", &BTreeSet::new()), None);
        assert_eq!(needed("a", &BTreeSet::from(["a".to_string()])), None);
    }

    #[test]
    fn a_handler_in_a_file_sets_no_global_that_can_be_seen() {
        let text = "### a\nGET http://h/{{token}}\n\n> set.js\n";
        let listed = file_entry("a.http", text);
        assert_eq!(
            listed.requests,
            [request("a", "GET", "http://h/{{token}}", &[], &["token"])]
        );
    }

    #[test]
    fn an_unreadable_request_is_listed_with_why() {
        let listed = file_entry(
            "bad.http",
            "### ok\nGET http://h/\n\n### broken\nTRACE http://h/\n",
        );
        assert!(matches!(&listed.requests[0], Entry::Request { name, .. } if name == "ok"));
        match &listed.requests[1] {
            Entry::Unreadable { name, error } => {
                assert_eq!(name, "request 2");
                assert!(!error.is_empty());
            }
            other => panic!("{other:?}"),
        }
        assert!(has_errors(&[listed], &[]));
    }

    fn envs() -> Vec<EnvEntry> {
        let files = env_file::parse(
            Some(r#"{"dev": {"host": "localhost", "user": "me"}, "prod": {}}"#),
            Some(r#"{"dev": {"password": "s3cret"}, "local": {"token": "t"}}"#),
        )
        .unwrap();
        files.environments().iter().map(env_entry).collect()
    }

    #[test]
    fn environments_list_variable_names_never_values() {
        let envs = envs();
        assert_eq!(
            envs,
            [
                EnvEntry {
                    name: "dev".into(),
                    variables: vec![
                        ("host".into(), false),
                        ("user".into(), false),
                        ("password".into(), true)
                    ],
                },
                EnvEntry {
                    name: "prod".into(),
                    variables: vec![],
                },
                EnvEntry {
                    name: "local".into(),
                    variables: vec![("token".into(), true)],
                },
            ]
        );
        let folders = [EnvFolder {
            folder: "http".into(),
            environments: Ok(envs),
        }];
        let all = format!(
            "{}\n{}",
            text(&[], &folders).join("\n"),
            json(&[], &folders)
        );
        for value in ["localhost", "s3cret", "\"t\""] {
            assert!(!all.contains(value), "{value} leaked: {all}");
        }
    }

    #[test]
    fn a_name_an_in_place_variable_sets_is_not_needed_but_what_its_value_uses_is() {
        let src = "\
@base = {{host}}/{{ver}}
@ver = v1
@unused = {{nobody}}

### a
GET {{base}}/a?t={{token}}

### b
# The file's last line for a name sets it for every request.
@ver = {{env_ver}}
GET {{ver}}/b
";
        let entry = file_entry("api.http", src);
        let needs: Vec<_> = entry
            .requests
            .iter()
            .map(|r| match r {
                Entry::Request { needs, .. } => needs.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            needs,
            [
                vec!["env_ver".to_string(), "host".into(), "token".into()],
                vec!["env_ver".to_string()]
            ]
        );
    }

    #[test]
    fn the_text_list_shows_files_requests_and_environments() {
        let files = [
            file_entry("api.http", API),
            file_entry("bad.http", "### x\nTRACE http://h/\n"),
        ];
        let folders = [
            EnvFolder {
                folder: "http".into(),
                environments: Ok(envs()),
            },
            EnvFolder {
                folder: "empty".into(),
                environments: Ok(vec![]),
            },
            EnvFolder {
                folder: "broken".into(),
                environments: Err("read http-client.env.json: expected value".into()),
            },
        ];
        let lines = text(&files, &folders);
        let expected_start = [
            "api.http",
            "  login: POST https://{{host}}/login  needs host, password, sig, user",
            "  me: GET https://{{host}}/me?id={{$random.uuid}}  reads login  needs host",
            "  orders: GET https://{{ host }}/orders/{{me.response.body.$.id}}  reads me, login  needs dir, host",
            "bad.http",
        ];
        assert_eq!(lines[..5], expected_start);
        assert!(
            lines[5].starts_with("  request 1: cannot read: method \"TRACE\""),
            "{}",
            lines[5]
        );
        assert_eq!(
            lines[6..],
            [
                "environments in http",
                "  dev: host, user, password (private)",
                "  prod",
                "  local: token (private)",
                "environments in empty",
                "  none",
                "environments in broken",
                "  cannot read: read http-client.env.json: expected value",
            ]
        );
        assert!(has_errors(&[], &folders[2..]));
        assert!(!has_errors(&files[..1], &folders[..2]));
    }

    #[test]
    fn the_json_list_is_one_versioned_object() {
        let files = [
            file_entry("api.http", API),
            file_entry("bad.http", "### x\nTRACE http://h/\n"),
        ];
        let folders = [
            EnvFolder {
                folder: "http".into(),
                environments: Ok(envs()),
            },
            EnvFolder {
                folder: "broken".into(),
                environments: Err("bad".into()),
            },
        ];
        let value: Value = serde_json::from_str(&json(&files, &folders)).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["files"][0]["file"], "api.http");
        assert_eq!(
            value["files"][0]["requests"][1],
            json!({
                "name": "me",
                "method": "GET",
                "url": "https://{{host}}/me?id={{$random.uuid}}",
                "reads": ["login"],
                "needs": ["host"],
                "directive_notes": [],
            })
        );
        assert_eq!(value["files"][1]["requests"][0]["name"], "request 1");
        assert!(value["files"][1]["requests"][0]["error"].is_string());
        assert_eq!(
            value["environments"][0]["environments"][0]["variables"][2],
            json!({"name": "password", "private": true})
        );
        assert_eq!(
            value["environments"][1],
            json!({"folder": "broken", "error": "bad"})
        );
    }

    #[test]
    fn a_list_an_environment_must_set_is_needed_by_its_name() {
        let text = "### a\n< {% request.variables.set('mine', []) %}\n\
            GET http://h/{{$.mine..id}}/{{mine[0].id}}/{{mine.x}}/{{$.ids}}/{{names[1]}}/{{boss.n}}/{{$..x}}/{{$uuid}}\n";
        let listed = file_entry("a.http", text);
        let Entry::Request { needs, .. } = &listed.requests[0] else {
            panic!("{listed:?}");
        };
        assert_eq!(needs, &["boss.n", "ids", "names"]);
    }

    #[test]
    fn an_environments_lists_are_listed_with_its_variables() {
        let shared = r#"{"dev": {"host": "h", "ids": [1], "both": "x"}}"#;
        let private = r#"{"dev": {"users": [{}], "both": [2]}}"#;
        let files = crate::env_file::parse(Some(shared), Some(private)).unwrap();
        assert_eq!(
            env_entry(&files.environments()[0]).variables,
            [
                ("host", false),
                ("both", true),
                ("ids", false),
                ("users", true)
            ]
            .map(|(name, private)| (name.to_string(), private))
        );
    }

    proptest! {
        #[test]
        fn a_needed_name_is_never_a_request_a_built_in_or_a_global(
            names in prop::collection::vec("[a-z]{1,5}", 1..6),
            reads in prop::collection::vec("[a-z]{1,5}", 0..3),
            globals in prop::collection::vec("[a-z]{1,5}", 0..3),
        ) {
            let mut text = String::from("### src\nGET http://h/\n\n> {%\n");
            for g in &globals {
                text.push_str(&format!("client.global.set(\"{g}\", 1);\n"));
            }
            text.push_str("%}\n\n### it\nGET http://h/");
            for n in &names {
                text.push_str(&format!("{{{{{n}}}}}/"));
            }
            for r in &reads {
                text.push_str(&format!("{{{{{r}.response.body.$.x}}}}/"));
            }
            text.push_str("{{$uuid}}\n");
            let listed = file_entry("p.http", &text);
            let Entry::Request { reads: got_reads, needs, .. } = &listed.requests[1] else {
                panic!("{:?}", listed.requests[1]);
            };
            let expected: BTreeSet<&String> = names.iter().filter(|n| !globals.contains(n)).collect();
            prop_assert_eq!(needs.iter().collect::<BTreeSet<_>>(), expected);
            prop_assert!(needs.windows(2).all(|w| w[0] < w[1]));
            let unique_reads: Vec<&String> = reads.iter().fold(vec![], |mut seen, r| {
                if !seen.contains(&r) { seen.push(r); }
                seen
            });
            prop_assert_eq!(got_reads.iter().collect::<Vec<_>>(), unique_reads);
        }
    }
}
