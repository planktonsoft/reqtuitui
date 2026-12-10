//! The pure core of driving an open window from another process: `reqtuitui remote`, and
//! `reqtuitui mcp` while a window is open.
//!
//! The rule: a window listens for the project it was started in, and only its own user can
//! reach it. An agent asks it to show a saved request (in the sidebar, the request panes or
//! the response pane) or to send one as `reqtuitui send` does; the window shows each ask as
//! it comes, and each request sent and its response as if it had been sent from the
//! window, and answers with what `send` would print and its exit status. The agent never
//! changes a request: it edits the `.http` file instead.
//!
//! Each connection carries one ask and one answer, each a JSON object on one line, with a
//! `version`; a later version only adds fields.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::history;
use crate::models::{ApiResponse, CollectionItem};
use crate::send::{self, Options};

/// The version of the asks and answers. A new version only adds fields.
pub const VERSION: u32 = 1;

/// Exit status when nothing was done: bad arguments, no window, no such request. As for
/// `send`, 1 means it sent and something failed.
pub const CANNOT: u8 = 2;

// -----------------------------------------
// Command line
// -----------------------------------------

pub const USAGE: &str = "\
usage: reqtuitui remote <command> [options] <file>#<request name>

Drives the reqtuitui window open in this directory: the window shows what is asked, and
each request sent and its response.

commands:
  select <file>#<name>             select the request in the window's sidebar
  show [--response] <file>#<name>  show the request, or its latest response
  send [options] <file>[#<name>]   send as `reqtuitui send` does, in the window; takes
                                   send's options and exits as send does

Exits 2 if no window is open in this directory or nothing could be done.

options:
  -h, --help                       show this help";

/// What `reqtuitui remote` was asked to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Ask(Ask),
}

/// The command `args`, the words after `remote`, ask for, or why they can't be read.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("no command given".into());
    };
    match command.as_str() {
        "-h" | "--help" => Ok(Command::Help),
        "select" => shown(rest, Pane::Sidebar),
        "show" => show(rest),
        "send" => sent(rest),
        other => Err(format!("unknown command {other:?}")),
    }
}

/// The ask of `show`'s `args`: the request, or with `--response` first its response.
fn show(args: &[String]) -> Result<Command, String> {
    match args {
        [flag, rest @ ..] if flag == "--response" => shown(rest, Pane::Response),
        _ => shown(args, Pane::Request),
    }
}

/// The ask of `send`'s `args`, which are `reqtuitui send`'s.
fn sent(args: &[String]) -> Result<Command, String> {
    Ok(match send::parse_args(args)? {
        send::Command::Help => Command::Help,
        send::Command::Send(options) => Command::Ask(Ask::Send(options)),
    })
}

/// The ask to show the one request `args` names in `pane`.
fn shown(args: &[String], pane: Pane) -> Result<Command, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return Ok(Command::Help);
    }
    if let Some(option) = args.iter().find(|arg| arg.starts_with('-')) {
        return Err(format!("unknown option {option}"));
    }
    let send::Command::Send(options) = send::parse_args(args)? else {
        unreachable!("no help asked for here")
    };
    let name = options.name.ok_or("no request name: give <file>#<name>")?;
    Ok(Command::Ask(Ask::Show {
        file: options.file,
        name,
        pane,
    }))
}

// -----------------------------------------
// Asks and answers
// -----------------------------------------

/// What an agent asks a window to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// Move to the request named `name` in `file` and show it in `pane`.
    Show {
        file: PathBuf,
        name: String,
        pane: Pane,
    },
    /// Send as `reqtuitui send` does with these options.
    Send(Options),
}

/// Where the window shows a request.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pane {
    Sidebar,
    Request,
    Response,
}

/// An ask as it goes over the connection: with the version it is written in.
#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    #[serde(flatten)]
    ask: Ask,
}

/// The window's answer: what `send` would print and its exit status, or why nothing could
/// be done.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub version: u32,
    pub exit: u8,
    #[serde(default)]
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Answer {
    /// Done, with `output` and exit status `exit`.
    pub fn done(exit: u8, output: String) -> Self {
        Self {
            version: VERSION,
            exit,
            output,
            error: None,
        }
    }

    /// Nothing done, because of `error`.
    pub fn failed(error: String) -> Self {
        Self {
            version: VERSION,
            exit: CANNOT,
            output: String::new(),
            error: Some(error),
        }
    }
}

/// `ask` as the one line that carries it.
pub fn ask_line(ask: &Ask) -> String {
    let envelope = Envelope {
        version: VERSION,
        ask: ask.clone(),
    };
    serde_json::to_string(&envelope).expect("an ask is plain data")
}

/// The ask on `line`, or why it can't be read: not JSON, or a version this window does
/// not speak.
pub fn read_ask(line: &str) -> Result<Ask, String> {
    let envelope: Envelope =
        serde_json::from_str(line).map_err(|e| format!("read the ask {line:?}: {e}"))?;
    match envelope.version {
        VERSION => Ok(envelope.ask),
        other => Err(format!(
            "asked in version {other}; this window speaks version {VERSION}"
        )),
    }
}

/// `answer` as the one line that carries it.
pub fn answer_line(answer: &Answer) -> String {
    serde_json::to_string(answer).expect("an answer is plain data")
}

/// The answer on `line`, or why it can't be read.
pub fn read_answer(line: &str) -> Result<Answer, String> {
    serde_json::from_str(line).map_err(|e| format!("read the window's answer {line:?}: {e}"))
}

// -----------------------------------------
// Where a window listens
// -----------------------------------------

/// The name a window listens under for the project at `project`, a canonical path: a hash
/// of it, so it is short enough for a socket path and the same for every reqtuitui version.
pub fn listen_name(project: &Path) -> String {
    format!("{:016x}", history::path_hash(&project.to_string_lossy()))
}

// -----------------------------------------
// Which of the window's requests
// -----------------------------------------

/// One request of a file the window shows: the file as a path under the window's folder of
/// `.http` files, its index in the file, and its name.
#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    pub file: String,
    pub index: usize,
    pub name: String,
}

impl Located {
    /// The request's id in the window's tree.
    pub fn id(&self) -> String {
        format!("{}#{}", self.file, self.index)
    }
}

/// `file` as the window names it: its path under `root`, parts joined by `/`; `None` when
/// it is not under `root`. Both are canonical, so neither holds `.` or `..`.
pub fn within(root: &Path, file: &Path) -> Option<String> {
    let parts: Option<Vec<String>> = file
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts
        .filter(|parts| !parts.is_empty())
        .map(|parts| parts.join("/"))
}

/// The index in its file of the request `send` gave the id `id`, which ends in `#<index>`.
pub fn index_in_file(id: &str) -> Option<usize> {
    id.rsplit_once('#')?.1.parse().ok()
}

// -----------------------------------------
// What the window shows
// -----------------------------------------

/// What happened with an agent, for the window to show.
#[derive(Debug)]
pub enum Event {
    /// Something for the status bar alone.
    Note(Note),
    /// Show the request at `Located` in `Pane`; the reply says whether the window could.
    Show(Located, Pane, Reply),
    /// The window started sending a request for an agent.
    Started(Located),
    /// A request sent for an agent finished.
    Completed(Located, Result<ApiResponse, String>),
}

/// What happened with an agent that the status bar alone shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// An agent connected.
    Connected,
    /// An agent's connection closed.
    Disconnected,
    /// An agent asked for what `String` describes.
    Asked(String),
    /// The window answered the ask `String` describes with exit status `u8`.
    Answered(String, u8),
    /// The window can't listen for agents, for this reason.
    Unavailable(String),
}

/// Takes `note` into `agents`; returns what the status line says of it, if anything.
pub fn note(agents: &mut Agents, note: Note) -> Option<String> {
    match note {
        Note::Connected => agents.connected += 1,
        Note::Disconnected => agents.connected = agents.connected.saturating_sub(1),
        Note::Asked(ask) => agents.last = Some(ask),
        Note::Answered(ask, exit) => agents.last = Some(format!("{ask} → {}", outcome(exit))),
        Note::Unavailable(why) => return Some(format!("🤖 agents can't reach this window: {why}")),
    }
    None
}

/// What the window shows of its agents: how many are connected and the last thing asked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Agents {
    pub connected: usize,
    pub last: Option<String>,
}

/// The status bar's note of the agents: whether one is connected and the last thing asked;
/// `None` before any agent has asked anything.
pub fn badge(agents: &Agents) -> Option<String> {
    let last = agents.last.as_deref()?;
    Some(match agents.connected {
        0 => format!("🤖 agent: {last}"),
        _ => format!("🤖 agent connected: {last}"),
    })
}

/// `ask` in a few words, files named as given: `send http/api.http#me (dev)`.
pub fn describe(ask: &Ask) -> String {
    match ask {
        Ask::Show { file, name, pane } => {
            let verb = match pane {
                Pane::Sidebar => "select",
                Pane::Request => "show",
                Pane::Response => "show the response of",
            };
            format!("{verb} {}#{name}", file.display())
        }
        Ask::Send(options) => {
            let name = options
                .name
                .as_ref()
                .map_or(String::new(), |n| format!("#{n}"));
            let env = options
                .env
                .as_ref()
                .map_or(String::new(), |e| format!(" ({e})"));
            format!("send {}{name}{env}", options.file.display())
        }
    }
}

/// What exit status `exit` means, as the status bar says it.
pub fn outcome(exit: u8) -> &'static str {
    match exit {
        0 => "done",
        1 => "a request or test failed",
        _ => "not done",
    }
}

/// The ids of the folders that hold the request `id` in `items`, outermost first; `None`
/// when no request has that id.
pub fn folders_to(items: &[CollectionItem], id: &str) -> Option<Vec<String>> {
    items.iter().find_map(|item| match item {
        CollectionItem::Request(request) => (request.id == id).then(Vec::new),
        CollectionItem::Folder(folder) => folders_to(&folder.items, id).map(|mut inner| {
            inner.insert(0, folder.id.clone());
            inner
        }),
    })
}

/// Where the window's answer to an [`Event::Show`] goes.
#[derive(Debug, Default)]
pub struct Reply(Option<oneshot::Sender<Result<(), String>>>);

impl Reply {
    /// A reply whose answer `receiver` gets.
    pub fn channel() -> (Self, oneshot::Receiver<Result<(), String>>) {
        let (sender, receiver) = oneshot::channel();
        (Self(Some(sender)), receiver)
    }

    /// Gives `answer` to whoever waits for it. One who stopped waiting has gone, and needs
    /// nothing more.
    pub fn answer(self, answer: Result<(), String>) {
        if let Some(sender) = self.0 {
            sender.send(answer).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn show(file: &str, name: &str, pane: Pane) -> Command {
        Command::Ask(Ask::Show {
            file: file.into(),
            name: name.into(),
            pane,
        })
    }

    #[test]
    fn select_and_show_name_one_request_and_a_pane() {
        let parse = |args: &[&str]| parse_args(&words(args));
        assert_eq!(
            parse(&["select", "http/a.http#me"]),
            Ok(show("http/a.http", "me", Pane::Sidebar))
        );
        assert_eq!(
            parse(&["show", "http/a.http#me"]),
            Ok(show("http/a.http", "me", Pane::Request))
        );
        assert_eq!(
            parse(&["show", "--response", "http/a.http#me"]),
            Ok(show("http/a.http", "me", Pane::Response))
        );
        assert_eq!(parse(&["show", "--help"]), Ok(Command::Help));
        assert_eq!(parse(&["select", "a#b", "-h"]), Ok(Command::Help));
        assert_eq!(parse(&["--help"]), Ok(Command::Help));
        assert_eq!(parse(&["-h"]), Ok(Command::Help));
    }

    #[test]
    fn send_takes_sends_own_options() {
        let parse = |args: &[&str]| parse_args(&words(args));
        let Ok(Command::Ask(Ask::Send(options))) =
            parse(&["send", "--env", "dev", "--json", "http/a.http#me"])
        else {
            panic!("not a send");
        };
        assert_eq!(options.file, PathBuf::from("http/a.http"));
        assert_eq!(options.name.as_deref(), Some("me"));
        assert_eq!(options.env.as_deref(), Some("dev"));
        assert!(options.json);
        assert_eq!(parse(&["send", "--help"]), Ok(Command::Help));
        assert_eq!(
            parse(&["send", "--jsn", "a.http"]),
            Err("unknown option --jsn".into())
        );
    }

    #[test]
    fn what_cannot_be_read_says_why() {
        let parse = |args: &[&str]| parse_args(&words(args));
        assert_eq!(parse(&[]), Err("no command given".into()));
        assert_eq!(parse(&["drive"]), Err("unknown command \"drive\"".into()));
        assert_eq!(
            parse(&["show", "a.http"]),
            Err("no request name: give <file>#<name>".into())
        );
        assert_eq!(
            parse(&["show", "--env", "dev", "a.http#me"]),
            Err("unknown option --env".into())
        );
        assert_eq!(
            parse(&["select", "--response", "a.http#me"]),
            Err("unknown option --response".into())
        );
        assert_eq!(parse(&["select"]), Err("no .http file given".into()));
        assert_eq!(
            parse(&["select", "a#me", "b#me"]),
            Err("only one file can be sent; \"b#me\" is a second".into())
        );
    }

    #[test]
    fn an_ask_is_one_versioned_json_line() {
        let ask = Ask::Show {
            file: "http/a.http".into(),
            name: "me".into(),
            pane: Pane::Response,
        };
        let line = ask_line(&ask);
        assert_eq!(
            line,
            r#"{"version":1,"ask":"show","file":"http/a.http","name":"me","pane":"response"}"#
        );
        assert_eq!(read_ask(&line), Ok(ask));
        let send = Ask::Send(Options {
            file: "a.http".into(),
            name: Some("me".into()),
            env: Some("dev".into()),
            json: true,
            ..Options::default()
        });
        assert_eq!(
            ask_line(&send),
            r#"{"version":1,"ask":"send","file":"a.http","name":"me","env":"dev","env_file":null,"private_env_file":null,"json":true}"#
        );
        assert_eq!(read_ask(&ask_line(&send)), Ok(send));
    }

    #[test]
    fn an_ask_in_another_version_or_not_json_is_refused() {
        assert_eq!(
            read_ask(r#"{"version":2,"ask":"show","file":"a","name":"b","pane":"request"}"#),
            Err("asked in version 2; this window speaks version 1".into())
        );
        let err = read_ask("hello").unwrap_err();
        assert!(err.starts_with("read the ask \"hello\": "), "{err}");
        let err = read_ask(r#"{"version":1,"ask":"edit"}"#).unwrap_err();
        assert!(err.contains("unknown variant `edit`"), "{err}");
    }

    #[test]
    fn an_answer_is_one_json_line_with_an_error_only_when_failed() {
        let done = Answer::done(1, "{\"a\":1}\n".into());
        assert_eq!(
            answer_line(&done),
            r#"{"version":1,"exit":1,"output":"{\"a\":1}\n"}"#
        );
        assert_eq!(read_answer(&answer_line(&done)), Ok(done));
        let failed = Answer::failed("no request named \"x\"".into());
        assert_eq!(failed.exit, CANNOT);
        assert_eq!(
            answer_line(&failed),
            r#"{"version":1,"exit":2,"output":"","error":"no request named \"x\""}"#
        );
        assert_eq!(read_answer(&answer_line(&failed)), Ok(failed));
        let err = read_answer("").unwrap_err();
        assert!(err.starts_with("read the window's answer \"\": "), "{err}");
    }

    #[test]
    fn a_project_listens_under_a_short_name_of_its_whole_path() {
        let name = listen_name(Path::new("/home/me/api"));
        assert_eq!(name.len(), 16);
        assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(name, listen_name(Path::new("/home/me/api")));
        assert_ne!(name, listen_name(Path::new("/home/you/api")));
        // The same hash names the project's history, so both stay stable across versions.
        assert!(history::project_dir_name("/home/me/api").ends_with(&name));
    }

    #[test]
    fn a_file_is_named_by_its_path_under_the_root() {
        let root = Path::new("/p/http");
        assert_eq!(
            within(root, Path::new("/p/http/a.http")),
            Some("a.http".into())
        );
        assert_eq!(
            within(root, Path::new("/p/http/users/a.http")),
            Some("users/a.http".into())
        );
        assert_eq!(within(root, Path::new("/p/other/a.http")), None);
        assert_eq!(within(root, Path::new("/p/http")), None);
        assert_eq!(within(root, Path::new("/p/httpx/a.http")), None);
    }

    #[test]
    fn a_sent_id_ends_in_its_index() {
        assert_eq!(index_in_file("/p/http/a.http#3"), Some(3));
        assert_eq!(index_in_file("/p/we#ird.http#0"), Some(0));
        assert_eq!(index_in_file("/p/a.http"), None);
        assert_eq!(index_in_file("/p/a.http#x"), None);
        let at = Located {
            file: "users/a.http".into(),
            index: 2,
            name: "me".into(),
        };
        assert_eq!(at.id(), "users/a.http#2");
    }

    #[test]
    fn the_badge_says_whether_an_agent_is_connected_and_what_it_asked() {
        assert_eq!(badge(&Agents::default()), None);
        let mut agents = Agents {
            connected: 1,
            last: Some("send a.http#me".into()),
        };
        assert_eq!(
            badge(&agents).as_deref(),
            Some("🤖 agent connected: send a.http#me")
        );
        agents.connected = 0;
        assert_eq!(badge(&agents).as_deref(), Some("🤖 agent: send a.http#me"));
    }

    #[test]
    fn an_ask_is_described_in_a_few_words() {
        let show = |pane| Ask::Show {
            file: "http/a.http".into(),
            name: "me".into(),
            pane,
        };
        assert_eq!(describe(&show(Pane::Sidebar)), "select http/a.http#me");
        assert_eq!(describe(&show(Pane::Request)), "show http/a.http#me");
        assert_eq!(
            describe(&show(Pane::Response)),
            "show the response of http/a.http#me"
        );
        let mut options = Options {
            file: "http/a.http".into(),
            ..Options::default()
        };
        assert_eq!(describe(&Ask::Send(options.clone())), "send http/a.http");
        options.name = Some("me".into());
        options.env = Some("dev".into());
        assert_eq!(describe(&Ask::Send(options)), "send http/a.http#me (dev)");
    }

    #[test]
    fn notes_keep_the_count_and_the_last_ask_and_only_trouble_is_said() {
        let mut agents = Agents::default();
        assert_eq!(note(&mut agents, Note::Connected), None);
        assert_eq!(note(&mut agents, Note::Connected), None);
        assert_eq!(
            note(&mut agents, Note::Asked("send a.http#me".into())),
            None
        );
        assert_eq!(agents.connected, 2);
        assert_eq!(agents.last.as_deref(), Some("send a.http#me"));
        note(&mut agents, Note::Answered("send a.http#me".into(), 1));
        for _ in 0..3 {
            note(&mut agents, Note::Disconnected);
        }
        assert_eq!(
            agents,
            Agents {
                connected: 0,
                last: Some("send a.http#me → a request or test failed".into()),
            }
        );
        assert_eq!(
            note(&mut agents, Note::Unavailable("address in use".into())).as_deref(),
            Some("🤖 agents can't reach this window: address in use")
        );
    }

    #[test]
    fn each_exit_status_has_its_outcome() {
        assert_eq!(outcome(0), "done");
        assert_eq!(outcome(1), "a request or test failed");
        assert_eq!(outcome(2), "not done");
    }

    #[tokio::test]
    async fn a_reply_reaches_whoever_waits_and_nobody_waiting_is_fine() {
        let (reply, answer) = Reply::channel();
        reply.answer(Err("gone".into()));
        assert_eq!(answer.await, Ok(Err("gone".into())));
        let (reply, answer) = Reply::channel();
        drop(answer);
        reply.answer(Ok(()));
        Reply::default().answer(Ok(()));
    }

    proptest! {
        /// Every ask the command line can make reads back the same from its line.
        #[test]
        fn every_ask_survives_its_line(
            file in "[a-z/]{1,12}\\.http",
            name in "[a-z]{1,8}",
            env in proptest::option::of("[a-z]{1,5}"),
            json in any::<bool>(),
            pane in prop_oneof![Just(Pane::Sidebar), Just(Pane::Request), Just(Pane::Response)],
        ) {
            let shown = Ask::Show { file: file.clone().into(), name: name.clone(), pane };
            prop_assert_eq!(read_ask(&ask_line(&shown)), Ok(shown));
            let sent = Ask::Send(Options { file: file.into(), name: Some(name), env, json, ..Options::default() });
            prop_assert_eq!(read_ask(&ask_line(&sent)), Ok(sent));
        }

        /// A file under the root is named by the parts below it, whatever they are.
        #[test]
        fn a_file_below_the_root_keeps_its_parts(parts in proptest::collection::vec("[a-z.]{0,3}[a-z]", 1..4)) {
            let root = Path::new("/r/http");
            let file = parts.iter().fold(root.to_path_buf(), |path, part| path.join(part));
            prop_assert_eq!(within(root, &file), Some(parts.join("/")));
        }
    }
}
