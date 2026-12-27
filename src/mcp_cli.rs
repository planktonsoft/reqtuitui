//! The shell of `reqtuitui mcp`: serves [`crate::mcp`]'s tools over stdin and stdout,
//! answering each call with what `reqtuitui list --json` or `reqtuitui send --json` prints.

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::cookies::CookieJar;
use crate::engine::HttpManager;
use crate::engine::Tap;
use crate::errors;
use crate::list;
use crate::list_cli;
use crate::mcp::{self, Call};
use crate::models::{ApiRequest, Environment};
use crate::remote;
use crate::remote_cli;
use crate::send::Options;
use crate::send_cli;
use crate::shell::{self, Execution};

/// Exit status when the server could not start or broke off.
const CANNOT_SERVE: u8 = 2;

/// Runs `reqtuitui mcp` with `args`, the words after `mcp`.
pub async fn main(args: &[String]) -> ExitCode {
    match args {
        [] => exit_code(serve_stdio().await),
        [flag] if flag == "-h" || flag == "--help" => {
            println!("{}", mcp::USAGE);
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("reqtuitui mcp: takes no arguments\n\n{}", mcp::USAGE);
            ExitCode::from(CANNOT_SERVE)
        }
    }
}

/// The exit status for what came of serving, reporting why it stopped when it failed.
fn exit_code(served: Result<(), Box<dyn Error>>) -> ExitCode {
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("reqtuitui mcp: {}", errors::chain(e.as_ref()));
            ExitCode::from(CANNOT_SERVE)
        }
    }
}

/// Serves the tools on stdin and stdout until the client leaves, sending through the window
/// open in this directory when there is one, else over the network.
async fn serve_stdio() -> Result<(), Box<dyn Error>> {
    let execute = shell::http_executor(Arc::new(HttpManager::new()?), None);
    // With no place to look for a window, every send goes over the network.
    let window = remote_cli::here().ok();
    let server = Server { execute, window };
    serve(server, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Serves `server` on `input` and `output` until the client leaves.
async fn serve(
    server: Server<impl Executor>,
    input: impl AsyncRead + Send + Unpin + 'static,
    output: impl AsyncWrite + Send + Unpin + 'static,
) -> Result<(), Box<dyn Error>> {
    let running = server
        .serve((input, output))
        .await
        .map_err(|e| format!("start the MCP server: {e}"))?;
    running
        .waiting()
        .await
        .map_err(|e| format!("serve MCP: {e}"))?;
    Ok(())
}

/// What sends a request: the network, or a fake in tests.
trait Executor:
    Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Send + Sync + 'static
{
}

impl<E> Executor for E where
    E: Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Send + Sync + 'static
{
}

/// The MCP server: sends through the window listening at `window` while one does, so the
/// person there sees it, else with `execute`.
struct Server<E> {
    execute: E,
    window: Option<PathBuf>,
}

impl<E: Executor> ServerHandler for Server<E> {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("reqtuitui", env!("CARGO_PKG_VERSION")))
            .with_instructions(mcp::INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(mcp::tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let call = mcp::call(&request.name, request.arguments);
        let answer = match call {
            Ok(call) => self.answer(call).await,
            Err(e) => Err(e),
        };
        Ok(mcp::result(answer).into())
    }
}

impl<E: Executor> Server<E> {
    /// What `call` answers, or why it can't.
    async fn answer(&self, call: Call) -> Result<Value, String> {
        match call {
            Call::ListRequests(paths) => listed(paths),
            Call::ListEnvironments(paths) => listed(paths).map(mcp::environments),
            Call::SendRequest(options) => mcp::sent(&self.sent(options).await?),
        }
    }

    /// What `send --json` prints for `options`: sent through the window if one is open,
    /// else with `execute`.
    async fn sent(&self, options: Options) -> Result<String, String> {
        if let Some(place) = &self.window {
            let ask = remote::Ask::Send(options.clone());
            if let Some(answer) = remote_cli::ask_window(place, &ask).await? {
                return answer.error.map_or(Ok(answer.output), Err);
            }
        }
        let mut out = vec![];
        send_cli::start(&options, &self.execute, &mut out)
            .await
            .map_err(|e| errors::chain(e.as_ref()))?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

/// What `reqtuitui list --json` prints for `paths`.
fn listed(paths: Vec<std::path::PathBuf>) -> Result<Value, String> {
    let mut out = vec![];
    list_cli::print(&list::Options { paths, json: true }, &mut out)
        .map_err(|e| errors::chain(e.as_ref()))?;
    serde_json::from_slice(&out).map_err(|e| format!("read the list: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ApiResponse;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(files: &[(&str, &str)]) -> Self {
            let dir = std::env::temp_dir().join(format!("reqtuitui-mcp-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            for (name, text) in files {
                fs::write(dir.join(name), text).unwrap();
            }
            Self(dir)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).display().to_string()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    type Sent = Arc<Mutex<Vec<String>>>;

    /// Answers every request with a token, naming the environment it was sent with.
    fn fake(sent: Sent) -> impl Executor + Clone {
        move |req: ApiRequest, env: Option<Environment>, _jar, _tap| -> Execution {
            let env = env.map_or("-".into(), |e| e.name);
            sent.lock().unwrap().push(format!(
                "{:?} {} {env}",
                req.method,
                crate::sent_url::unmarked(&req.url)
            ));
            Box::pin(async move {
                Ok(ApiResponse {
                    stream: None,
                    messages: None,
                    status_code: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: r#"{"token":"t-1"}"#.into(),
                    duration_ms: 3,
                    url: crate::sent_url::unmarked(&req.url),
                    raw: None,
                })
            })
        }
    }

    const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

    /// Set for the copy of this test binary that serves `main` on its own stdin and stdout.
    const SERVE_STDIO: &str = "REQTUITUI_TEST_SERVE_STDIO";

    /// Serves `main(&[])` on the process's real stdin and stdout, in the copy the test below
    /// starts; does nothing in a normal test run.
    #[tokio::test]
    async fn serve_main_on_stdio_for_the_test_below() {
        if std::env::var(SERVE_STDIO).is_ok() {
            std::process::exit(match main(&[]).await == ExitCode::SUCCESS {
                true => 0,
                false => 2,
            });
        }
    }

    #[tokio::test]
    async fn main_serves_on_stdin_and_stdout_until_the_client_leaves() {
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mcp_cli::tests::serve_main_on_stdio_for_the_test_below",
            ])
            .args(["--nocapture", "--test-threads", "1"])
            .env(SERVE_STDIO, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}});
        stdin
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        // The test harness prints its own words first, the answer's line too: it is the
        // first JSON object.
        let answer = loop {
            let next = tokio::time::timeout(ANSWER_WITHIN, lines.next_line());
            let line = next
                .await
                .expect("an answer in time")
                .unwrap()
                .expect("an answer");
            let json = line.find('{').map_or("", |start| &line[start..]);
            if let Ok(message) = serde_json::from_str::<Value>(json) {
                break message;
            }
        };
        assert_eq!(answer["id"], 1);
        assert_eq!(answer["result"]["serverInfo"]["name"], "reqtuitui");
        drop(stdin);
        let status = tokio::time::timeout(ANSWER_WITHIN, child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "{status}");
    }

    /// A client talking to a server over a pipe, as an agent does over stdio.
    struct Client {
        to_server: DuplexStream,
        from_server: Lines<BufReader<DuplexStream>>,
        next_id: u64,
    }

    impl Client {
        /// Starts a server sending with `execute` and does the protocol's handshake.
        async fn start(execute: impl Executor) -> Self {
            Self::start_with(execute, None).await
        }

        /// Starts a server sending through the window at `window` while one listens there,
        /// else with `execute`, and does the protocol's handshake.
        async fn start_with(execute: impl Executor, window: Option<PathBuf>) -> Self {
            let (to_server, server_in) = tokio::io::duplex(1 << 16);
            let (server_out, from_server) = tokio::io::duplex(1 << 16);
            // The serve error isn't Send; a failed serve shows as the answers never coming.
            tokio::spawn(async move {
                serve(Server { execute, window }, server_in, server_out)
                    .await
                    .map_err(|e| format!("serve: {e}"))
            });
            let mut client = Client {
                to_server,
                from_server: BufReader::new(from_server).lines(),
                next_id: 1,
            };
            let init = client
                .ask(
                    "initialize",
                    json!({"protocolVersion": "2025-06-18", "capabilities": {},
                           "clientInfo": {"name": "test", "version": "0"}}),
                )
                .await;
            assert_eq!(init["result"]["serverInfo"]["name"], "reqtuitui");
            assert!(init["result"]["capabilities"]["tools"].is_object());
            client
                .write(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await;
            client
        }

        async fn write(&mut self, message: Value) {
            let line = format!("{message}\n");
            self.to_server.write_all(line.as_bytes()).await.unwrap();
        }

        /// Sends the request `method` with `params` and reads lines until its answer.
        async fn ask(&mut self, method: &str, params: Value) -> Value {
            let id = self.next_id;
            self.next_id += 1;
            self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await;
            loop {
                // A server that panics answers nothing; fail instead of waiting forever.
                let next = tokio::time::timeout(ANSWER_WITHIN, self.from_server.next_line());
                let line = next
                    .await
                    .expect("an answer in time")
                    .unwrap()
                    .expect("an answer");
                let message: Value = serde_json::from_str(&line).expect("only protocol on stdout");
                if message["id"] == id {
                    return message;
                }
            }
        }

        /// The result of calling `tool` with `arguments`.
        async fn call(&mut self, tool: &str, arguments: Value) -> Value {
            let answer = self
                .ask("tools/call", json!({"name": tool, "arguments": arguments}))
                .await;
            answer["result"].clone()
        }
    }

    const API: &str = "### login\nPOST http://h/login\n\n### me\nGET http://h/me/{{login.response.body.$.token}}/{{base}}\n\n### other\nDELETE http://h/all\n";

    #[tokio::test]
    async fn a_client_lists_the_three_tools() {
        let mut client = Client::start(fake(Sent::default())).await;
        let tools = client.ask("tools/list", json!({})).await;
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["list_requests", "list_environments", "send_request"]
        );
        assert_eq!(
            tools["result"]["tools"][2]["annotations"]["openWorldHint"],
            true
        );
    }

    #[tokio::test]
    async fn list_tools_answer_what_list_json_prints() {
        let dir = TempDir::new(&[
            ("api.http", API),
            ("http-client.env.json", r#"{"dev": {"base": "v1"}}"#),
        ]);
        let mut client = Client::start(fake(Sent::default())).await;
        let listed = client
            .call("list_requests", json!({"paths": [dir.path("api.http")]}))
            .await;
        assert_eq!(listed["isError"], false);
        let content = &listed["structuredContent"];
        assert_eq!(content["version"], 1);
        assert_eq!(
            content["files"][0]["requests"][1]["reads"],
            json!(["login"])
        );
        assert_eq!(content["files"][0]["requests"][1]["needs"], json!(["base"]));
        let text: Value =
            serde_json::from_str(listed["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(&text, content);

        let envs = client
            .call(
                "list_environments",
                json!({"paths": [dir.path("api.http")]}),
            )
            .await;
        assert_eq!(
            envs["structuredContent"]["environments"][0]["environments"],
            json!([{"name": "dev", "variables": [{"name": "base", "private": false}]}])
        );
        assert_eq!(envs["structuredContent"].get("files"), None);
        assert!(!envs.to_string().contains("v1"), "a value leaked: {envs}");
    }

    #[tokio::test]
    async fn send_request_sends_after_what_it_reads_and_answers_send_json() {
        let dir = TempDir::new(&[
            ("api.http", API),
            ("http-client.env.json", r#"{"dev": {"base": "v1"}}"#),
        ]);
        let sent = Sent::default();
        let mut client = Client::start(fake(sent.clone())).await;
        let answer = client
            .call(
                "send_request",
                json!({"file": dir.path("api.http"), "name": "me", "env": "dev"}),
            )
            .await;
        assert_eq!(answer["isError"], false, "{answer}");
        assert_eq!(
            *sent.lock().unwrap(),
            [
                "POST http://h/login dev",
                "GET http://h/me/t-1/{{base}} dev"
            ]
        );
        let objects = answer["structuredContent"]["sent"].as_array().unwrap();
        assert_eq!(objects.len(), 2);
        assert_eq!(objects[0]["name"], "login");
        assert_eq!(objects[0]["asked"], false);
        assert_eq!(objects[1]["name"], "me");
        assert_eq!(objects[1]["asked"], true);
        assert_eq!(objects[1]["status"], 200);
        assert_eq!(objects[1]["version"], 1);
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn send_request_goes_through_the_window_while_one_is_open() {
        use crate::remote_serve::Window;
        use crate::remote_socket;
        let dir = TempDir::new(&[
            ("api.http", API),
            ("http-client.env.json", r#"{"dev": {"base": "v1"}}"#),
        ]);
        let place = crate::test_support::agent_place(&PathBuf::from(dir.path("remote")));
        let (by_window, directly) = (Sent::default(), Sent::default());
        let mut client = Client::start_with(fake(directly.clone()), Some(place.clone())).await;
        let me = json!({"file": dir.path("api.http"), "name": "me", "env": "dev"});
        assert_eq!(
            client.call("send_request", me.clone()).await["isError"],
            false
        );
        assert_eq!(directly.lock().unwrap().len(), 2, "no window yet");

        let mut listener = remote_socket::listen(&place).await.unwrap().unwrap();
        let (ui, mut told) = tokio::sync::mpsc::channel(100);
        let window = Window {
            ui,
            root: PathBuf::from(dir.path("")),
            execute: fake(by_window.clone()),
        };
        tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            window.serve(stream).await;
        });
        tokio::spawn(async move { while told.recv().await.is_some() {} });
        let answer = client.call("send_request", me).await;
        assert_eq!(answer["isError"], false, "{answer}");
        assert_eq!(answer["structuredContent"]["sent"][1]["name"], "me");
        assert_eq!(by_window.lock().unwrap().len(), 2);
        assert_eq!(
            directly.lock().unwrap().len(),
            2,
            "sent by the window alone"
        );

        let mut listener = remote_socket::listen(&place).await.unwrap().unwrap();
        tokio::spawn(async move {
            let mut stream = listener.accept().await.unwrap();
            remote_socket::read_line(&mut stream).await.unwrap();
            let refused = crate::remote::Answer::failed("the window is busy".into());
            let line = crate::remote::answer_line(&refused);
            remote_socket::write_line(&mut stream, &line).await.unwrap();
        });
        let nobody = json!({"file": dir.path("api.http"), "name": "nobody"});
        let answer = client.call("send_request", nobody).await;
        assert_eq!(answer["isError"], true);
        assert_eq!(answer["content"][0]["text"], "the window is busy");
    }

    #[tokio::test]
    async fn what_stops_a_tool_is_a_tool_error_with_its_cause() {
        let dir = TempDir::new(&[("api.http", API)]);
        let sent = Sent::default();
        let mut client = Client::start(fake(sent.clone())).await;
        let error_text = |answer: &Value| {
            assert_eq!(answer["isError"], true, "{answer}");
            answer["content"][0]["text"].as_str().unwrap().to_string()
        };
        let missing = client
            .call("send_request", json!({"file": dir.path("none.http")}))
            .await;
        assert!(error_text(&missing).contains("none.http"));
        let no_env = client
            .call(
                "send_request",
                json!({"file": dir.path("api.http"), "name": "me", "env": "prod"}),
            )
            .await;
        assert!(error_text(&no_env).contains("prod"));
        let bad = client.call("list_requests", json!({"paths": 3})).await;
        assert!(error_text(&bad).starts_with("list_requests: arguments: "));
        let unknown = client.call("run_file", json!({})).await;
        assert_eq!(error_text(&unknown), "no tool named run_file");
        let no_folder = client
            .call("list_requests", json!({"paths": [dir.path("nope")]}))
            .await;
        assert!(error_text(&no_folder).contains("nope"));
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn serving_exits_0_when_the_client_leaves_and_2_when_it_breaks() {
        assert_eq!(exit_code(Ok(())), ExitCode::SUCCESS);
        assert_eq!(
            exit_code(Err("serve MCP: broken pipe".into())),
            ExitCode::from(CANNOT_SERVE)
        );
    }

    #[tokio::test]
    async fn the_server_stops_when_the_client_leaves() {
        let (to_server, server_in) = tokio::io::duplex(64);
        let (server_out, _from_server) = tokio::io::duplex(64);
        drop(to_server);
        let served = serve(
            Server {
                execute: fake(Sent::default()),
                window: None,
            },
            server_in,
            server_out,
        )
        .await;
        assert!(served.is_err(), "no handshake, so no session");
    }

    #[tokio::test]
    async fn main_exits_0_for_help_and_2_for_arguments() {
        assert_eq!(main(&["--help".to_string()]).await, ExitCode::SUCCESS);
        assert_eq!(
            main(&["--port".to_string()]).await,
            ExitCode::from(CANNOT_SERVE)
        );
    }
}
