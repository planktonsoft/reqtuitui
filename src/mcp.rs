//! `reqtuitui mcp`: the requests of a project as tools a coding agent calls over the Model
//! Context Protocol, instead of parsing what `list` and `send` print.
//!
//! The rule: three tools. `list_requests` answers what `reqtuitui list --json` prints,
//! `list_environments` only its environments, and `send_request` sends a request of a
//! `.http` file after the requests it reads from and answers the objects `reqtuitui send
//! --json` prints. The two lists only read files. `send_request` reaches the network with
//! the project's secrets, so it is marked neither read-only nor closed-world: clients that
//! honour the hints ask the user before each call. Anything that stops a tool from answering
//! comes back as a tool error naming its cause.

use std::path::PathBuf;
use std::sync::Arc;

use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::list;
use crate::send;

pub const USAGE: &str = "\
usage: reqtuitui mcp

Runs a Model Context Protocol server on stdin and stdout for a coding agent, in the
project it is started in. Its tools: list_requests and list_environments (as `reqtuitui
list --json`), and send_request (as `reqtuitui send --json`), which sends through the
reqtuitui window open in the same directory, if any, so you watch it there. Add it to an
agent as the command `reqtuitui mcp`; it prints nothing but the protocol.

options:
  -h, --help  show this help";

/// What the server tells a client about itself when it connects.
pub const INSTRUCTIONS: &str = "\
The HTTP requests of this project, kept as .http files (in ./http by default). Call \
list_requests first: it names each request, the requests it reads a response from, and \
the variables it needs from an environment. Then send_request with a file, a request name \
and an environment that sets those variables. Values of environment variables are never \
shown.";

// -----------------------------------------
// Tools
// -----------------------------------------

/// What a tool does, as a client is told it.
struct Spec {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// Whether it only reads files; a tool that doesn't reaches the network.
    read_only: bool,
    arguments: fn() -> JsonObject,
}

const TOOLS: [Spec; 3] = [
    Spec {
        name: "list_requests",
        title: "List requests",
        description: "The requests of the .http files in `paths` (default: [\"http\"]): \
            per file, each request's name, method, URL as written, the requests it reads a \
            response from (`reads`), and the variables an environment must set (`needs`); \
            then the environments in the env files beside them. Values are never shown. \
            The same object `reqtuitui list --json` prints.",
        read_only: true,
        arguments: paths_schema,
    },
    Spec {
        name: "list_environments",
        title: "List environments",
        description: "The environments in the env files beside `paths` (default: \
            [\"http\"]): each one's name and its variables' names, `private` when they \
            come from the private env file. Values are never shown.",
        read_only: true,
        arguments: paths_schema,
    },
    Spec {
        name: "send_request",
        title: "Send a request",
        description: "Sends the request `name` of the .http file `file` (every request of \
            the file without a name), after the requests it reads a response from, with \
            the environment `env`. Answers one object per request sent, as `reqtuitui send \
            --json` prints them: status, headers, body, test results, or the error. It \
            reaches the network with the environment's secrets.",
        read_only: false,
        arguments: send_schema,
    },
];

/// The arguments of the two lists: the files and folders to read.
fn paths_schema() -> JsonObject {
    object(json!({
        "type": "object",
        "properties": {
            "paths": {
                "type": "array",
                "items": {"type": "string"},
                "description": ".http files and folders, relative to the project",
            },
        },
        "additionalProperties": false,
    }))
}

/// The arguments of `send_request`: the file, the request and the environment.
fn send_schema() -> JsonObject {
    object(json!({
        "type": "object",
        "properties": {
            "file": {"type": "string", "description": "the .http file, relative to the project"},
            "name": {"type": "string", "description": "the request's ### name"},
            "env": {"type": "string", "description": "the environment to fill {{variables}} from"},
        },
        "required": ["file"],
        "additionalProperties": false,
    }))
}

/// `value`, a JSON object literal, as a map.
fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        other => unreachable!("a schema is an object literal, not {other}"),
    }
}

/// The tools, as a client lists them.
pub fn tools() -> Vec<Tool> {
    TOOLS.iter().map(tool).collect()
}

/// `spec` as a client is told it, with the hints that say whether it reaches the network.
fn tool(spec: &Spec) -> Tool {
    // Sending is neither read-only nor closed-world: it reaches whatever host the file
    // names. Sending twice sends twice, but changes no file, so it is not destructive.
    let hints = ToolAnnotations::with_title(spec.title)
        .read_only(spec.read_only)
        .destructive(false)
        .idempotent(spec.read_only)
        .open_world(!spec.read_only);
    Tool::new(spec.name, spec.description, Arc::new((spec.arguments)())).annotate(hints)
}

// -----------------------------------------
// Calls
// -----------------------------------------

/// A tool call, its arguments read.
#[derive(Debug, PartialEq)]
pub enum Call {
    ListRequests(Vec<PathBuf>),
    ListEnvironments(Vec<PathBuf>),
    SendRequest(send::Options),
}

/// The arguments a list tool was called with.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathsArgs {
    #[serde(default)]
    paths: Vec<String>,
}

/// The arguments `send_request` was called with.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    file: String,
    name: Option<String>,
    env: Option<String>,
}

/// The call of the tool `name` with `arguments`, or why it can't be made.
pub fn call(name: &str, arguments: Option<JsonObject>) -> Result<Call, String> {
    let arguments = Value::Object(arguments.unwrap_or_default());
    let read = |e: serde_json::Error| format!("{name}: arguments: {e}");
    match name {
        "list_requests" => Ok(Call::ListRequests(paths(
            serde_json::from_value(arguments).map_err(read)?,
        ))),
        "list_environments" => Ok(Call::ListEnvironments(paths(
            serde_json::from_value(arguments).map_err(read)?,
        ))),
        "send_request" => {
            let args: SendArgs = serde_json::from_value(arguments).map_err(read)?;
            Ok(Call::SendRequest(send::Options {
                file: args.file.into(),
                name: args.name,
                env: args.env,
                json: true,
                ..send::Options::default()
            }))
        }
        _ => Err(format!("no tool named {name}")),
    }
}

/// The paths `args` name, or the folder the app keeps requests in.
fn paths(args: PathsArgs) -> Vec<PathBuf> {
    match args.paths.is_empty() {
        true => vec![list::DEFAULT_PATH.into()],
        false => args.paths.into_iter().map(PathBuf::from).collect(),
    }
}

// -----------------------------------------
// Answers
// -----------------------------------------

/// The environments part of `listed`, what `reqtuitui list --json` printed.
pub fn environments(listed: Value) -> Value {
    json!({
        "version": listed["version"],
        "environments": listed["environments"],
    })
}

/// The requests sent, from the JSON lines `reqtuitui send --json` printed.
pub fn sent(lines: &str) -> Result<Value, String> {
    let sent = lines
        .lines()
        .map(|line| {
            serde_json::from_str(line).map_err(|e| format!("read what was sent from {line:?}: {e}"))
        })
        .collect::<Result<Vec<Value>, String>>()?;
    Ok(json!({"sent": sent}))
}

/// The tool result for `answer`: the object as structured content and as text, for clients
/// that only read text; or the error, marked as one.
pub fn result(answer: Result<Value, String>) -> CallToolResult {
    match answer {
        Ok(value) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
            result.structured_content = Some(value);
            result
        }
        Err(error) => CallToolResult::error(vec![ContentBlock::text(error)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn args(value: Value) -> Option<JsonObject> {
        match value {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    #[test]
    fn only_sending_reaches_the_network_and_every_schema_is_an_object() {
        let tools = tools();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(
            names,
            ["list_requests", "list_environments", "send_request"]
        );
        for tool in &tools {
            let hints = tool.annotations.as_ref().unwrap();
            let sends = tool.name == "send_request";
            assert_eq!(hints.read_only_hint, Some(!sends), "{}", tool.name);
            assert_eq!(hints.open_world_hint, Some(sends), "{}", tool.name);
            assert_eq!(hints.idempotent_hint, Some(!sends), "{}", tool.name);
            assert_eq!(hints.destructive_hint, Some(false), "{}", tool.name);
            assert!(hints.title.is_some());
            assert_eq!(tool.input_schema["type"], "object");
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert!(!tool.description.as_ref().unwrap().is_empty());
        }
        assert_eq!(tools[2].input_schema["required"], json!(["file"]));
    }

    #[test]
    fn lists_default_to_the_apps_folder() {
        assert_eq!(
            call("list_requests", None),
            Ok(Call::ListRequests(vec!["http".into()]))
        );
        assert_eq!(
            call("list_environments", args(json!({"paths": []}))),
            Ok(Call::ListEnvironments(vec!["http".into()]))
        );
        assert_eq!(
            call("list_requests", args(json!({"paths": ["a.http", "api"]}))),
            Ok(Call::ListRequests(vec!["a.http".into(), "api".into()]))
        );
    }

    #[test]
    fn a_send_is_send_json_for_the_file_name_and_environment() {
        assert_eq!(
            call(
                "send_request",
                args(json!({"file": "api.http", "name": "me", "env": "dev"}))
            ),
            Ok(Call::SendRequest(send::Options {
                file: "api.http".into(),
                name: Some("me".into()),
                env: Some("dev".into()),
                json: true,
                ..send::Options::default()
            }))
        );
        assert_eq!(
            call("send_request", args(json!({"file": "api.http"}))),
            Ok(Call::SendRequest(send::Options {
                file: "api.http".into(),
                json: true,
                ..send::Options::default()
            }))
        );
    }

    #[test]
    fn wrong_arguments_and_unknown_tools_say_why() {
        let missing = call("send_request", None).unwrap_err();
        assert!(
            missing.starts_with("send_request: arguments: "),
            "{missing}"
        );
        assert!(missing.contains("file"), "{missing}");
        let extra = call("list_requests", args(json!({"path": "x"}))).unwrap_err();
        assert!(extra.starts_with("list_requests: arguments: "), "{extra}");
        let wrong = call("list_environments", args(json!({"paths": "x"}))).unwrap_err();
        assert!(
            wrong.starts_with("list_environments: arguments: "),
            "{wrong}"
        );
        assert_eq!(call("run_file", None), Err("no tool named run_file".into()));
    }

    #[test]
    fn environments_are_the_lists_environments_with_its_version() {
        let listed = json!({"version": 1, "files": [{"file": "a.http"}], "environments": [{"folder": "http"}]});
        assert_eq!(
            environments(listed),
            json!({"version": 1, "environments": [{"folder": "http"}]})
        );
    }

    #[test]
    fn sent_reads_one_object_per_line() {
        assert_eq!(
            sent("{\"name\":\"a\"}\n{\"name\":\"b\"}\n"),
            Ok(json!({"sent": [{"name": "a"}, {"name": "b"}]}))
        );
        assert_eq!(sent(""), Ok(json!({"sent": []})));
        assert!(
            sent("not json\n")
                .unwrap_err()
                .starts_with("read what was sent from \"not json\": ")
        );
    }

    #[test]
    fn an_answer_is_structured_and_text_and_an_error_is_marked() {
        let ok = result(Ok(json!({"sent": []})));
        assert_eq!(ok.is_error, Some(false));
        assert_eq!(ok.structured_content, Some(json!({"sent": []})));
        assert_eq!(ok.content, vec![ContentBlock::text("{\"sent\":[]}")]);
        let failed = result(Err("read nope: No such file".into()));
        assert_eq!(failed.is_error, Some(true));
        assert_eq!(failed.structured_content, None);
        assert_eq!(
            failed.content,
            vec![ContentBlock::text("read nope: No such file")]
        );
    }

    proptest! {
        #[test]
        fn sent_keeps_every_line_in_order(names in prop::collection::vec("[a-z ]{0,8}", 0..8)) {
            let lines: String = names.iter().map(|n| format!("{}\n", json!({"name": n}))).collect();
            let got = sent(&lines).unwrap();
            let got: Vec<&str> = got["sent"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
            prop_assert_eq!(got, names.iter().map(String::as_str).collect::<Vec<_>>());
        }
    }
}
