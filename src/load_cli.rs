//! The shell of `reqtuitui load`: gets the named request ready as `reqtuitui export` does,
//! sends it on [`crate::load`]'s schedule, and prints the report.

use std::error::Error;
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::cookies::CookieJar;
use crate::engine::HttpManager;
use crate::engine::Tap;
use crate::errors;
use crate::export_cli;
use crate::load::{self, Command, Loaded, Options, Rate, Sample, Summary};
use crate::models::{ApiRequest, Environment};
use crate::run_cli::Refill;
use crate::shell::{self, Execution};

/// Exit status when the load could not start: bad arguments, an unreadable file, no such
/// request, an unknown environment. 1 means a request it reads from or a threshold failed.
const CANNOT_LOAD: u8 = 2;

/// Runs `reqtuitui load` with `args`, the words after `load`.
pub async fn main(args: &[String]) -> ExitCode {
    let options = match load::parse_args(args) {
        Ok(Command::Help) => {
            println!("{}", load::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Load(options)) => *options,
        Err(e) => {
            eprintln!("reqtuitui load: {e}\n\n{}", load::USAGE);
            return ExitCode::from(CANNOT_LOAD);
        }
    };
    exit_code(load_over_network(&options).await)
}

/// Loads what `options` asks for over the network, reporting to stdout and stderr.
async fn load_over_network(options: &Options) -> Result<u8, Box<dyn Error>> {
    let execute = shell::http_executor(Arc::new(HttpManager::new()?.reading_files_once()), None);
    let mut err = io::stderr().lock();
    start(options, &execute, &mut io::stdout().lock(), &mut err).await
}

/// The exit status for what came of loading, reporting why when it could not start.
fn exit_code(loaded: Result<u8, Box<dyn Error>>) -> ExitCode {
    match loaded {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("reqtuitui load: {}", errors::chain(e.as_ref()));
            ExitCode::from(CANNOT_LOAD)
        }
    }
}

/// The exit status of loading the request `options` names with `execute`, reported to `out`
/// and `err`: 0 when every threshold held, else 1.
pub(crate) async fn start<E>(
    options: &Options,
    execute: &E,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Box<dyn Error>>
where
    E: Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Clone + Send + 'static,
{
    let plan = export_cli::plan(&options.target)?;
    let Some((ready, jar)) = export_cli::ready(&plan, execute, err).await? else {
        return Ok(1);
    };
    let name = options.target.name.as_deref().unwrap_or_default();
    let not_ready = |why| format!("{}#{name}: {why}", plan.name);
    let sends = Sends::new(ready.map_err(not_ready)?).await;
    let sends = Arc::new(sends.map_err(not_ready)?);
    // As written, so the report shows no value it filled in, such as a token.
    let written = sends.refill.written();
    let target = format!("{:?} {}", written.method, written.url.trim());
    let send = {
        let (execute, env) = (execute.clone(), plan.env.clone());
        move |i: usize| -> Execution {
            let (execute, env, jar) = (execute.clone(), env.clone(), jar.clone());
            let sends = Arc::clone(&sends);
            Box::pin(async move {
                let request = sends.request(i).await?;
                // A stream is read for as long as `run` would read it.
                let limit = crate::stream::limit(request.directives.timeout);
                let tap = Tap {
                    limit: Some(limit),
                    ..Tap::default()
                };
                execute(request, env, jar, tap).await
            })
        }
    };
    let fired = fire(Schedule::of(options), send).await?;
    let loaded = Loaded {
        name,
        target: &target,
        rate: options.rate,
        duration: options.duration,
        max_in_flight: options.max_in_flight,
    };
    conclude(options, &loaded, fired, out, err)
}

/// The requests a load sends, in turn: one for each value of its request's lists, then the
/// first again.
struct Sends {
    refill: Refill,
    /// How many values its lists hold; 1 when it uses none.
    values: usize,
    /// The request for each value, filled in before the load starts; empty when it has
    /// pre-request scripts, which run afresh for each send.
    filled: Vec<ApiRequest>,
}

impl Sends {
    /// The sends of what `refill` fills in, or why they can't go out: filled in once here,
    /// so a request that can't be sent fails before the load starts.
    async fn new(refill: Refill) -> Result<Self, String> {
        let (first, sends) = refill.ready(0).await?;
        // The engine sends what it is given, a GraphQL request included; this only refuses
        // one with no single exchange to repeat, a WebSocket conversation.
        crate::export::over_http(first.clone())?;
        let values = sends.unwrap_or(1);
        let mut filled = vec![];
        if refill.written().pre_request.is_empty() {
            filled.push(first);
            for at in 1..values {
                filled.push(refill.ready(at).await?.0);
            }
        }
        Ok(Self {
            refill,
            values,
            filled,
        })
    }

    /// The request for send `i` of the schedule, from 0.
    async fn request(&self, i: usize) -> Result<ApiRequest, String> {
        let at = i % self.values;
        match self.filled.get(at) {
            Some(request) => Ok(request.clone()),
            None => Ok(self.refill.ready(at).await?.0),
        }
    }
}

/// Reports what `fired` came to for `loaded`, checked against `options`' thresholds: 0 when
/// all held, else 1.
fn conclude(
    options: &Options,
    loaded: &Loaded,
    fired: Fired,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<u8, Box<dyn Error>> {
    if let Some(why) = &fired.first_error {
        writeln!(
            err,
            "reqtuitui load: first request without an answer: {why}"
        )?;
    }
    let summary = Summary::of(&fired.samples, fired.elapsed);
    let broken = load::broken(&summary, &options.thresholds);
    report(options.json, loaded, &summary, &broken, out)?;
    Ok(u8::from(!broken.is_empty()))
}

/// Writes the report to `out`, as one JSON object or as text.
fn report(
    json: bool,
    loaded: &Loaded,
    summary: &Summary,
    broken: &[String],
    out: &mut impl Write,
) -> io::Result<()> {
    match json {
        true => writeln!(out, "{}", load::json(loaded, summary, broken)),
        false => load::text(loaded, summary, broken)
            .iter()
            .try_for_each(|line| writeln!(out, "{line}")),
    }
}

/// The timing and concurrency bounds of a load run.
#[derive(Clone, Copy)]
struct Schedule {
    rate: Rate,
    duration: Duration,
    max_in_flight: usize,
}

impl Schedule {
    fn of(options: &Options) -> Self {
        Self {
            rate: options.rate,
            duration: options.duration,
            max_in_flight: options.max_in_flight,
        }
    }
}

/// What sending on the schedule came to.
struct Fired {
    /// One per request scheduled, in order.
    samples: Vec<Sample>,
    /// The reason of the first request to finish without an answer, for the operator to act
    /// on. Requests run at once, so this is in finishing order, not scheduled order.
    first_error: Option<String>,
    /// From the start until the last request was sent, and at least the duration.
    elapsed: Duration,
}

/// What one sent request came to: its index, its sample and its error, if any.
type Done = (usize, Sample, Option<String>);

/// What sending with `send`, given each request's place in `schedule`, came to, each request timed from when it was due;
/// one due while `max_in_flight` are waiting is skipped.
async fn fire(
    schedule: Schedule,
    send: impl Fn(usize) -> Execution,
) -> Result<Fired, Box<dyn Error>> {
    let count = usize::try_from(load::scheduled(schedule.rate, schedule.duration))?;
    let mut fired = Fired {
        samples: vec![Sample::Skipped; count],
        first_error: None,
        elapsed: Duration::ZERO,
    };
    let mut waiting = JoinSet::new();
    let start = Instant::now();
    for i in 0..count {
        let due = start + load::due(schedule.rate, i as u64);
        tokio::time::sleep_until(due).await;
        while let Some(done) = waiting.try_join_next() {
            fired.record(done?);
        }
        if waiting.len() < schedule.max_in_flight {
            waiting.spawn(timed(i, due, send(i)));
        }
    }
    fired.elapsed = start.elapsed().max(schedule.duration);
    while let Some(done) = waiting.join_next().await {
        fired.record(done?);
    }
    Ok(fired)
}

/// Request `i`, due at `due`, once `sending` finishes.
async fn timed(i: usize, due: Instant, sending: Execution) -> Done {
    let answer = sending.await;
    let latency = due.elapsed();
    match answer {
        Ok(response) => (i, load::sample(Ok(response.status_code), latency), None),
        Err(why) => (i, load::sample(Err(()), latency), Some(why)),
    }
}

impl Fired {
    /// Keeps what request `i` came to, and its error if it is the first.
    fn record(&mut self, (i, sample, error): Done) {
        self.samples[i] = sample;
        if self.first_error.is_none() {
            self.first_error = error;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ApiResponse;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("reqtuitui-load-{}", uuid::Uuid::new_v4()));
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

    /// Answers after `wait`: URLs holding "fail" get no answer, "500" a 500, the rest a token.
    fn fake(
        sent: Sent,
        wait: Duration,
    ) -> impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Clone + Send + 'static
    {
        move |req, env, _jar, tap: Tap| {
            let env = env.map_or("-".into(), |e| e.name);
            // Every send reads a stream for a bounded time: one that wouldn't says so.
            let bound = match tap.limit {
                Some(_) => "",
                None => " unbounded",
            };
            let url = crate::sent_url::unmarked(&req.url);
            sent.lock().unwrap().push(format!("{url} {env}{bound}"));
            Box::pin(async move {
                tokio::time::sleep(wait).await;
                if crate::sent_url::unmarked(&req.url).contains("fail") {
                    return Err("send GET: refused".to_string());
                }
                Ok(ApiResponse {
                    stream: None,
                    messages: None,
                    status_code: if crate::sent_url::unmarked(&req.url).contains("500") {
                        500
                    } else {
                        200
                    },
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

### me
GET http://h/me/{{login.response.body.$.token}}

### down
GET http://h/fail

### broken
GET http://h/500

### after
GET http://h/after/{{down.response.body.$.token}}

### chat
WEBSOCKET ws://h/chat

===
hi
";

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn options(file: &std::path::Path, args: &[&str]) -> Options {
        let target = format!("{}#{}", file.display(), args[0]);
        let mut all = words(&[&target]);
        all.extend(words(&args[1..]));
        match load::parse_args(&all).unwrap() {
            Command::Load(options) => *options,
            Command::Help => unreachable!(),
        }
    }

    async fn loaded(
        options: &Options,
        wait: Duration,
    ) -> (Result<u8, String>, Vec<String>, String, String) {
        let sent = Sent::default();
        let (mut out, mut err) = (vec![], vec![]);
        let code = start(options, &fake(sent.clone(), wait), &mut out, &mut err)
            .await
            .map_err(|e| errors::chain(e.as_ref()));
        let sent = sent.lock().unwrap().clone();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (code, sent, text(out), text(err))
    }

    #[tokio::test(start_paused = true)]
    async fn the_request_is_sent_on_schedule_after_what_it_reads() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let options = options(
            &file,
            &["me", "--rate", "4/s", "--duration", "1s", "--p95", "50ms"],
        );
        let (code, sent, out, err) = loaded(&options, Duration::from_millis(20)).await;
        assert_eq!(code, Ok(0), "{err}");
        assert_eq!(sent[0], "http://h/login -");
        assert_eq!(sent[1..], ["http://h/me/t-1 -"; 4]);
        assert_eq!(
            out,
            "load me: GET http://h/me/{{login.response.body.$.token}}
4 scheduled at 4/s for 1s, 4 sent, 4.0/s achieved
errors 0 (0.00%): 0 without an answer, 0 with status >= 400
latency: p50 20 ms, p90 20 ms, p95 20 ms, p99 20 ms, max 20 ms
"
        );
        assert!(err.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_broken_threshold_exits_1_and_json_reports_it() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let args = [
            "broken",
            "--rate",
            "10/s",
            "--duration",
            "1s",
            "--max-errors",
            "5%",
            "--json",
        ];
        let (code, _, out, _) = loaded(&options(&file, &args), Duration::ZERO).await;
        assert_eq!(code, Ok(1));
        let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(value["status_errors"], 10);
        assert_eq!(value["broken"][0], "errors 100.00% > 5%");
    }

    #[tokio::test(start_paused = true)]
    async fn requests_over_the_cap_are_skipped_and_the_first_error_is_told() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let args = [
            "down",
            "--rate",
            "10/s",
            "--duration",
            "1s",
            "--max-in-flight",
            "2",
        ];
        let (code, sent, out, err) = loaded(&options(&file, &args), Duration::from_secs(1)).await;
        assert_eq!(code, Ok(0), "no threshold was given");
        assert_eq!(sent.len(), 2);
        assert!(out.contains("10 scheduled at 10/s for 1s, 2 sent"), "{out}");
        assert!(
            out.contains("errors 2 (100.00%): 2 without an answer"),
            "{out}"
        );
        assert!(out.contains("the client was the limit: 8 skipped with 2 requests waiting"));
        assert_eq!(
            err,
            "reqtuitui load: first request without an answer: send GET: refused\n"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_request_it_reads_from_stops_the_load_with_1() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let args = ["after", "--rate", "1/s", "--duration", "1s"];
        let (code, sent, out, err) = loaded(&options(&file, &args), Duration::ZERO).await;
        assert_eq!(code, Ok(1));
        assert_eq!(sent, ["http://h/fail -"]);
        assert!(out.is_empty());
        assert!(err.contains("down"), "{err}");
    }

    #[tokio::test]
    async fn nothing_is_sent_when_the_file_or_request_is_wrong() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let cases = [
            (
                options(
                    &dir.0.join("none.http"),
                    &["me", "--rate", "1/s", "--duration", "1s"],
                ),
                "read",
            ),
            (
                options(&file, &["nope", "--rate", "1/s", "--duration", "1s"]),
                "no request named \"nope\"",
            ),
            (
                options(&file, &["chat", "--rate", "1/s", "--duration", "1s"]),
                "#chat: WEBSOCKET ws://h/chat is a conversation, not one HTTP request",
            ),
        ];
        for (options, expected) in cases {
            let (code, sent, out, _) = loaded(&options, Duration::ZERO).await;
            let error = code.unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(sent.is_empty() && out.is_empty());
        }
    }

    const SCRIPTED: &str = "### fresh
< {% request.variables.set('n', Math.random()); %}
GET http://h/{{n}}

### broken
< {% throw new Error('no key') %}
GET http://h/b
";

    #[tokio::test(start_paused = true)]
    async fn every_send_runs_the_pre_request_scripts_afresh() {
        let dir = TempDir::new();
        let file = dir.put("api.http", SCRIPTED);
        let fresh = options(&file, &["fresh", "--rate", "4/s", "--duration", "1s"]);
        let (code, sent, _, err) = loaded(&fresh, Duration::ZERO).await;
        assert_eq!(code, Ok(0), "{err}");
        let distinct: std::collections::HashSet<&String> = sent.iter().collect();
        assert_eq!((sent.len(), distinct.len()), (4, 4), "{sent:?}");

        let broken = options(&file, &["broken", "--rate", "4/s", "--duration", "1s"]);
        let (code, sent, out, _) = loaded(&broken, Duration::ZERO).await;
        let error = code.unwrap_err();
        assert!(
            error.contains("#broken: pre-request script failed: Error: no key"),
            "{error}"
        );
        assert!(sent.is_empty() && out.is_empty(), "nothing is sent");
    }

    #[tokio::test]
    async fn main_exits_0_for_help_and_2_when_the_load_cannot_start() {
        assert_eq!(main(&words(&["--help"])).await, ExitCode::SUCCESS);
        assert_eq!(main(&words(&[])).await, ExitCode::from(CANNOT_LOAD));
        let missing = ["/no/such/file.http#me", "--rate", "1/s", "--duration", "1s"];
        assert_eq!(main(&words(&missing)).await, ExitCode::from(CANNOT_LOAD));
    }
    const LISTS: &str = "### each
GET http://h/{{$.ids}}

### scripted
< {% request.variables.set('ids', ['x', 'y']); %}
GET http://h/{{ids}}/{{$.names}}

### uneven
GET http://h/{{$.ids}}/{{$.names}}
";

    #[tokio::test(start_paused = true)]
    async fn sends_take_a_lists_values_in_turn_from_the_first_again() {
        let dir = TempDir::new();
        let file = dir.put("api.http", LISTS);
        dir.put(
            "http-client.env.json",
            r#"{"dev": {"ids": [7, 8, 9], "names": ["a", "b"]}}"#,
        );
        let with = |name| {
            let args = [name, "--env", "dev", "--rate", "4/s", "--duration", "1s"];
            options(&file, &args)
        };
        let (code, sent, _, err) = loaded(&with("each"), Duration::ZERO).await;
        assert_eq!(code, Ok(0), "{err}");
        assert_eq!(
            sent,
            ["7", "8", "9", "7"].map(|v| format!("http://h/{v} dev"))
        );
        let (_, sent, _, _) = loaded(&with("scripted"), Duration::ZERO).await;
        assert_eq!(
            sent,
            ["x/a", "y/b", "x/a", "y/b"].map(|v| format!("http://h/{v} dev"))
        );
        let (code, sent, _, _) = loaded(&with("uneven"), Duration::ZERO).await;
        let why = code.unwrap_err();
        assert!(why.contains("must be the same length"), "{why}");
        assert!(sent.is_empty());
    }
}
