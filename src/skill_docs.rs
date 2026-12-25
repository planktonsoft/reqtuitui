//! Keeps the agent skill in `plugin/skills/reqtuitui` true to the app: every `.http` example
//! reads without an error, every env file example parses, every `reqtuitui` command it shows
//! runs against a fake server and passes, and the JSON it documents has the fields the
//! commands print. A change to the app that the skill no longer describes fails here.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::app::UiMessage;
use crate::cookies::CookieJar;
use crate::engine::Tap;
use crate::export_cli::Tokens;
use crate::models::{ApiRequest, ApiResponse, Environment};
use crate::shell::Execution;
use crate::{env_file, export, export_cli, list, list_cli, load, load_cli, mcp, run, run_cli};
use crate::{remote, remote_serve, remote_socket, send, send_cli};

const SKILL: &str = include_str!("../plugin/skills/reqtuitui/SKILL.md");
const FORMAT: &str = include_str!("../plugin/skills/reqtuitui/http-format.md");
const OUTPUT: &str = include_str!("../plugin/skills/reqtuitui/output.md");

const DOCS: [(&str, &str); 3] = [
    ("SKILL.md", SKILL),
    ("http-format.md", FORMAT),
    ("output.md", OUTPUT),
];

// -----------------------------------------
// Reading the docs
// -----------------------------------------

/// A fenced code block: its language, the word after it (a file name or a label), and text.
#[derive(Debug, PartialEq)]
struct Block {
    lang: String,
    label: String,
    text: String,
}

/// The fenced code blocks of `doc`, indented ones (in a list item) too.
fn blocks(doc: &str) -> Vec<Block> {
    let mut found = vec![];
    let mut lines = doc.lines();
    while let Some(line) = lines.next() {
        let Some(info) = line.trim_start().strip_prefix("```") else {
            continue;
        };
        let indent = line.len() - line.trim_start().len();
        let mut words = info.split_whitespace();
        let (lang, label) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let text: Vec<&str> = lines
            .by_ref()
            .take_while(|l| l.trim_start() != "```")
            .map(|l| l.get(indent..).unwrap_or(l.trim_start()))
            .collect();
        found.push(Block {
            lang: lang.into(),
            label: label.into(),
            text: text.join("\n") + "\n",
        });
    }
    found
}

/// The `reqtuitui` commands of `doc`: lines of `sh` blocks, and inline code, that start with
/// `reqtuitui `, as their words after it. A mention (only command words, such as
/// `reqtuitui export oha`) and a sketch (with `…`) are not commands.
fn commands(doc: &str) -> Vec<Vec<String>> {
    let in_blocks = blocks(doc)
        .into_iter()
        .filter(|b| b.lang == "sh")
        .flat_map(|b| b.text.lines().map(str::to_string).collect::<Vec<_>>());
    let inline = doc
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect::<Vec<_>>();
    in_blocks
        .chain(inline)
        .filter_map(|line| {
            let line = line
                .split(" #")
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            let words: Vec<String> = line
                .strip_prefix("reqtuitui ")?
                .split_whitespace()
                .map(String::from)
                .collect();
            let mention = words
                .iter()
                .all(|w| w.chars().all(|c| c.is_ascii_lowercase()));
            (!line.contains('…') && !mention).then_some(words)
        })
        .collect()
}

/// The JSON of the block labelled `label` in `doc`.
fn documented(doc: &str, label: &str) -> Value {
    let block = blocks(doc)
        .into_iter()
        .find(|b| b.label == label)
        .unwrap_or_else(|| panic!("no block labelled {label}"));
    serde_json::from_str(&block.text).unwrap_or_else(|e| panic!("{label}: {e}"))
}

/// The field names of `value`, nested: `a.b` for an object in `a`, `a[].b` for one in an
/// array, read from its first element.
fn shape(value: &Value) -> BTreeSet<String> {
    fn walk(value: &Value, at: &str, into: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    let path = if at.is_empty() {
                        key.clone()
                    } else {
                        format!("{at}.{key}")
                    };
                    into.insert(path.clone());
                    walk(inner, &path, into);
                }
            }
            Value::Array(items) => {
                if let Some(first) = items.first() {
                    walk(first, &format!("{at}[]"), into);
                }
            }
            _ => {}
        }
    }
    let mut into = BTreeSet::new();
    walk(value, "", &mut into);
    into
}

// -----------------------------------------
// Running the examples
// -----------------------------------------

/// A folder holding the files a doc's blocks name, deleted when dropped.
struct Project(PathBuf);

impl Project {
    /// The files `doc`'s labelled blocks hold, written under a new folder; a later block for
    /// the same file replaces an earlier one.
    fn of(doc: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("reqtuitui-skill-{}", uuid::Uuid::new_v4()));
        for block in blocks(doc).iter().filter(|b| b.label.contains('/')) {
            let path = dir.join(&block.label);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, &block.text).unwrap();
        }
        Self(dir)
    }

    /// `words` with every path rebased into the folder: a word under `http`.
    fn rebased(&self, words: &[String]) -> Vec<String> {
        words
            .iter()
            .map(|w| match w == "http" || w.starts_with("http/") {
                true => self.0.join(w).display().to_string(),
                false => w.clone(),
            })
            .collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A server that answers every request with 200 and a token.
fn fake()
-> impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Clone + Send + Sync + 'static
{
    |req: ApiRequest, _env, _jar, _tap| -> Execution {
        Box::pin(async move {
            Ok(ApiResponse {
                stream: None,
                messages: None,
                status_code: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: r#"{"token":"t-1","id":7}"#.into(),
                duration_ms: 3,
                url: req.url.clone(),
                raw: None,
            })
        })
    }
}

/// Fills no tokens: the examples' auth is in plain variables.
fn no_tokens(req: ApiRequest, _env: Option<Environment>) -> Tokens {
    Box::pin(async move { Ok(req) })
}

/// Where a command prints: its results, and what it reports on stderr.
type Printed = (Vec<u8>, Vec<u8>);

/// `e` with its causes, as the commands report it.
fn shown(e: Box<dyn std::error::Error>) -> String {
    crate::errors::chain(e.as_ref())
}

/// What running the command `words` (after `reqtuitui`) in `project` against the fake
/// server came to: its exit status and what it printed.
async fn ran(project: &Project, words: &[String]) -> (Result<u8, String>, String) {
    let args = project.rebased(&with_paths(words));
    let mut printed: Printed = (vec![], vec![]);
    let code = match words[0].as_str() {
        "list" => listed(&args, &mut printed),
        "remote" => remoted(project, &args, &mut printed).await,
        sender => sending(sender, &args, &mut printed).await,
    };
    let (out, err) = printed;
    (
        code,
        String::from_utf8(out).unwrap() + &String::from_utf8(err).unwrap(),
    )
}

/// Runs the command `name` that sends to the fake server, with `args`.
async fn sending(name: &str, args: &[String], printed: &mut Printed) -> Result<u8, String> {
    match name {
        "send" => sent(args, printed).await,
        "run" => run_all(args, printed).await,
        "load" => loaded(args, printed).await,
        "export" => exported(args, printed).await,
        other => Err(format!("no command {other}")),
    }
}

/// The words after the command in `words`, with the folder `list` reads by default named,
/// so it is read in the project too.
fn with_paths(words: &[String]) -> Vec<String> {
    let mut args = words[1..].to_vec();
    if words[0] == "list" && args.iter().all(|a| a.starts_with('-')) {
        args.push(list::DEFAULT_PATH.into());
    }
    args
}

/// Runs `send` with `args`, sending to the fake server.
async fn sent(args: &[String], (out, _): &mut Printed) -> Result<u8, String> {
    let send::Command::Send(o) = send::parse_args(args)? else {
        return Err("send: help".into());
    };
    send_cli::start(&o, &fake(), out).await.map_err(shown)
}

/// Runs `run` with `args`, sending to the fake server.
async fn run_all(args: &[String], (out, _): &mut Printed) -> Result<u8, String> {
    let run::Command::Run(o) = run::parse_args(args)? else {
        return Err("run: help".into());
    };
    run_cli::run_with(&o, &fake(), out).await.map_err(shown)
}

/// Runs `load` with `args`, sending to the fake server.
async fn loaded(args: &[String], (out, err): &mut Printed) -> Result<u8, String> {
    let load::Command::Load(o) = load::parse_args(args)? else {
        return Err("load: help".into());
    };
    load_cli::start(&o, &fake(), out, err).await.map_err(shown)
}

/// Runs `export` with `args`, filling in from the fake server.
async fn exported(args: &[String], (out, err): &mut Printed) -> Result<u8, String> {
    let export::Command::Oha(o) = export::parse_args(args)? else {
        return Err("export: help".into());
    };
    export_cli::start(&o, &fake(), &no_tokens, out, err)
        .await
        .map_err(shown)
}

/// Runs `list` with `args`.
fn listed(args: &[String], (out, _): &mut Printed) -> Result<u8, String> {
    let list::Command::List(o) = list::parse_args(args)? else {
        return Err("list: help".into());
    };
    list_cli::print(&o, out).map_err(shown)
}

/// Runs `remote` with `args` against a window open on `project`, which sends to the fake
/// server and shows whatever it is asked to.
async fn remoted(project: &Project, args: &[String], (out, _): &mut Printed) -> Result<u8, String> {
    let remote::Command::Ask(ask) = remote::parse_args(args)? else {
        return Err("remote: help".into());
    };
    let answer = window_answer(project, &ask).await?;
    out.extend(answer.output.as_bytes());
    answer.error.map_or(Ok(answer.exit), Err)
}

/// The answer of a window open on `project` to `ask`.
async fn window_answer(project: &Project, ask: &remote::Ask) -> Result<remote::Answer, String> {
    let root = project.0.join("http").canonicalize();
    let root = root.map_err(|e| format!("find the project's http folder: {e}"))?;
    let window = remote_serve::Window {
        ui: showing_all(),
        root,
        execute: fake(),
    };
    let (mut agent, to_window) = tokio::io::duplex(1 << 20);
    remote_socket::write_line(&mut agent, &remote::ask_line(ask))
        .await
        .map_err(|e| format!("ask the window: {e}"))?;
    // The agent has said all it will: closing its side lets a window that heard nothing
    // answer at once rather than wait forever.
    tokio::io::AsyncWriteExt::shutdown(&mut agent)
        .await
        .map_err(|e| format!("finish asking the window: {e}"))?;
    window.serve(to_window).await;
    let line = remote_socket::read_line(agent).await;
    let line = line.map_err(|e| format!("read the window's answer: {e}"))?;
    remote::read_answer(&line.unwrap_or_default())
}

/// What a window tells its screen, which shows every request it is asked to.
fn showing_all() -> tokio::sync::mpsc::Sender<UiMessage> {
    let (ui, mut told) = tokio::sync::mpsc::channel(100);
    tokio::spawn(async move {
        while let Some(message) = told.recv().await {
            if let UiMessage::Agent(remote::Event::Show(_, _, reply)) = message {
                reply.answer(Ok(()));
            }
        }
    });
    ui
}

/// `text` with the project's folder taken out of the paths it prints, as the docs show them.
fn as_written(project: &Project, text: &str) -> String {
    text.replace(&format!("{}/", project.0.display()), "")
}

/// The JSON `words` prints in `project`, one value per line.
async fn printed_json(project: &Project, words: &[&str]) -> Vec<Value> {
    let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    let (code, printed) = ran(project, &words).await;
    assert_eq!(code, Ok(0), "{words:?}: {printed}");
    as_written(project, &printed)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}")))
        .collect()
}

// -----------------------------------------
// The checks
// -----------------------------------------

#[test]
fn every_http_example_reads_without_an_error() {
    let mut checked = 0;
    for (doc, text) in DOCS {
        for block in blocks(text).iter().filter(|b| b.lang == "http") {
            let requests = run::requests(&block.label, &block.text);
            assert!(!requests.is_empty(), "{doc} {}: no requests", block.label);
            for (name, request) in requests {
                assert!(request.is_ok(), "{doc} {} {name}: {request:?}", block.label);
            }
            checked += 1;
        }
    }
    assert!(checked >= 5, "only {checked} http examples");
}

#[test]
fn every_env_file_example_parses() {
    let mut checked = 0;
    for (doc, text) in DOCS {
        for block in blocks(text)
            .iter()
            .filter(|b| b.label.ends_with(".env.json"))
        {
            let private = block.label.ends_with(".private.env.json");
            let (shared, own) = match private {
                true => (None, Some(block.text.as_str())),
                false => (Some(block.text.as_str()), None),
            };
            let parsed = env_file::parse(shared, own).map(|f| f.environments());
            assert!(
                matches!(&parsed, Ok(envs) if !envs.is_empty()),
                "{doc} {}: {parsed:?}",
                block.label
            );
            checked += 1;
        }
    }
    assert!(checked >= 6, "only {checked} env file examples");
}

#[test]
fn every_example_project_lists_without_an_error_and_has_what_it_needs() {
    for (doc, text) in [("SKILL.md", SKILL), ("http-format.md", FORMAT)] {
        let project = Project::of(text);
        let files: Vec<PathBuf> = vec![project.0.join("http")];
        let mut out = vec![];
        let code = list_cli::print(
            &list::Options {
                paths: files,
                json: true,
            },
            &mut out,
        );
        let listed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            code.map_err(|e| format!("list {doc}: {e}")),
            Ok(0),
            "{doc}: {listed}"
        );
        let set: BTreeSet<&str> = listed["environments"][0]["environments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|env| env["name"] == "dev")
            .flat_map(|env| env["variables"].as_array().unwrap())
            .map(|v| v["name"].as_str().unwrap())
            .collect();
        for request in listed["files"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|f| f["requests"].as_array().unwrap())
        {
            for need in request["needs"].as_array().unwrap() {
                assert!(
                    set.contains(need.as_str().unwrap()),
                    "{doc}: dev does not set {need} for {request}"
                );
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn every_command_in_the_skill_runs_and_passes_against_a_fake_server() {
    let project = Project::of(SKILL);
    let all: Vec<Vec<String>> = DOCS.iter().flat_map(|(_, text)| commands(text)).collect();
    let names: BTreeSet<&str> = all.iter().map(|w| w[0].as_str()).collect();
    assert_eq!(
        names,
        BTreeSet::from(["export", "list", "load", "remote", "run", "send"]),
        "every command is shown at least once"
    );
    for words in &all {
        let (code, printed) = ran(&project, words).await;
        assert_eq!(code, Ok(0), "reqtuitui {}: {printed}", words.join(" "));
    }
}

#[tokio::test(start_paused = true)]
async fn the_documented_json_has_the_fields_the_commands_print() {
    let project = Project::of(SKILL);
    let sent = printed_json(
        &project,
        &["send", "http/api.http#me", "--env", "dev", "--json"],
    )
    .await;
    assert_eq!(sent.len(), 2, "login, then me");
    assert_eq!(shape(&sent[1]), shape(&documented(OUTPUT, "send-json")));

    let listed = printed_json(&project, &["list", "--json"]).await;
    assert_eq!(shape(&listed[0]), shape(&documented(OUTPUT, "list-json")));

    let args = [
        "load",
        "http/api.http#me",
        "--env",
        "dev",
        "--rate",
        "20/s",
        "--duration",
        "1s",
    ];
    let loaded = printed_json(
        &project,
        &[&args[..], &["--p95", "300ms", "--json"]].concat(),
    )
    .await;
    assert_eq!(shape(&loaded[0]), shape(&documented(OUTPUT, "load-json")));
}

#[test]
fn the_mcp_tools_are_the_ones_documented() {
    for tool in mcp::tools() {
        assert!(
            OUTPUT.contains(&format!("| `{}` |", tool.name)),
            "{} is not documented",
            tool.name
        );
    }
    let rows = OUTPUT
        .lines()
        .filter(|l| l.starts_with("| `") && l.contains("_"))
        .count();
    assert_eq!(
        rows,
        mcp::tools().len(),
        "a documented tool that doesn't exist"
    );
}

#[test]
fn the_plugin_and_marketplace_name_the_skill() {
    let read = |path: &str| -> Value {
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    let marketplace = read(".claude-plugin/marketplace.json");
    let plugin = read("plugin/.claude-plugin/plugin.json");
    assert_eq!(marketplace["plugins"][0]["source"], "./plugin");
    assert_eq!(marketplace["plugins"][0]["name"], plugin["name"]);
    let front = SKILL.split("---").nth(1).unwrap();
    assert!(front.contains("\nname: reqtuitui\n"), "{front}");
    assert!(front.contains("\ndescription: "), "{front}");
}

#[test]
fn reading_the_docs_finds_blocks_commands_and_shapes() {
    let doc = "a\n\n   ```http http/a.http\n   ### x\n   GET http://h/\n   ```\n\n`reqtuitui list --json` and `reqtuitui export oha` and `reqtuitui send …`\n\n```sh\nreqtuitui run http --env dev   # all of it\nls\n```\n";
    assert_eq!(
        blocks(doc),
        [
            Block {
                lang: "http".into(),
                label: "http/a.http".into(),
                text: "### x\nGET http://h/\n".into()
            },
            Block {
                lang: "sh".into(),
                label: "".into(),
                text: "reqtuitui run http --env dev   # all of it\nls\n".into()
            },
        ]
    );
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        commands(doc),
        [
            words(&["run", "http", "--env", "dev"]),
            words(&["list", "--json"])
        ]
    );
    let value = serde_json::json!({"a": 1, "b": [{"c": 2}], "d": {"e": []}});
    assert_eq!(
        shape(&value),
        BTreeSet::from(["a", "b", "b[].c", "d", "d.e"].map(String::from))
    );
}
