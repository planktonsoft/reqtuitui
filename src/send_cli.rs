//! The shell of `reqtuitui send`: reads the file, sends the requests [`crate::send`]
//! chooses as `reqtuitui run` sends them, and prints each as it finishes.

use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use crate::cookies::CookieJar;
use crate::engine::HttpManager;
use crate::engine::Tap;
use crate::errors;
use crate::models::{ApiRequest, Environment};
use crate::reuse;
use crate::run::{self, RequestRun};
use crate::run_cli::{self, EnvFiles, File, State};
use crate::send::{self, Chosen, Command, Options};
use crate::shell::{self, Execution};

/// Exit status when nothing could be sent: bad arguments, an unreadable file, no such
/// request, an unknown environment. 1 means it sent and something failed.
const CANNOT_SEND: u8 = 2;

/// Runs `reqtuitui send` with `args`, the words after `send`.
pub async fn main(args: &[String]) -> ExitCode {
    let options = match send::parse_args(args) {
        Ok(Command::Help) => {
            println!("{}", send::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Send(options)) => options,
        Err(e) => {
            eprintln!("reqtuitui send: {e}\n\n{}", send::USAGE);
            return ExitCode::from(CANNOT_SEND);
        }
    };
    exit_code(send_over_network(&options).await)
}

/// Sends what `options` asks for over the network, printing to stdout.
async fn send_over_network(options: &Options) -> Result<u8, Box<dyn Error>> {
    let execute = shell::http_executor(Arc::new(HttpManager::new()?), None);
    start(options, &execute, &mut io::stdout().lock()).await
}

/// The exit status for what came of sending, reporting why when nothing could be sent.
fn exit_code(sent: Result<u8, Box<dyn Error>>) -> ExitCode {
    match sent {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("reqtuitui send: {}", errors::chain(e.as_ref()));
            ExitCode::from(CANNOT_SEND)
        }
    }
}

/// Sends what `options` asks for with `execute`, printing to `out`: the exit status, 0 if
/// every request sent passed, else 1.
pub(crate) async fn start(
    options: &Options,
    execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    out: &mut impl Write,
) -> Result<u8, Box<dyn Error>> {
    let name = options.file.display().to_string();
    let text =
        fs::read_to_string(&options.file).map_err(|e| run_cli::read_error(&options.file, e))?;
    let mut planned = run::requests(&name, &text);
    let own = planned.len();
    let library = run_cli::library(&name, &planned);
    planned.extend(reuse::others(&library, &name));
    let chosen =
        send::chosen(&planned, own, options.name.as_deref()).map_err(|e| format!("{name}: {e}"))?;
    let files = EnvFiles {
        shared: options.env_file.as_deref(),
        private: options.private_env_file.as_deref(),
        root: Path::new(crate::WORKSPACE_ROOT),
    };
    let env = run_cli::named_environment(options.env.as_deref(), files, &options.file)?;
    let indexes: Vec<usize> = chosen.iter().map(|c| c.index).collect();
    let file = File {
        name: &name,
        planned,
        library,
        env: env.as_ref(),
    };
    let mut printer = Printer {
        chosen: &chosen,
        json: options.json,
        printed: 0,
        out,
    };
    let runs = State::default()
        .run_file(file, &indexes, execute, &mut |at, run| {
            printer.print(at, run)
        })
        .await?;
    Ok(run::exit_code(&runs))
}

/// Prints each request sent as it finishes, as text or JSON lines.
struct Printer<'a, W> {
    chosen: &'a [Chosen],
    json: bool,
    printed: usize,
    out: &'a mut W,
}

impl<W: Write> Printer<'_, W> {
    /// Prints `run`, sent for the request at `at` of those chosen, then flushes so it shows
    /// as it finishes.
    fn print(&mut self, at: usize, run: &RequestRun) -> io::Result<()> {
        let asked = self.chosen[at].asked;
        for line in send::output(run, asked, self.json, self.printed) {
            writeln!(self.out, "{line}")?;
        }
        self.printed += 1;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ApiResponse;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("reqtuitui-send-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    type Sent = Arc<Mutex<Vec<String>>>;

    /// Answers every request with a JSON token, except URLs holding "fail".
    fn fake(sent: Sent) -> impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution {
        move |req, env, _jar, _tap| {
            let env = env.map_or("-".into(), |e| e.name);
            sent.lock()
                .unwrap()
                .push(format!("{} {env}", crate::sent_url::unmarked(&req.url)));
            Box::pin(async move {
                if crate::sent_url::unmarked(&req.url).contains("fail") {
                    return Err("send GET: refused".to_string());
                }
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

    const API: &str = "### login
POST http://h/login

### other
DELETE http://h/all

### me
GET http://h/me/{{login.response.body.$.token}}/{{base}}

### down
GET http://h/fail
";

    fn options(file: PathBuf, name: Option<&str>, json: bool) -> Options {
        Options {
            file,
            name: name.map(String::from),
            json,
            ..Options::default()
        }
    }

    async fn sent_with(options: &Options) -> (Result<u8, String>, Vec<String>, String) {
        let sent = Sent::default();
        let mut out = vec![];
        let code = start(options, &fake(sent.clone()), &mut out)
            .await
            .map_err(|e| errors::chain(e.as_ref()));
        let sent = sent.lock().unwrap().clone();
        (code, sent, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn a_named_request_is_sent_after_what_it_reads_and_printed_in_full() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        dir.put("http-client.env.json", r#"{"dev": {"base": "v1"}}"#);
        let options = Options {
            env: Some("dev".into()),
            ..options(file.clone(), Some("me"), false)
        };
        let (code, sent, out) = sent_with(&options).await;
        assert_eq!(code, Ok(0));
        assert_eq!(sent, ["http://h/login dev", "http://h/me/t-1/{{base}} dev"]);
        assert_eq!(
            out,
            "  ok   login: POST http://h/login -> 200 (3 ms)

ok me: GET http://h/me/{{login.response.body.$.token}}/{{base}}
200 (3 ms)
content-type: application/json

{
  \"token\": \"t-1\"
}
"
        );
    }

    #[tokio::test]
    async fn json_prints_a_line_per_request_and_a_failure_exits_1() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let (code, sent, out) = sent_with(&options(file, None, true)).await;
        assert_eq!(code, Ok(1));
        assert_eq!(sent.len(), 3, "me is not sent without an environment");
        let lines: Vec<serde_json::Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let summary: Vec<(&str, bool, bool)> = lines
            .iter()
            .map(|l| {
                (
                    l["name"].as_str().unwrap(),
                    l["asked"].as_bool().unwrap(),
                    l["passed"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("login", true, true),
                ("other", true, true),
                ("me", true, false),
                ("down", true, false),
            ]
        );
        assert_eq!(lines[0]["body"], r#"{"token":"t-1"}"#);
    }

    #[tokio::test]
    async fn every_request_asked_for_prints_in_full_apart() {
        let dir = TempDir::new();
        let file = dir.put(
            "api.http",
            "### a\nGET http://h/a\n\n### b\nGET http://h/b\n",
        );
        let (code, _, out) = sent_with(&options(file, None, false)).await;
        assert_eq!(code, Ok(0));
        assert!(out.contains("}\n\nok b: GET http://h/b\n"), "{out}");
    }

    #[tokio::test]
    async fn nothing_is_sent_when_the_file_request_or_environment_is_wrong() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let missing = dir.0.join("none.http");
        let cases = [
            (options(missing.clone(), None, false), "read"),
            (
                options(file.clone(), Some("nope"), false),
                "no request named \"nope\"",
            ),
            (
                Options {
                    env: Some("prod".into()),
                    ..options(file.clone(), None, false)
                },
                "no environment 'prod'",
            ),
        ];
        for (options, expected) in cases {
            let (code, sent, out) = sent_with(&options).await;
            let error = code.unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(sent.is_empty() && out.is_empty());
        }
    }

    #[tokio::test]
    async fn main_exits_0_for_help_and_2_when_nothing_can_be_sent() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(main(&words(&["--help"])).await, ExitCode::SUCCESS);
        assert_eq!(main(&words(&[])).await, ExitCode::from(CANNOT_SEND));
        assert_eq!(
            main(&words(&["/no/such/file.http"])).await,
            ExitCode::from(CANNOT_SEND)
        );
    }

    #[tokio::test]
    async fn a_run_block_prints_each_of_its_requests_in_full_after_what_they_read() {
        let dir = TempDir::new();
        dir.put("b.http", API);
        let text = "import b.http\n\n### go\nrun #me (@base=v2)\nrun #login\n";
        let file = dir.put("a.http", text);
        let (code, sent, out) = sent_with(&options(file, Some("go"), false)).await;
        assert_eq!(code, Ok(0));
        let urls = ["http://h/login", "http://h/me/t-1/v2", "http://h/login"];
        assert_eq!(sent.len(), urls.len());
        assert!(
            sent.iter().zip(urls).all(|(s, url)| s.starts_with(url)),
            "{sent:?}"
        );
        assert!(out.starts_with("  ok   login: "), "{out}");
        assert!(out.contains("\n\nok go > me: "), "{out}");
        assert!(out.contains("\n\nok go > login: "), "{out}");
    }
}
