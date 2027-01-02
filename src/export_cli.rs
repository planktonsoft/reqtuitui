//! The shell of `reqtuitui export`: reads the file, sends the requests the named one reads
//! from as `reqtuitui send` does, fills the named one in as the engine would send it, and
//! prints it as an oha command.

use std::error::Error;
use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;

use crate::cookies::{CookieJar, unix_now};
use crate::curl_export;
use crate::dynamic;
use crate::engine::HttpManager;
use crate::engine::Tap;
use crate::errors;
use crate::export::{self, Command};
use crate::models::{ApiRequest, Environment};
use crate::oha_export;
use crate::reuse::{self, Library};
use crate::run::{self, Entry, RequestRun};
use crate::run_cli::{self, EnvFiles, File, Refill, State};
use crate::send::{self, Options};
use crate::shell::{self, Execution};
use crate::value_lists::Turn;

/// Exit status when nothing could be exported: bad arguments, an unreadable file, no such
/// request, an unknown environment or variable. 1 means a request it reads from failed.
const CANNOT_EXPORT: u8 = 2;

/// Filling a request's `{{$auth.token(..)}}` placeholders, which may fetch a token.
pub type Tokens = Pin<Box<dyn Future<Output = Result<ApiRequest, String>> + Send>>;

/// Runs `reqtuitui export` with `args`, the words after `export`.
pub async fn main(args: &[String]) -> ExitCode {
    let options = match export::parse_args(args) {
        Ok(Command::Help) => {
            println!("{}", export::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Oha(options)) => options,
        Err(e) => {
            eprintln!("reqtuitui export: {e}\n\n{}", export::USAGE);
            return ExitCode::from(CANNOT_EXPORT);
        }
    };
    exit_code(export_over_network(&options).await)
}

/// Exports what `options` asks for, sending what it needs over the network.
async fn export_over_network(options: &Options) -> Result<u8, Box<dyn Error>> {
    let http = Arc::new(HttpManager::new()?);
    let execute = shell::http_executor(Arc::clone(&http), None);
    let tokens = move |req: ApiRequest, env: Option<Environment>| -> Tokens {
        let http = Arc::clone(&http);
        Box::pin(async move {
            http.with_tokens(req, env.as_ref(), None)
                .await
                .map_err(|e| errors::chain(&e))
        })
    };
    let mut err = io::stderr().lock();
    start(
        options,
        &execute,
        &tokens,
        &mut io::stdout().lock(),
        &mut err,
    )
    .await
}

/// The exit status for what came of exporting, reporting why when nothing could be.
fn exit_code(exported: Result<u8, Box<dyn Error>>) -> ExitCode {
    match exported {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("reqtuitui export: {}", errors::chain(e.as_ref()));
            ExitCode::from(CANNOT_EXPORT)
        }
    }
}

/// Exports the request `options` names as an oha command, printed to `out`.
///
/// The requests it reads from are sent with `execute`, and its tokens fetched with
/// `tokens`. Returns 0 when exported, or 1 after reporting to `err` what failed.
pub(crate) async fn start(
    options: &Options,
    execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    tokens: &impl Fn(ApiRequest, Option<Environment>) -> Tokens,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Box<dyn Error>> {
    let plan = plan(options)?;
    let Some((ready, jar)) = ready(&plan, execute, err).await? else {
        return Ok(1);
    };
    let ready = filled(ready, err).await;
    // oha sends one request over and over, so the command carries one value of each, and
    // the pre-request scripts run once.
    let (filled, env) = ready
        .and_then(|ready| dynamic::for_send(ready, plan.env, &mut dynamic::Live::now()))
        .and_then(|(ready, env)| on_the_wire(ready, env.as_ref(), &jar).map(|sent| (sent, env)))
        .map_err(|why| format!("{}#{}: {why}", plan.name, asked_name(options)))?;
    match tokens(filled, env.clone()).await {
        Ok(mut filled) => {
            filled.url = crate::sent_url::sent(&filled.url);
            writeln!(out, "{}", oha_command(&filled, env.as_ref()))?;
            Ok(0)
        }
        Err(why) => {
            writeln!(err, "reqtuitui export: {why}")?;
            Ok(1)
        }
    }
}

/// `filled` as an oha command with `env`'s TLS settings: checks off, a client certificate.
fn oha_command(filled: &ApiRequest, env: Option<&Environment>) -> String {
    let insecure = env.is_some_and(|env| env.accept_invalid_certs);
    let certificate = env.and_then(|env| env.client_certificate.as_ref());
    oha_export::command(filled, insecure, certificate)
}

/// `ready` as the command sends it: filled from `env` and the cookies `jar` holds for it
/// now, as [`crate::export::over_http`] says.
fn on_the_wire(
    ready: ApiRequest,
    env: Option<&Environment>,
    jar: &CookieJar,
) -> Result<ApiRequest, String> {
    crate::export::over_http(curl_export::filled(ready, env, jar, unix_now()))
}

/// The request `refill` fills in, or why there is none. One that goes over a list takes its
/// first value, which `err` is told.
async fn filled(
    refill: Result<Refill, String>,
    err: &mut impl Write,
) -> Result<ApiRequest, String> {
    let (ready, sends) = refill?.ready(0).await?;
    if let Some(of) = sends {
        let turn = Turn { at: 0, of };
        writeln!(
            err,
            "reqtuitui export: the command sends value {turn} of its list"
        )
        .map_err(|e| format!("write which value the command sends: {e}"))?;
    }
    Ok(ready)
}

/// What exporting a request takes: its file's name and requests, the requests it reads
/// from, its index, and the environment.
pub(crate) struct Plan {
    pub(crate) name: String,
    planned: Vec<Entry>,
    library: Library,
    before: Vec<usize>,
    target: usize,
    pub(crate) env: Option<Environment>,
}

/// The plan for exporting the request `options` names, or why there can't be one.
pub(crate) fn plan(options: &Options) -> Result<Plan, Box<dyn Error>> {
    let name = options.file.display().to_string();
    let text =
        fs::read_to_string(&options.file).map_err(|e| run_cli::read_error(&options.file, e))?;
    let mut planned = run::requests(&name, &text);
    let own = planned.len();
    let library = run_cli::library(&name, &planned);
    planned.extend(reuse::others(&library, &name));
    let chosen =
        send::chosen(&planned, own, options.name.as_deref()).map_err(|e| format!("{name}: {e}"))?;
    let (asked, before): (Vec<&send::Chosen>, Vec<_>) = chosen.iter().partition(|c| c.asked);
    // `send::chosen` marks the named request, so this fails only if that contract breaks.
    let target = asked
        .first()
        .map(|c| c.index)
        .ok_or_else(|| format!("{name}: no request was chosen to export"))?;
    let files = EnvFiles {
        shared: options.env_file.as_deref(),
        private: options.private_env_file.as_deref(),
        root: Path::new(crate::WORKSPACE_ROOT),
    };
    let env = run_cli::named_environment(options.env.as_deref(), files, &options.file)?;
    Ok(Plan {
        before: before.iter().map(|c| c.index).collect(),
        target,
        name,
        planned,
        library,
        env,
    })
}

/// Sends what `plan`'s request reads from with `execute`, then fills it in: the request
/// ready for its environment, or why it can't be, and the cookies set on the way; `None`,
/// after reporting to `err`, when a request it reads from failed.
pub(crate) async fn ready(
    plan: &Plan,
    execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    err: &mut impl Write,
) -> io::Result<Option<(Result<Refill, String>, CookieJar)>> {
    let file = File {
        name: &plan.name,
        planned: plan.planned.clone(),
        library: plan.library.clone(),
        env: plan.env.as_ref(),
    };
    let mut state = State::default();
    let (runs, ready) = state
        .prepare_after(file, &plan.before, plan.target, execute)
        .await?;
    match report_failures(&runs, err)? {
        true => Ok(None),
        false => Ok(Some((ready, state.jar().clone()))),
    }
}

/// The name of the request asked for; parsing makes sure there is one.
fn asked_name(options: &Options) -> &str {
    options.name.as_deref().unwrap_or_default()
}

/// Writes to `err` each of `runs` that failed, as `reqtuitui run` prints it: whether any did.
fn report_failures(runs: &[RequestRun], err: &mut impl Write) -> io::Result<bool> {
    let failed: Vec<&RequestRun> = runs.iter().filter(|r| !r.passed()).collect();
    for line in failed.iter().flat_map(|r| run::request_lines(r)) {
        writeln!(err, "{line}")?;
    }
    Ok(!failed.is_empty())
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
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-export-{}", uuid::Uuid::new_v4()));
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

    /// Answers every request with a token and a session cookie, except URLs holding "fail".
    fn fake(sent: Sent) -> impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution {
        move |req, _env, _jar, _tap| {
            sent.lock()
                .unwrap()
                .push(crate::sent_url::unmarked(&req.url));
            Box::pin(async move {
                if crate::sent_url::unmarked(&req.url).contains("fail") {
                    return Err("send POST: refused".to_string());
                }
                Ok(ApiResponse {
                    stream: None,
                    messages: None,
                    status_code: 200,
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("set-cookie".into(), "sid=s1; Path=/".into()),
                    ],
                    body: r#"{"token":"t-1"}"#.into(),
                    duration_ms: 3,
                    url: crate::sent_url::unmarked(&req.url),
                    raw: None,
                })
            })
        }
    }

    /// Fills every `{{$auth.token("api")}}` with "oauth-1", or fails when `fail` is set.
    fn tokens(fail: bool) -> impl Fn(ApiRequest, Option<Environment>) -> Tokens {
        move |mut req, _env| {
            Box::pin(async move {
                if fail {
                    return Err("auth token \"api\": refused".to_string());
                }
                for value in req.headers.values_mut() {
                    *value = value.replace("{{$auth.token(\"api\")}}", "oauth-1");
                }
                Ok(req)
            })
        }
    }

    const API: &str = r#"### login
POST http://h/login

### me
GET {{base}}/me
Authorization: Bearer {{login.response.body.$.token}}

### other
DELETE http://h/all

### oauth
GET http://h/oauth
Authorization: Bearer {{$auth.token("api")}}

### broken
POST http://h/fail

### after broken
GET http://h/x/{{broken.response.body.$.token}}
"#;

    struct Exported {
        code: Result<u8, String>,
        sent: Vec<String>,
        out: String,
        err: String,
    }

    async fn export(options: &Options, failing_tokens: bool) -> Exported {
        let sent = Sent::default();
        let (mut out, mut err) = (vec![], vec![]);
        let code = start(
            options,
            &fake(sent.clone()),
            &tokens(failing_tokens),
            &mut out,
            &mut err,
        )
        .await
        .map_err(|e| errors::chain(e.as_ref()));
        let sent = sent.lock().unwrap().clone();
        Exported {
            code,
            sent,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    fn options(file: PathBuf, name: &str, env: Option<&str>) -> Options {
        Options {
            file,
            name: Some(name.into()),
            env: env.map(String::from),
            ..Options::default()
        }
    }

    #[tokio::test]
    async fn the_request_is_filled_from_what_it_reads_and_printed_unsent() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        dir.put(
            "http-client.env.json",
            r#"{"ci": {"base": "https://h", "SSLConfiguration": {"verifyHostCertificate": false}}}"#,
        );
        let done = export(&options(file, "me", Some("ci")), false).await;
        assert_eq!(done.code, Ok(0), "{}", done.err);
        assert_eq!(
            done.sent,
            ["http://h/login"],
            "only what it reads from is sent"
        );
        assert_eq!(
            done.out,
            "oha -m GET -H 'Authorization: Bearer t-1' -H 'Cookie: sid=s1' -r 10 --insecure https://h/me\n"
        );
        assert_eq!(done.err, "");
    }

    #[tokio::test]
    async fn the_command_carries_the_url_a_send_sends() {
        let dir = TempDir::new();
        let file = dir.put("q.http", "### q\nGET {{base}}/q?v={{v}}&w=a+b\n");
        dir.put(
            "http-client.env.json",
            r#"{"ci": {"base": "https://h", "v": "a=b&c d"}}"#,
        );
        let done = export(&options(file, "q", Some("ci")), false).await;
        assert_eq!(done.code, Ok(0), "{}", done.err);
        assert_eq!(
            done.out,
            "oha -m GET -r 10 'https://h/q?v=a%3Db%26c+d&w=a%2Bb'\n"
        );
    }

    #[tokio::test]
    async fn a_list_gives_the_command_its_first_value_and_a_note() {
        let dir = TempDir::new();
        let file = dir.put("l.http", "### each\nGET http://h/{{$.ids}}\n");
        dir.put("http-client.env.json", r#"{"ci": {"ids": [7, 8, 9]}}"#);
        let done = export(&options(file, "each", Some("ci")), false).await;
        assert_eq!(done.code, Ok(0), "{}", done.err);
        assert_eq!(done.out, "oha -m GET -r 10 http://h/7\n");
        assert_eq!(
            done.err,
            "reqtuitui export: the command sends value 1 of 3 of its list\n"
        );
    }

    #[tokio::test]
    async fn the_pre_request_scripts_run_once_for_the_command() {
        let dir = TempDir::new();
        let file = dir.put(
            "api.http",
            "### signed\n< {% request.variables.set('sig', crypto.md5().updateWithText(request.url.getRaw()).digest().toHex()) %}\nGET http://h/s\nX-Sig: {{sig}}\n",
        );
        let done = export(&options(file, "signed", None), false).await;
        assert_eq!(done.code, Ok(0), "{}", done.err);
        assert!(done.sent.is_empty(), "nothing is sent");
        // The MD5 of `http://h/s`.
        let header = "-H 'X-Sig: c959032b2fbaa53f19b552f1f96cbd13'";
        assert!(done.out.contains(header), "{}", done.out);
    }

    #[tokio::test]
    async fn a_graphql_request_is_the_json_post_it_sends_or_an_error_naming_it() {
        let dir = TempDir::new();
        let file = dir.put(
            "g.http",
            "### q\nGRAPHQL http://h/g\n\n{ a(n: {{n}}) }\n\n{\"n\": {{n}}}\n\n### bad\nGRAPHQL http://h/g\n\n{ a }\n\n{\"n\": }\n",
        );
        dir.put("http-client.env.json", r#"{"ci": {"n": "3"}}"#);
        let done = export(&options(file.clone(), "q", Some("ci")), false).await;
        assert_eq!(done.code, Ok(0), "{}", done.err);
        assert_eq!(
            done.out,
            "oha -m POST -H 'Content-Type: application/json' -d '{\"query\":\"{ a(n: 3) }\",\"variables\":{\"n\":3}}' -r 10 http://h/g\n"
        );
        let done = export(&options(file, "bad", None), false).await;
        let why = done.code.unwrap_err();
        assert!(why.ends_with("g.http#bad: body of POST http://h/g: GraphQL variables are not a JSON object: expected value at line 1 column 7"), "{why}");
        assert_eq!(done.out, "");
    }

    #[tokio::test]
    async fn an_auth_token_is_filled_in_or_its_failure_exits_1() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let done = export(&options(file.clone(), "oauth", None), false).await;
        assert_eq!(done.code, Ok(0));
        assert!(
            done.out.contains("'Authorization: Bearer oauth-1'"),
            "{}",
            done.out
        );
        let done = export(&options(file, "oauth", None), true).await;
        assert_eq!(done.code, Ok(1));
        assert_eq!(done.out, "");
        assert!(
            done.err.contains("auth token \"api\": refused"),
            "{}",
            done.err
        );
    }

    #[tokio::test]
    async fn a_failed_request_it_reads_from_is_reported_and_exits_1() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let done = export(&options(file, "after broken", None), false).await;
        assert_eq!(done.code, Ok(1));
        assert_eq!(done.out, "");
        assert!(done.err.contains("broken"), "{}", done.err);
        assert!(done.err.contains("refused"), "{}", done.err);
    }

    #[tokio::test]
    async fn nothing_is_exported_when_the_file_request_or_variables_are_wrong() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let cases = [
            (options(dir.0.join("none.http"), "me", None), "read"),
            (
                options(file.clone(), "nope", None),
                "no request named \"nope\"",
            ),
            (
                options(file.clone(), "me", None),
                "#me: {{base}} is not defined; choose an environment with --env",
            ),
            (options(file, "me", Some("prod")), "no environment 'prod'"),
        ];
        for (options, expected) in cases {
            let done = export(&options, false).await;
            let error = done.code.unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert_eq!(done.out, "");
        }
    }

    #[tokio::test]
    async fn main_exits_0_for_help_and_2_when_nothing_can_be_exported() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(main(&words(&["--help"])).await, ExitCode::SUCCESS);
        assert_eq!(main(&words(&["oha"])).await, ExitCode::from(CANNOT_EXPORT));
        assert_eq!(
            main(&words(&["oha", "/no/such/file.http#x"])).await,
            ExitCode::from(CANNOT_EXPORT)
        );
    }
}
