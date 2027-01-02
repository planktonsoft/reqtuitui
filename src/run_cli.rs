//! The shell of `reqtuitui run`: the file, network and terminal side of a headless run.
//! What to send and whether it passed are decided in [`crate::run`].

use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use crate::cookies::{CookieJar, unix_now};
use crate::directives;
use crate::dynamic;
use crate::engine::HttpManager;
use crate::engine::Tap;
use crate::env_file::{self, PRIVATE_FILE, SHARED_FILE};
use crate::errors::{self, file_error};
use crate::handler;
use crate::models::{ApiRequest, ApiResponse, Environment, HttpMethod};
use crate::request_paths;
use crate::reuse::{self, Library};
use crate::run::{self, Answer, Command, Entry, Options, Outcome, RequestRun};
use crate::save_to;
use crate::shell::{self, Execution};
use crate::value_lists::{self, Turn, Variables};
use crate::variables;
use crate::workspace_dir;

/// Exit status when the run could not start or finish: bad arguments, an unreadable file,
/// an unknown environment. 1 means it ran and something failed.
const CANNOT_RUN: u8 = 2;

/// Runs `reqtuitui run` with `args`, the words after `run`.
pub async fn main(args: &[String]) -> ExitCode {
    let options = match run::parse_args(args) {
        Ok(Command::Help) => {
            println!("{}", run::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Run(options)) => options,
        Err(e) => {
            eprintln!("reqtuitui run: {e}\n\n{}", run::USAGE);
            return ExitCode::from(CANNOT_RUN);
        }
    };
    match start(options).await {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("reqtuitui run: {}", errors::chain(e.as_ref()));
            ExitCode::from(CANNOT_RUN)
        }
    }
}

/// The exit status of running every request `options` names: 0 if all passed, else 1.
async fn start(options: Options) -> Result<u8, Box<dyn Error>> {
    let execute = shell::http_executor(Arc::new(HttpManager::new()?), None);
    run_with(&options, &execute, &mut io::stdout().lock()).await
}

/// The exit status of running every request `options` names with `execute`, printing each
/// to `out`: 0 if all passed, else 1.
pub(crate) async fn run_with(
    options: &Options,
    execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    out: &mut impl Write,
) -> Result<u8, Box<dyn Error>> {
    let files = read_files(&options.paths)?;
    let env = environment(options)?;
    let runs = run_files(&files, env.as_ref(), execute, out).await?;
    finish(&runs, options.report.as_ref(), out)
}

/// Ends a run with its summary line on `out` and `report`, returning the exit status of
/// `runs`.
fn finish(
    runs: &[RequestRun],
    report: Option<&run::Report>,
    out: &mut impl Write,
) -> Result<u8, Box<dyn Error>> {
    writeln!(out, "{}", run::summary(runs)).map_err(|e| format!("write the summary: {e}"))?;
    if let Some(report) = report {
        write_report(&report.file, &run::report(report.format, runs))?;
    }
    Ok(run::exit_code(runs))
}

/// The `.http` files `paths` name, in order, as (name, text): a file as given, a folder's
/// files by path. A folder with none is an error, as a run of nothing would pass.
fn read_files(paths: &[PathBuf]) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let mut files = vec![];
    for path in paths {
        if path.is_dir() {
            let found = workspace_dir::scan(path)?;
            if found.is_empty() {
                return Err(format!("no .http files in {}", path.display()).into());
            }
            files.extend(found.into_iter().map(|(file, text)| {
                (
                    workspace_dir::file_path(path, &file).display().to_string(),
                    text,
                )
            }));
        } else {
            let text = fs::read_to_string(path).map_err(|e| read_error(path, e))?;
            files.push((path.display().to_string(), text));
        }
    }
    Ok(files)
}

/// The error for failing to read `path`, naming it and keeping `source`.
pub fn read_error(path: &Path, source: io::Error) -> Box<dyn Error> {
    Box::new(file_error("read", path)(source))
}

/// The environment `--env` names, from the env files: those given, else the ones
/// [`env_folder`] finds for the first file (or folder). No `--env` is no environment.
fn environment(options: &Options) -> Result<Option<Environment>, Box<dyn Error>> {
    let files = EnvFiles {
        shared: options.env_file.as_deref(),
        private: options.private_env_file.as_deref(),
        root: Path::new(crate::WORKSPACE_ROOT),
    };
    named_environment(options.env.as_deref(), files, &options.paths[0])
}

/// Where the env files come from: those given on the command line, if any, else the ones
/// [`env_folder`] finds below `root`.
pub struct EnvFiles<'a> {
    pub shared: Option<&'a Path>,
    pub private: Option<&'a Path>,
    pub root: &'a Path,
}

/// The environment `name`, from `files`, else the env files [`env_folder`] finds for
/// `first` (a file or folder). No name is no environment.
pub fn named_environment(
    name: Option<&str>,
    files: EnvFiles,
    first: &Path,
) -> Result<Option<Environment>, Box<dyn Error>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let dir = env_folder(first, files.root)?;
    let envs = environments(&files, &dir)?;
    match envs.iter().find(|env| env.name == name) {
        Some(env) => Ok(Some(env.clone())),
        None => Err(unknown_env(name, &dir, &envs).into()),
    }
}

/// The environments of `files`, those not given read from `dir`.
fn environments(files: &EnvFiles, dir: &Path) -> Result<Vec<Environment>, Box<dyn Error>> {
    let shared = env_text(files.shared, &dir.join(SHARED_FILE))?;
    let private = env_text(files.private, &dir.join(PRIVATE_FILE))?;
    // Each file's client certificate paths are taken from that file's own folder.
    let envs = env_file::parse(shared.as_deref(), private.as_deref())?.environments_in(
        &file_folder(files.shared, dir)?,
        &file_folder(files.private, dir)?,
    );
    Ok(crate::client_cert::with_variables(envs, |name| {
        std::env::var(name).ok()
    }))
}

/// The absolute folder of the env file `given`, or `dir` where none was given.
fn file_folder(given: Option<&Path>, dir: &Path) -> Result<PathBuf, Box<dyn Error>> {
    crate::shell::absolute(given.and_then(Path::parent).unwrap_or(dir))
}

/// The folder the env files are looked for in: `path` if it is one, else its parent.
pub(crate) fn env_dir(path: &Path) -> PathBuf {
    match path.is_dir() {
        true => path.to_path_buf(),
        false => path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
    }
}

/// The folder whose env files serve `path` (a file or folder): the one beside it when that
/// holds either env file, else the nearest folder above it, up to the workspace `root`,
/// that holds one (#139). Shared and private files are read as a pair from that one folder,
/// as the app reads them. Where none holds one, or `path` is outside `root`, it is the
/// folder beside `path`.
pub(crate) fn env_folder(path: &Path, root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let dir = env_dir(path);
    if has_env_file(&dir)? {
        return Ok(dir);
    }
    // Compared in canonical form, so `http/a/..` and `./http` are seen to be in `http`.
    // A folder or root that doesn't exist holds no env files, and leaves `dir` as it was.
    let (Some(canonical), Some(root)) = (existing(&dir)?, existing(root)?) else {
        return Ok(dir);
    };
    for (up, folder) in search_folders(&canonical, &root).into_iter().enumerate() {
        if has_env_file(&folder)? {
            return Ok(as_given(&dir, up, folder));
        }
    }
    Ok(dir)
}

/// The canonical form of `path`, or none when it doesn't exist.
fn existing(path: &Path) -> Result<Option<PathBuf>, Box<dyn Error>> {
    match path.canonicalize() {
        Ok(canonical) => Ok(Some(canonical)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(file_error("resolve", path)(e).into()),
    }
}

/// `folder`, which is `up` folders above `dir`, written the way `dir` was (`http`, not
/// `/home/me/project/http`), so it reads like the paths given. Where going up `dir` by its
/// words lands elsewhere (`a/..`, a link), it stays canonical. Only the form is chosen
/// here: `folder` itself was found already.
fn as_given(dir: &Path, up: usize, folder: PathBuf) -> PathBuf {
    dir.ancestors()
        .nth(up)
        .filter(|above| above.canonicalize().is_ok_and(|c| c == folder))
        .map_or(folder, Path::to_path_buf)
}

/// The folders env files are looked for in, nearest first: `dir` and each folder above it
/// up to `root`, when `dir` is in `root`; else `dir` alone. Both are canonical paths.
fn search_folders(dir: &Path, root: &Path) -> Vec<PathBuf> {
    match dir.starts_with(root) {
        true => dir
            .ancestors()
            .take_while(|folder| folder.starts_with(root))
            .map(Path::to_path_buf)
            .collect(),
        false => vec![dir.to_path_buf()],
    }
}

/// Whether `dir` holds the shared or the private env file.
fn has_env_file(dir: &Path) -> Result<bool, Box<dyn Error>> {
    for name in [SHARED_FILE, PRIVATE_FILE] {
        let path = dir.join(name);
        if path.try_exists().map_err(file_error("look for", &path))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The text of `given`, which must exist, or else of `default`, if it exists.
pub(crate) fn env_text(
    given: Option<&Path>,
    default: &Path,
) -> Result<Option<String>, Box<dyn Error>> {
    match given {
        Some(path) => Ok(Some(
            fs::read_to_string(path).map_err(|e| read_error(path, e))?,
        )),
        None => match fs::read_to_string(default) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(read_error(default, e)),
        },
    }
}

fn unknown_env(name: &str, dir: &Path, envs: &[Environment]) -> String {
    let names: Vec<&str> = envs.iter().map(|env| env.name.as_str()).collect();
    let found = match names.is_empty() {
        true => "none".to_string(),
        false => names.join(", "),
    };
    format!(
        "no environment '{name}' in the env files of {} (found: {found})",
        dir.display()
    )
}

/// Runs every request of `files` in order with `execute`, printing each file's name and
/// each request's lines to `out` as it finishes. Globals and cookies last the whole run;
/// request variables read the request's own file.
async fn run_files(
    files: &[(String, String)],
    env: Option<&Environment>,
    execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    out: &mut impl Write,
) -> io::Result<Vec<RequestRun>> {
    let mut state = State::default();
    let mut runs = vec![];
    for (file, text) in files {
        writeln!(out, "{}", run::file_heading(file))?;
        let planned = run::requests(file, text);
        let all: Vec<usize> = (0..planned.len()).collect();
        let file_runs = File {
            name: file,
            library: library(file, &planned),
            planned,
            env,
        };
        runs.extend(
            state
                .run_file(file_runs, &all, execute, &mut |_, done| print(out, done))
                .await?,
        );
    }
    Ok(runs)
}

/// One `.http` file to run: its name, the requests to run it from ([`run::requests`]), the
/// files it reuses requests of, and the environment.
pub struct File<'a> {
    pub name: &'a str,
    pub planned: Vec<Entry>,
    pub library: Library,
    pub env: Option<&'a Environment>,
}

/// The file `name`, whose requests are `planned`, with every file it reaches through
/// `import` and `run` lines, read from the working directory.
pub(crate) fn library(name: &str, planned: &[Entry]) -> Library {
    reuse::load(name, planned, |path| {
        fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))
    })
}

/// Prints `done`'s lines and flushes, so a slow run shows each request as it finishes.
fn print(out: &mut impl Write, done: &RequestRun) -> io::Result<()> {
    for line in run::request_lines(done) {
        writeln!(out, "{line}")?;
    }
    out.flush()
}

/// What a request is sent with: the files whose requests it may read and the responses so
/// far, and the environment.
struct Sent<'a> {
    library: &'a Library,
    responses: &'a mut HashMap<String, ApiResponse>,
    env: Option<&'a Environment>,
}

/// One request of a file to send, by the name it is reported under, or the outcome of one
/// that can't be.
struct Step<'a> {
    file: &'a File<'a>,
    name: String,
    request: Result<ApiRequest, Outcome>,
}

/// What one request leaves for the next.
#[derive(Default)]
pub struct State {
    globals: Variables,
    /// A fresh jar per run, so a run does not depend on cookies left from the TUI.
    jar: CookieJar,
}

impl State {
    /// Runs the requests of `file` at the indexes `chosen`, in that order, with `execute`,
    /// handing each to `done` as it finishes, with its place in `chosen`: a `run` block
    /// there gives one for each request it sends. Request variables can read any request of
    /// the file, or of one it imports, that has been sent.
    pub async fn run_file(
        &mut self,
        file: File<'_>,
        chosen: &[usize],
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
        done: &mut impl FnMut(usize, &RequestRun) -> io::Result<()>,
    ) -> io::Result<Vec<RequestRun>> {
        let mut responses = HashMap::new();
        self.run_each(&file, chosen, &mut responses, execute, done)
            .await
    }

    /// Runs the requests of `file` at `before`, as [`State::run_file`] does, without
    /// sending the request at `target`: their runs, and what filling it in takes from what
    /// they left, or why it can't be read.
    pub async fn prepare_after(
        &mut self,
        file: File<'_>,
        before: &[usize],
        target: usize,
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    ) -> io::Result<(Vec<RequestRun>, Result<Refill, String>)> {
        let mut responses = HashMap::new();
        let runs = self
            .run_each(&file, before, &mut responses, execute, &mut |_, _| Ok(()))
            .await?;
        let refill = file.planned[target].1.clone().map(|request| Refill {
            in_reach: reuse::in_reach(&request, &reuse::look_up(&file.library)),
            request,
            globals: self.globals.clone(),
            responses,
            env: file.env.cloned(),
        });
        Ok((runs, refill))
    }

    /// The cookies the requests run so far have set.
    pub fn jar(&self) -> &CookieJar {
        &self.jar
    }

    /// Runs the requests of `file` at `chosen`, keeping their responses in `responses`.
    async fn run_each(
        &mut self,
        file: &File<'_>,
        chosen: &[usize],
        responses: &mut HashMap<String, ApiResponse>,
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
        done: &mut impl FnMut(usize, &RequestRun) -> io::Result<()>,
    ) -> io::Result<Vec<RequestRun>> {
        let mut runs = vec![];
        for (at, &i) in chosen.iter().enumerate() {
            for (name, request) in sent_by(&file.planned[i], &file.library) {
                let step = Step {
                    file,
                    name,
                    request,
                };
                let mut done = |run: &RequestRun| done(at, run);
                let sends = self.every_send(step, responses, execute, &mut done);
                runs.extend(sends.await?);
            }
        }
        Ok(runs)
    }

    /// Sends `step`, once for each value of its lists if it uses any, handing each send to
    /// `done` as it finishes.
    async fn every_send(
        &mut self,
        step: Step<'_>,
        responses: &mut HashMap<String, ApiResponse>,
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
        done: &mut impl FnMut(&RequestRun) -> io::Result<()>,
    ) -> io::Result<Vec<RequestRun>> {
        let mut runs = vec![];
        let mut finished = |turn, outcome| {
            let run = RequestRun {
                file: step.file.name.to_string(),
                name: step.name.clone(),
                turn,
                outcome,
            };
            done(&run)?;
            runs.push(run);
            io::Result::Ok(())
        };
        // The first send tells how many a list makes.
        let (sends, first) = self.send_at(&step, 0, responses, execute).await;
        finished(sends.map(|of| Turn { at: 0, of }), first)?;
        let of = sends.unwrap_or(1);
        for at in 1..of {
            let (_, outcome) = self.send_at(&step, at, responses, execute).await;
            finished(Some(Turn { at, of }), outcome)?;
        }
        Ok(runs)
    }

    /// What came of send `at` (from 0) of `step`, beside how many sends its lists make
    /// (`None` when it uses none, or can't be sent).
    async fn send_at(
        &mut self,
        step: &Step<'_>,
        at: usize,
        responses: &mut HashMap<String, ApiResponse>,
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    ) -> (Option<usize>, Outcome) {
        let request = match &step.request {
            Ok(request) => request.clone(),
            Err(why) => return (None, why.clone()),
        };
        let sent = Sent {
            library: &step.file.library,
            responses,
            env: step.file.env,
        };
        self.outcome(request, at, sent, execute).await
    }

    /// What came of send `at` (from 0) of `request`, its handlers' results included, beside
    /// how many sends its lists make (`None` when it uses none).
    async fn outcome(
        &mut self,
        request: ApiRequest,
        at: usize,
        sent: Sent<'_>,
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
    ) -> (Option<usize>, Outcome) {
        // The URL as written in the file: filled in, it can hold a token from the
        // environment or a capture, and CI logs are often public.
        let target = format!("{:?} {}", request.method, request.url);
        let in_reach = reuse::in_reach(&request, &reuse::look_up(sent.library));
        let in_reach: Vec<&ApiRequest> = in_reach.iter().collect();
        let responses = &*sent.responses;
        let asking = request.clone();
        let response_of =
            |name: &str| variables::latest_response(name, &asking, &in_reach, responses).cloned();
        let prepared = prepared(request, at, &self.globals, &response_of, sent.env).await;
        let ready = match prepared {
            Ok(ready) => ready,
            Err(why) => return (None, Outcome::NotSent(why)),
        };
        handler::apply(&mut self.globals, &ready.changes);
        let sends = ready.sends;
        let outcome = match self.send(ready, sent.env, execute, sent.responses).await {
            Ok(answer) => Outcome::Answered(Box::new(Answer { target, ..answer })),
            Err(why) => Outcome::Failed(why),
        };
        (sends, outcome)
    }

    /// Sends what is `ready` and runs its handlers, keeping the response (by request id) in
    /// `responses`, its cookies in the jar, the handlers' changes in the globals, and its
    /// body where a `>>` line says; or why it failed. Its pre-request scripts' log lines
    /// go before the handlers'. The answer's `target` is left for the caller.
    async fn send(
        &mut self,
        ready: Ready,
        env: Option<&Environment>,
        execute: &impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution,
        responses: &mut HashMap<String, ApiResponse>,
    ) -> Result<Answer, String> {
        let request = ready.request;
        let (id, handlers) = (request.id.clone(), request.response_handlers.clone());
        let use_jar = !request.directives.no_cookie_jar;
        let directive_notes = directives::notes(&request.directives);
        let graphql = request.method == HttpMethod::GRAPHQL;
        // A save path that can't be filled stops the request, as the engine stops one
        // whose URL can't be.
        let save_to = request
            .save_to
            .as_ref()
            .map(|save| save_to::filled(save, env, &mut dynamic::Live::now()))
            .transpose()?;
        let limit = crate::stream::limit(request.directives.timeout);
        let tap = shell::watched(&handlers, self.scope(ready.sent.clone()), Some(limit));
        let response = execute(request, env.cloned(), self.jar.clone(), tap).await?;
        let cookie_notes = match use_jar {
            true => self.store_cookies(&response),
            false => vec![],
        };
        let handlers = self.handlers_on(handlers, &response, ready.sent).await;
        let answer = Answer {
            target: String::new(),
            status: response.status_code,
            duration_ms: response.duration_ms,
            headers: response.headers.clone(),
            body: response.body.clone(),
            cookie_notes,
            directive_notes,
            graphql_errors: match graphql {
                true => crate::graphql::errors(&response.body),
                false => vec![],
            },
            handlers: handler::after_logs(ready.logs, handlers),
            saved: save_to.map(|save| shell::save_response(&save, response.bytes())),
            messages: response.messages.clone(),
            stream: response.stream.clone(),
        };
        responses.insert(id, response);
        Ok(answer)
    }

    /// What handlers run with for what was `sent`, from the globals as they are now.
    fn scope(&self, sent: value_lists::Sent) -> handler::Scope {
        handler::Scope {
            globals: self.globals.clone(),
            sent,
        }
    }

    /// What `handlers` did with `response` to what was `sent`; none to run is no result at all.
    async fn handlers_on(
        &mut self,
        handlers: Vec<crate::models::Handler>,
        response: &ApiResponse,
        sent: value_lists::Sent,
    ) -> Option<handler::HandlerOutcome> {
        match handlers.is_empty() {
            true => None,
            false => Some(self.run_handlers(handlers, response, sent).await),
        }
    }

    /// Stores `response`'s cookies; returns why any were left out.
    fn store_cookies(&mut self, response: &ApiResponse) -> Vec<String> {
        let jar = std::mem::take(&mut self.jar);
        match jar
            .clone()
            .store_from_headers(&response.headers, &response.url, unix_now())
        {
            Ok((stored, notes)) => {
                self.jar = stored;
                notes
            }
            Err(e) => {
                self.jar = jar;
                vec![e.to_string()]
            }
        }
    }

    async fn run_handlers(
        &mut self,
        handlers: Vec<crate::models::Handler>,
        response: &ApiResponse,
        sent: value_lists::Sent,
    ) -> handler::HandlerOutcome {
        let scope = self.scope(sent);
        let outcome = shell::run_handlers(handlers, response.clone(), scope).await;
        handler::apply(&mut self.globals, &outcome.changes);
        outcome
    }
}

/// What the entry of a file sends, by name: its request; every request of a `run` block; or
/// the outcome of one that can't be sent at all.
fn sent_by(
    (name, request): &Entry,
    library: &Library,
) -> Vec<(String, Result<ApiRequest, Outcome>)> {
    match request {
        Err(why) => vec![(name.clone(), Err(Outcome::Unreadable(why.clone())))],
        Ok(block) if block.method == HttpMethod::RUN => {
            reuse::steps(block, &reuse::look_up(library))
                .into_iter()
                .map(|step| (step.name, step.request.map_err(Outcome::NotSent)))
                .collect()
        }
        Ok(request) => vec![(name.clone(), Ok(request.clone()))],
    }
}

/// One send of a request, ready for the engine to fill in its environment.
pub(crate) struct Ready {
    pub(crate) request: ApiRequest,
    /// How many sends its lists make; `None` when it uses none.
    pub(crate) sends: Option<usize>,
    /// What its handlers can read of it.
    sent: value_lists::Sent,
    /// What its pre-request scripts did to the globals, which is the caller's to keep.
    changes: Vec<handler::GlobalChange>,
    logs: Vec<String>,
}

/// `request` ready for its send `at` (from 0): its pre-request scripts run, then its
/// `{{name}}`s filled from their request variables, `globals` (with their changes), `env`'s
/// lists and earlier responses (`response_of`), every name left one `env` fills. Else why
/// it can't be sent.
pub(crate) async fn prepared(
    request: ApiRequest,
    at: usize,
    globals: &Variables,
    response_of: &(dyn Fn(&str) -> Result<ApiResponse, String> + Sync),
    env: Option<&Environment>,
) -> Result<Ready, String> {
    // Relative to its own file's folder; `run` and the commands built on it name files
    // from the working directory.
    let request = request_paths::rebase_request(request, "");
    // Files are read first, so a missing one stops the request before any script runs;
    // the scripts still see the body as written, `<@` lines included, as in the app.
    let inlined = shell::inline_body_files(&request)?;
    let scripts = shell::run_pre_request(&request, at, globals, response_of, env)
        .await
        .checked()?;
    let names = scripts.names(globals, &inlined.in_place, env);
    let sends = value_lists::sends(&inlined, &names)?;
    Ok(Ready {
        sent: value_lists::sent(&inlined, sends, &names, scripts.variables, at),
        request: run::prepare(inlined, &names, at, response_of, env)?,
        sends,
        changes: scripts.changes,
        logs: scripts.logs,
    })
}

/// A request not yet filled in, with what filling it in takes: the requests it may read and
/// their responses so far, the globals and the environment. `load` fills it in afresh for
/// each send, so its pre-request scripts run each time.
#[derive(Debug, Clone)]
pub struct Refill {
    request: ApiRequest,
    globals: Variables,
    in_reach: Vec<ApiRequest>,
    responses: HashMap<String, ApiResponse>,
    env: Option<Environment>,
}

impl Refill {
    /// The request as written in its file.
    pub fn written(&self) -> &ApiRequest {
        &self.request
    }

    /// The request filled in for its send `at`, as [`prepared`] fills it, with how many sends
    /// its lists make, if it uses any; or why it can't be sent. What its scripts do to the
    /// globals is dropped: nothing after it reads them.
    pub async fn ready(&self, at: usize) -> Result<(ApiRequest, Option<usize>), String> {
        let in_reach: Vec<&ApiRequest> = self.in_reach.iter().collect();
        let response_of = |name: &str| {
            variables::latest_response(name, &self.request, &in_reach, &self.responses).cloned()
        };
        let env = self.env.as_ref();
        let request = self.request.clone();
        let ready = prepared(request, at, &self.globals, &response_of, env).await?;
        Ok((ready.request, ready.sends))
    }
}

/// Writes `text` to `file`, making its folder first.
fn write_report(file: &Path, text: &str) -> Result<(), Box<dyn Error>> {
    if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(file_error("create", dir))?;
    }
    fs::write(file, text).map_err(|e| file_error("write report", file)(e).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::chain as errors_chain;
    use crate::test_support::within;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A directory under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("reqtuitui-run-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn put(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What the fake sender was asked to send: URL and how many cookies the jar held.
    type Sent = Arc<Mutex<Vec<(String, usize)>>>;

    /// Answers every request with a JSON token and a cookie, except URLs holding "fail".
    fn fake(sent: Sent) -> impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution {
        move |req, _env, jar, _tap| {
            sent.lock()
                .unwrap()
                .push((crate::sent_url::unmarked(&req.url), jar.cookies().len()));
            Box::pin(async move {
                if crate::sent_url::unmarked(&req.url).contains("fail") {
                    return Err("send GET: refused".to_string());
                }
                Ok(ApiResponse {
                    stream: None,
                    messages: None,
                    status_code: 200,
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("set-cookie".into(), "sid=1; Path=/".into()),
                        ("set-cookie".into(), "x=1; Secure".into()),
                    ],
                    body: r#"{"token":"t-1"}"#.into(),
                    duration_ms: 1,
                    url: "http://h/".into(),
                    raw: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn a_stream_ends_once_its_handler_unsubscribes_and_its_line_tests_count() {
        let pieces = &["{\"n\":1}\n", "{\"n\":2}\n", "{\"n\":3}\n", "{\"n\":4}\n"];
        let endless = Duration::from_secs(30);
        let url = crate::test_support::trickling("application/x-ndjson", pieces, endless).await;
        let text = format!(
            "GET {url}\n\n> {{%\nresponse.body.onEachLine((line, unsubscribe) => {{\n\
             client.test(`line ${{line.n}}`, () => client.assert(line.n !== 2, 'two'));\n\
             if (line.n === 3) unsubscribe();\n}});\n%}}\n"
        );
        let execute =
            shell::http_executor(Arc::new(crate::engine::HttpManager::new().unwrap()), None);
        let files = [("api.http".to_string(), text)];
        let started = std::time::Instant::now();
        let runs = within(run_files(&files, None, &execute, &mut vec![]))
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        let Outcome::Answered(answer) = &runs[0].outcome else {
            panic!("{:?}", runs[0]);
        };
        let tests = &answer.handlers.as_ref().unwrap().tests;
        let names: Vec<(&str, bool)> = (tests.iter())
            .map(|test| (test.name.as_str(), test.passed))
            .collect();
        assert_eq!(
            names,
            [("line 1", true), ("line 2", false), ("line 3", true)]
        );
    }

    #[tokio::test]
    async fn a_request_with_no_cookie_jar_keeps_its_cookies_out_and_notes_what_it_ignores() {
        let sent = Sent::default();
        let files = [(
            "a.http".to_string(),
            "### first\n# @no-cookie-jar\n# @what\nGET http://h/a\n\n### then\nGET http://h/b\n"
                .to_string(),
        )];
        let runs = run_files(&files, None, &fake(sent.clone()), &mut vec![])
            .await
            .unwrap();
        assert_eq!(
            *sent.lock().unwrap(),
            [("http://h/a".to_string(), 0), ("http://h/b".to_string(), 0)],
            "the jar took nothing from the first response"
        );
        let Outcome::Answered(first) = &runs[0].outcome else {
            panic!("{:?}", runs[0]);
        };
        assert!(first.cookie_notes.is_empty(), "{:?}", first.cookie_notes);
        assert_eq!(first.directive_notes, ["directive not used: # @what"]);
        assert!(runs[0].passed(), "a note doesn't fail it");
    }

    #[tokio::test]
    async fn only_a_graphql_request_has_its_errors_noted_and_they_do_not_fail_it() {
        let answer_errors = |_req: ApiRequest, _env, _jar, _tap| -> Execution {
            Box::pin(async {
                Ok(ApiResponse {
                    stream: None,
                    messages: None,
                    status_code: 200,
                    headers: vec![],
                    body: r#"{"data": null, "errors": [{"message": "no user"}]}"#.into(),
                    duration_ms: 1,
                    url: "http://h/".into(),
                    raw: None,
                })
            })
        };
        let files = [(
            "g.http".to_string(),
            "### q\nGRAPHQL http://h/g\n\n{ me }\n\n### p\nPOST http://h/p\n\n{}\n".to_string(),
        )];
        let runs = run_files(&files, None, &answer_errors, &mut vec![])
            .await
            .unwrap();
        let errors: Vec<_> = runs
            .iter()
            .map(|run| match &run.outcome {
                Outcome::Answered(answer) => answer.graphql_errors.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(errors, [vec!["no user".to_string()], vec![]]);
        assert!(
            runs.iter().all(RequestRun::passed),
            "a note doesn't fail it"
        );
    }

    #[tokio::test]
    async fn in_place_variables_fill_after_request_variables_and_before_globals() {
        let sent = Sent::default();
        let files = [(
            "a.http".to_string(),
            "\
@host = http://file
@who = file
@path = {{host}}/{{who}}

### first
GET {{path}}?env={{only_env}}

> {% client.global.set('who', 'global') %}

### then
@host = http://later
GET {{path}}

### scripted
< {% request.variables.set('who', 'script') %}
GET {{host}}/{{who}}
"
            .to_string(),
        )];
        let env = Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "e".into(),
            name: "ci".into(),
            variables: ["host", "only_env"]
                .map(|key| crate::models::EnvVariable {
                    key: key.into(),
                    value: format!("env-{key}"),
                    enabled: true,
                    private: false,
                })
                .to_vec(),
            accept_invalid_certs: false,
            auth: Default::default(),
        };
        let runs = run_files(&files, Some(&env), &fake(sent.clone()), &mut vec![])
            .await
            .unwrap();
        assert!(runs.iter().all(RequestRun::passed), "{runs:?}");
        let urls: Vec<String> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect();
        assert_eq!(
            urls,
            [
                "http://later/file?env={{only_env}}",
                "http://later/file",
                "http://later/script"
            ],
            "a line applies to the whole file, the later one winning; the fake gets the \
             request before the engine fills the environment"
        );
    }

    const API: &str = "### login
POST http://h/login

> {%
  client.global.set('t', response.body.token);
  client.test('has a token', () => client.assert(response.body.token, 'no token'));
%}

### me
GET http://h/me/{{t}}/{{login.response.body.$.token}}

### down
GET http://h/fail
";

    const SIGNED: &str = "### login
POST http://h/login

> {% client.global.set('t', 'from-login'); %}

### signed
< {%
  request.variables.set('t', 'mine');
  request.variables.set('seen', request.url.tryGetSubstituted().replace(/[^a-z-]/g, ''));
  client.global.set('g', request.headers.findByName('x-tok').tryGetSubstitutedValue());
  client.log('signing');
%}
GET http://h/{{t}}/{{g}}/{{seen}}
X-Tok: {{login.response.body.$.token}}

### after
GET http://h/{{t}}/{{g}}

### broken
< {% client.global.set('g', 'lost'); throw new Error('no key'); %}
GET http://h/{{g}}
";

    #[tokio::test]
    async fn pre_request_scripts_fill_their_request_and_keep_their_globals() {
        let sent = Sent::default();
        let files = [("a.http".to_string(), SIGNED.to_string())];
        let mut out = vec![];
        let runs = run_files(&files, None, &fake(sent.clone()), &mut out)
            .await
            .unwrap();
        let urls: Vec<String> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect();
        assert_eq!(
            urls,
            [
                "http://h/login",
                "http://h/mine/t-1/httphfrom-logingseen",
                "http://h/from-login/t-1",
            ],
            "a request variable beats the global; the global a script set stays"
        );
        let Outcome::Answered(signed) = &runs[1].outcome else {
            panic!("{:?}", runs[1]);
        };
        assert_eq!(signed.handlers.as_ref().unwrap().logs, ["signing"]);
        assert_eq!(
            runs[3].outcome,
            Outcome::NotSent("pre-request script failed: Error: no key (unknown at :1:39)".into())
        );
    }

    #[tokio::test]
    async fn script_files_run_and_responses_are_saved_beside_the_requests_file() {
        let dir =
            std::env::temp_dir().join(format!("reqtuitui-run-scripts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("js")).unwrap();
        std::fs::write(
            dir.join("js/sign.js"),
            "request.variables.set('who', 'ann')",
        )
        .unwrap();
        std::fs::write(
            dir.join("js/check.js"),
            "client.test('token', () => client.assert(response.body.token === 't-1'))",
        )
        .unwrap();
        std::fs::write(dir.join("taken.txt"), "a file, not a folder").unwrap();
        let file = format!("{}/api.http", dir.display());
        let text = "### a\n< ./js/sign.js\nGET http://h/{{who}}\n\n> ./js/check.js\n>> ./out/{{who}}.json\n\n### again\nGET http://h/b\n\n>> ./out/ann.json\n\n### replace\nGET http://h/c\n\n>>! ./out/ann.json\n\n### blocked\nGET http://h/d\n\n>> ./taken.txt/r.json\n\n### gone\nGET http://h/e\n\n> ./js/gone.js\n";
        let sent = Sent::default();
        let files = [(file, text.to_string())];
        let runs = run_files(&files, None, &fake(sent.clone()), &mut vec![])
            .await
            .unwrap();

        assert_eq!(
            sent.lock().unwrap()[0].0,
            "http://h/ann",
            "the pre-request file ran"
        );
        assert_eq!(runs[0].tests().len(), 1, "the handler file ran");
        let saved = |i: usize| match &runs[i].outcome {
            Outcome::Answered(answer) => answer.saved.clone(),
            other => panic!("{other:?}"),
        };
        let out = |name: &str| format!("{}/out/{name}", dir.display());
        assert_eq!(saved(0), Some(Ok(out("ann.json"))));
        assert_eq!(
            saved(1),
            Some(Ok(out("ann-1.json"))),
            ">> keeps the file there"
        );
        assert_eq!(saved(2), Some(Ok(out("ann.json"))), ">>! replaces it");
        assert_eq!(
            std::fs::read_to_string(out("ann-1.json")).unwrap(),
            r#"{"token":"t-1"}"#
        );
        let Some(Err(why)) = saved(3) else {
            panic!("{:?}", saved(3));
        };
        assert!(why.starts_with("create "), "{why}");
        assert!(
            !runs[3].passed(),
            "a response that can't be saved fails its request"
        );
        assert!(runs[..3].iter().all(RequestRun::passed));
        let gone = runs[4].problem().unwrap();
        assert!(
            // The path is quoted as Debug, which doubles a Windows backslash.
            gone.starts_with(&format!(
                "handler error: handler file {:?}: read: ",
                format!("{}/js/gone.js", dir.display())
            )),
            "{gone}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn body_files_are_found_from_the_requests_folder_and_filled_files_read_in() {
        let dir =
            std::env::temp_dir().join(format!("reqtuitui-run-files-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("order.json"), r#"{"by": "{{t}}"}"#).unwrap();
        let file = format!("{}/api.http", dir.display());
        let text = "### login\nPOST http://h/login\n\n> {% client.global.set('t', 'ann'); %}\n\n### order\n< {% request.variables.set('first', request.body.getRaw().split('\\n')[0]) %}\nPOST http://h/orders?first={{first}}\n\n<@ ./order.json\n< ./photo.bin\n\n### gone\nPOST http://h/gone\n\n<@ ./gone.json\n";
        let bodies: Arc<Mutex<Vec<Option<String>>>> = Default::default();
        let urls: Arc<Mutex<Vec<String>>> = Default::default();
        let record = {
            let bodies = Arc::clone(&bodies);
            let urls = Arc::clone(&urls);
            let answer = fake(Sent::default());
            move |req: ApiRequest, env, jar, tap| {
                bodies.lock().unwrap().push(req.body.content.clone());
                urls.lock()
                    .unwrap()
                    .push(crate::sent_url::unmarked(&req.url));
                answer(req, env, jar, tap)
            }
        };
        let files = [(file, text.to_string())];
        let runs = run_files(&files, None, &record, &mut vec![]).await.unwrap();
        let bodies = bodies.lock().unwrap().clone();
        assert_eq!(
            bodies[1].as_deref(),
            Some(format!("{{\"by\": \"ann\"}}\n< {}/photo.bin", dir.display()).as_str()),
            "the filled file's text is filled in; the raw one is left for the engine"
        );
        assert_eq!(
            urls.lock().unwrap()[1],
            format!("http://h/orders?first=<@ {}/order.json", dir.display()),
            "the pre-request script sees the body as written, as in the app"
        );
        let Outcome::NotSent(why) = &runs[2].outcome else {
            panic!("{:?}", runs[2]);
        };
        let gone = format!("body file \"{}/gone.json\": ", dir.display());
        assert!(why.starts_with(&gone), "{why}");
        assert_eq!(
            bodies.len(),
            2,
            "the request whose file is gone is not sent"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn requests_run_in_order_with_globals_cookies_and_their_files_variables() {
        let sent = Sent::default();
        let files = [
            ("a.http".to_string(), API.to_string()),
            (
                "b.http".to_string(),
                "### other\nGET http://h/{{t}}/{{login.response.body.*}}\n".to_string(),
            ),
        ];
        let mut out = vec![];
        let runs = run_files(&files, None, &fake(sent.clone()), &mut out)
            .await
            .unwrap();

        assert_eq!(
            *sent.lock().unwrap(),
            [
                ("http://h/login".to_string(), 0),
                ("http://h/me/t-1/t-1".to_string(), 1),
                ("http://h/fail".to_string(), 1),
            ],
            "captures fill later requests; the jar keeps the cookie it could store"
        );
        let outcomes: Vec<(&str, bool)> =
            runs.iter().map(|r| (r.name.as_str(), r.passed())).collect();
        assert_eq!(
            outcomes,
            [
                ("login", true),
                ("me", true),
                ("down", false),
                ("other", false)
            ]
        );
        assert_eq!(runs[2].outcome, Outcome::Failed("send GET: refused".into()));
        assert_eq!(
            runs[3].outcome,
            Outcome::NotSent(
                "{{login.response.body.*}}: no request named 'login' in this file".into()
            ),
            "request variables stay in their file; globals do not"
        );
        let Outcome::Answered(login) = &runs[0].outcome else {
            panic!("{:?}", runs[0]);
        };
        assert_eq!(login.target, "POST http://h/login");
        assert_eq!(login.cookie_notes.len(), 1, "the Secure cookie over HTTP");

        let printed = String::from_utf8(out).unwrap();
        assert!(
            printed.starts_with("a.http\n  ok   login: POST http://h/login -> 200 (1 ms)\n"),
            "{printed}"
        );
        assert!(
            printed.contains("\nb.http\n  FAIL other: not sent:"),
            "{printed}"
        );
        assert!(
            printed.contains("  ok   me: GET http://h/me/{{t}}/{{login.response.body.$.token}}"),
            "the URL as written: {printed}"
        );
    }

    /// `send` and `mcp` start from the same [`State`], so this holds for them too.
    #[tokio::test]
    async fn a_run_neither_reads_nor_writes_the_globals_the_app_saved() {
        let dir = TempDir::new();
        let db = dir.0.join(crate::DB_PATH);
        let saved = Variables::from([("t".into(), "saved".into())]);
        {
            let storage = crate::storage::StorageManager::new(db.to_str().unwrap()).unwrap();
            storage.save_globals(&saved).unwrap();
        }
        let file = dir.put(
            "a.http",
            "### first\nGET http://h/{{t}}\n\n\
             ### set\nGET http://h/set\n\n> {% client.global.set('t', 'new'); %}\n\n\
             ### after\nGET http://h/{{t}}\n",
        );
        let sent = Sent::default();
        let mut out = vec![];
        run_with(&options(vec![file], None), &fake(sent.clone()), &mut out)
            .await
            .unwrap();
        let urls: Vec<String> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect();
        assert_eq!(
            urls,
            ["http://h/set", "http://h/new"],
            "first has no t to fill"
        );
        let storage = crate::storage::StorageManager::new(db.to_str().unwrap()).unwrap();
        assert_eq!(
            storage.load_globals().unwrap(),
            saved,
            "the run's t is not saved"
        );
    }

    #[test]
    fn a_folder_gives_its_http_files_by_path_and_an_empty_one_is_an_error() {
        let dir = TempDir::new();
        let b = dir.put("api/b.http", "GET http://h/b\n");
        dir.put("api/a/c.http", "GET http://h/c\n");
        dir.put("api/.git/x.http", "GET http://h/x\n");
        dir.put("api/notes.txt", "no");
        let names: Vec<String> = read_files(&[dir.0.join("api"), b.clone()])
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let api = dir.0.join("api");
        let c = api.join("a").join("c.http");
        let shown = |path: &Path| path.display().to_string();
        assert_eq!(
            names,
            [shown(&c), shown(&api.join("b.http")), shown(&b)],
            "a folder's files with one separator throughout, a file as given"
        );

        fs::create_dir_all(dir.0.join("none")).unwrap();
        let empty = read_files(&[dir.0.join("none")]).unwrap_err().to_string();
        assert!(empty.starts_with("no .http files in "), "{empty}");
        let missing = read_files(&[dir.0.join("gone.http")]).unwrap_err();
        let text = missing.to_string();
        assert!(
            text.starts_with("read ") && text.contains("gone.http"),
            "{text}"
        );
        assert_eq!(
            errors_chain(missing.as_ref()),
            text,
            "the cause, printed once"
        );
        assert!(
            missing
                .source()
                .is_some_and(|cause| cause.is::<io::Error>())
        );
    }

    fn options(paths: Vec<PathBuf>, env: Option<&str>) -> Options {
        Options {
            paths,
            env: env.map(Into::into),
            ..Options::default()
        }
    }

    #[test]
    fn the_environment_comes_from_the_env_files_next_to_the_first_path_or_those_given() {
        let dir = TempDir::new();
        let file = dir.put("api/a.http", "GET {{host}}\n");
        dir.put(
            "api/http-client.env.json",
            r#"{"dev": {"host": "h", "token": ""}, "prod": {}}"#,
        );
        dir.put(
            "api/http-client.private.env.json",
            r#"{"dev": {"token": "s"}}"#,
        );
        let dev = environment(&options(vec![file.clone()], Some("dev")))
            .unwrap()
            .unwrap();
        let values: Vec<(&str, &str)> = dev
            .variables
            .iter()
            .map(|v| (v.key.as_str(), v.value.as_str()))
            .collect();
        assert_eq!(values, [("host", "h"), ("token", "s")]);
        assert!(
            environment(&options(vec![dir.0.join("api")], Some("prod")))
                .unwrap()
                .is_some()
        );
        assert_eq!(
            environment(&options(vec![file.clone()], None)).unwrap(),
            None
        );

        let unknown = environment(&options(vec![file.clone()], Some("qa"))).unwrap_err();
        assert!(
            unknown.to_string().ends_with("(found: dev, prod)"),
            "{unknown}"
        );

        let other = dir.put("other.json", r#"{"qa": {"host": "q"}}"#);
        let given = Options {
            env_file: Some(other),
            private_env_file: Some(dir.0.join("missing.json")),
            ..options(vec![file.clone()], Some("qa"))
        };
        let missing = environment(&given).unwrap_err().to_string();
        assert!(
            missing.contains("missing.json"),
            "a file given must exist: {missing}"
        );
        let given = Options {
            private_env_file: None,
            ..given
        };
        assert!(environment(&given).unwrap().is_some());
        let none = environment(&options(vec![dir.0.join("x.http")], Some("dev"))).unwrap_err();
        assert!(none.to_string().ends_with("(found: none)"), "{none}");
    }

    #[test]
    fn env_files_are_looked_for_beside_a_file_or_in_a_folder() {
        let dir = TempDir::new();
        let file = dir.put("api/a.http", "");
        assert_eq!(env_dir(&file), dir.0.join("api"));
        assert_eq!(env_dir(&dir.0.join("api")), dir.0.join("api"));
        assert_eq!(env_dir(Path::new("a.http")), PathBuf::from("."));
    }

    #[test]
    fn env_files_are_found_in_the_nearest_folder_up_to_the_workspace_root() {
        let dir = TempDir::new();
        let file = dir.put("http/api/pets/a.http", "");
        let root = dir.0.join("http");
        let found = |path: &Path| env_folder(path, &root).unwrap();

        // None anywhere: the folder beside the file, as before.
        assert_eq!(found(&file), dir.0.join("http/api/pets"));
        dir.put("http/http-client.env.json", "{}");
        assert_eq!(
            found(&file),
            root,
            "the root itself counts, written as given"
        );
        dir.put("http/api/http-client.private.env.json", "{}");
        assert_eq!(
            found(&file),
            dir.0.join("http/api"),
            "the nearest folder holding either file"
        );
        dir.put("http/api/pets/http-client.env.json", "{}");
        assert_eq!(
            found(&file),
            dir.0.join("http/api/pets"),
            "the folder beside the file first, as given"
        );
        assert_eq!(found(&dir.0.join("http/api")), dir.0.join("http/api"));

        // Outside the root, or with no root, only the folder beside it.
        dir.put("http-client.env.json", "{}");
        let outside = dir.put("other/b.http", "");
        assert_eq!(found(&outside), dir.0.join("other"));
        let no_root = env_folder(&dir.0.join("http/api/x/c.http"), &dir.0.join("gone"));
        assert_eq!(no_root.unwrap(), dir.0.join("http/api/x"));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_reached_through_a_link_is_shown_canonical_and_a_bad_root_is_an_error() {
        let dir = TempDir::new();
        dir.put("http/api/pets/a.http", "");
        dir.put("http/api/http-client.env.json", "{}");
        let root = dir.0.join("http");
        std::os::unix::fs::symlink(dir.0.join("http/api/pets"), root.join("link")).unwrap();
        // One folder above `link` by its words is `http`, but the env files are above `pets`.
        let found = env_folder(&root.join("link/a.http"), &root).unwrap();
        assert_eq!(found, dir.0.join("http/api").canonicalize().unwrap());

        let looped = dir.0.join("loop");
        std::os::unix::fs::symlink(&looped, &looped).unwrap();
        let err = env_folder(&root.join("link/a.http"), &looped).unwrap_err();
        let err = err.to_string();
        assert!(err.starts_with("resolve ") && err.contains("loop"), "{err}");
    }

    #[test]
    fn a_found_folder_gives_both_env_files_and_the_given_ones_still_win() {
        let dir = TempDir::new();
        let file = dir.put("http/api/a.http", "GET {{host}}\n");
        dir.put("http/http-client.env.json", r#"{"dev": {"host": "h"}}"#);
        dir.put(
            "http/api/http-client.private.env.json",
            r#"{"qa": {"host": "q"}}"#,
        );
        let root = dir.0.join("http");
        let files = |shared| EnvFiles {
            shared,
            private: None,
            root: &root,
        };
        let qa = named_environment(Some("qa"), files(None), &file).unwrap();
        assert_eq!(qa.unwrap().variables[0].value, "q");
        let dev = named_environment(Some("dev"), files(None), &file).unwrap_err();
        assert!(
            dev.to_string().ends_with("(found: qa)"),
            "the shared file above the pair's folder is not read: {dev}"
        );
        let given = dir.put("given.json", r#"{"dev": {"host": "g"}}"#);
        let dev = named_environment(Some("dev"), files(Some(&given)), &file).unwrap();
        assert_eq!(dev.unwrap().variables[0].value, "g");
    }

    #[test]
    fn the_folders_searched_run_from_the_folder_up_to_the_root() {
        let root = Path::new("/w/http");
        assert_eq!(
            search_folders(Path::new("/w/http/a/b"), root),
            [
                PathBuf::from("/w/http/a/b"),
                PathBuf::from("/w/http/a"),
                PathBuf::from("/w/http")
            ]
        );
        assert_eq!(search_folders(root, root), [root.to_path_buf()]);
        assert_eq!(
            search_folders(Path::new("/w/https/a"), root),
            [PathBuf::from("/w/https/a")],
            "a sibling whose name starts like the root is outside it"
        );
        assert_eq!(search_folders(Path::new("/w"), root), [PathBuf::from("/w")]);
    }

    proptest::proptest! {
        #[test]
        fn search_folders_climb_one_level_at_a_time_and_stay_in_the_root(
            root in proptest::collection::vec("[a-z]{1,3}", 1..4),
            below in proptest::collection::vec("[a-z]{1,3}", 0..5),
            outside in "[a-z]{1,3}",
        ) {
            let root: PathBuf = std::iter::once("/".to_string()).chain(root).collect();
            let dir = below.iter().fold(root.clone(), |dir, name| dir.join(name));
            let folders = search_folders(&dir, &root);
            proptest::prop_assert_eq!(folders.len(), below.len() + 1);
            proptest::prop_assert_eq!(&folders[0], &dir);
            proptest::prop_assert_eq!(folders.last().unwrap(), &root);
            for pair in folders.windows(2) {
                proptest::prop_assert_eq!(pair[0].parent(), Some(pair[1].as_path()));
            }
            // A folder not in the root is searched alone.
            let away = root.parent().unwrap().join(format!("{outside}~"));
            proptest::prop_assert_eq!(search_folders(&away, &root), vec![away.clone()]);
        }
    }

    #[test]
    fn a_missing_default_env_file_is_none_but_an_unreadable_one_is_an_error() {
        let dir = TempDir::new();
        assert_eq!(env_text(None, &dir.0.join("none.json")).unwrap(), None);
        // A folder where the file should be: it exists, but can't be read as text.
        let err = env_text(None, &dir.0).unwrap_err().to_string();
        assert!(err.starts_with("read "), "{err}");
    }

    #[test]
    fn a_report_is_written_with_its_folder_made() {
        let dir = TempDir::new();
        let file = dir.0.join("reports/deep/r.xml");
        write_report(&file, "<x/>").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "<x/>");
        let blocked = dir.put("blocker", "");
        let err = write_report(&blocked.join("r.xml"), "x")
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("create "), "{err}");
        let err = write_report(&dir.0, "x").err().unwrap();
        assert!(err.to_string().starts_with("write report "), "{err}");
        assert!(
            err.source().is_some_and(|cause| cause.is::<io::Error>()),
            "the io::Error is kept as the cause"
        );
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[tokio::test]
    async fn main_exits_0_for_help_and_2_when_it_cannot_run() {
        assert_eq!(main(&words(&["--help"])).await, ExitCode::SUCCESS);
        assert_eq!(main(&words(&[])).await, ExitCode::from(CANNOT_RUN));
        assert_eq!(
            main(&words(&["no-such-file.http"])).await,
            ExitCode::from(CANNOT_RUN)
        );
    }

    #[tokio::test]
    async fn a_run_with_a_failed_request_exits_1_and_writes_its_report() {
        let dir = TempDir::new();
        // Port 1 on loopback refuses at once, so this needs no network.
        let file = dir.put("a.http", "### down\nGET http://127.0.0.1:1/\n");
        let report = dir.0.join("out/r.tap");
        let args = [
            file.display().to_string(),
            "--report=tap".into(),
            "--report-file".into(),
            report.display().to_string(),
        ];
        assert_eq!(main(&args).await, ExitCode::from(1));
        let tap = fs::read_to_string(&report).unwrap();
        assert!(tap.contains("not ok 1 - "), "{tap}");
    }

    #[tokio::test]
    async fn a_run_block_sends_each_request_and_a_failed_one_stops_none() {
        let dir = std::env::temp_dir().join(format!("reqtuitui-run-block-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(
            dir.join("lib/b.http"),
            "@base = http://h\n\n### login\nPOST {{base}}/login\n",
        )
        .unwrap();
        let text = "import ./lib/b.http\nimport ./gone.http\n\n### go\nrun #nope\nrun #login\nrun ./no.http\n\n### me\nGET http://h/me/{{login.response.body.$.token}}\n\n### lost\nGET http://h/{{nobody.response.body.*}}\n";
        let sent = Sent::default();
        let mut out = vec![];
        let file = dir.join("a.http").display().to_string();
        let files = [(file, text.to_string())];
        let runs = run_files(&files, None, &fake(sent.clone()), &mut out)
            .await
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let urls: Vec<String> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect();
        assert_eq!(urls, ["http://h/login", "http://h/me/t-1"]);
        let names: Vec<(&str, bool)> = runs.iter().map(|r| (r.name.as_str(), r.passed())).collect();
        assert_eq!(
            names,
            [
                ("go", false),
                ("go > login", true),
                ("go", false),
                ("me", true),
                ("lost", false)
            ]
        );
        let printed = String::from_utf8(out).unwrap();
        for part in [
            "FAIL go: not sent: run #nope: no request of that name in ./lib/b.http; ./gone.http (read ",
            "FAIL go: not sent: run ./no.http: read ",
            "no request named 'nobody' in this file or in what it imports: ./lib/b.http, ./gone.http",
        ] {
            assert!(printed.contains(part), "{part} in {printed}");
        }
    }
    /// The URLs sent, and the lines printed, running `text` under `env`.
    async fn ran(text: &str, env: Option<&str>) -> (Vec<String>, String, Vec<RequestRun>) {
        let sent = Sent::default();
        let files = [("a.http".to_string(), text.to_string())];
        let parsed = env_file::parse(env, None).unwrap().environments();
        let mut out = vec![];
        let runs = run_files(&files, parsed.first(), &fake(sent.clone()), &mut out)
            .await
            .unwrap();
        let sent = sent.lock().unwrap();
        let urls = sent.iter().map(|(url, _)| url.clone()).collect();
        (urls, String::from_utf8(out).unwrap(), runs)
    }

    #[tokio::test]
    async fn a_request_goes_out_once_per_value_of_its_lists() {
        let text = r#"### add
< {%
  client.global.set("runs", (client.global.get("runs") || "") + request.iteration());
  request.variables.set("users", [{"n": "ada"}, {"n": "bob"}, {"n": "fail"}]);
%}
GET http://h/{{$.users..n}}/{{ids}}

> {%
  client.test("took " + request.templateValue(0), () => client.assert(request.iteration() === 0));
  client.global.set("seen", (client.global.get("seen") || "") + request.templateValue(1));
%}

### after
GET http://h/{{runs}}/{{seen}}/{{add.response.body.$.token}}
"#;
        let env = r#"{"dev": {"ids": [7, 8, 9]}}"#;
        let (urls, out, runs) = ran(text, Some(env)).await;
        assert_eq!(
            urls,
            [
                "http://h/ada/7",
                "http://h/bob/8",
                "http://h/fail/9",
                "http://h/012/78/t-1"
            ],
            "a failed test or send doesn't stop the rest"
        );
        assert!(out.contains("  ok   add (1 of 3): "), "{out}");
        assert!(out.contains("    ok   took ada"), "{out}");
        assert!(out.contains("  FAIL add (2 of 3): "), "{out}");
        assert!(out.contains("  FAIL add (3 of 3): request failed"), "{out}");
        assert!(out.contains("  ok   after: "), "{out}");
        assert_eq!(run::exit_code(&runs), 1);
    }

    #[tokio::test]
    async fn lists_that_do_not_pair_up_send_nothing_and_the_rest_goes_on() {
        let text = "### add\nGET http://h/{{$.a}}/{{$.b}}\n\n### none\nGET http://h/{{$.none}}\n\n\
            ### lost\nGET http://h/{{$.a[9:]}}\n\n### after\nGET http://h/{{one}}\n";
        let env = r#"{"dev": {"a": [1, 2], "b": [1, 2, 3], "none": [], "one": ["x"]}}"#;
        let (urls, out, runs) = ran(text, Some(env)).await;
        assert_eq!(urls, ["http://h/x"]);
        for line in [
            "  FAIL add: not sent: lists used together must be the same length: {{$.a}} has 2 values, {{$.b}} has 3 values",
            "  FAIL none: not sent: {{$.none}}: the list is empty",
            "  FAIL lost: not sent: {{$.a[9:]}}: matches nothing in the variables that are set",
            "  ok   after (1 of 1): ",
        ] {
            assert!(out.contains(line), "{line}\n{out}");
        }
        assert_eq!(runs.len(), 4);
    }

    #[tokio::test]
    async fn a_list_that_shrinks_on_the_way_fails_only_the_sends_it_leaves_short() {
        let text = r#"### first
< {% if (request.iteration() === 0) client.global.set("ids", [1, 2, 3]); %}
GET http://h/{{ids}}

> {% client.global.set("ids", [1, 2]); %}
"#;
        let (urls, out, runs) = ran(text, None).await;
        assert_eq!(urls, ["http://h/1", "http://h/2"]);
        assert!(
            out.contains("  FAIL first (3 of 3): not sent: {{ids}}: the list has 2 values, so none for send 3"),
            "{out}"
        );
        assert_eq!(runs.len(), 3);
    }
}
