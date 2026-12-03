//! The thin shell around the pure core in `input.rs`: it opens the database, runs the event
//! loop, performs the core's [`Effect`]s against storage, the clipboard and the network worker,
//! and runs that worker.
//!
//! Everything that needs a real terminal or the network is passed in (a key source, a
//! `Terminal` backend, an executor), so the loop and the worker run under test as well.

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, Event};
use crossterm::execute;
use ratatui::{Terminal, backend::Backend};
use tokio::sync::mpsc;

use crate::app::{App, CurrentScreen, UiMessage, WorkMessage};
use crate::cookies::{CookieJar, unix_now};
use crate::engine::HttpManager;
use crate::errors;
use crate::input::{self, Effect, Io, UserInput};
use crate::models::{
    ApiRequest, ApiResponse, BodyType, Collection, CollectionItem, EnvVariable, Environment,
    Folder, HttpMethod, RequestBody,
};
use crate::storage::{StorageError, StorageManager};
use crate::ui;

const ROOT_WORKSPACE_ID: &str = "root_workspace";

/// Everything the app needs from outside before the terminal is taken over: the database at
/// `path`, the app restored from it, and the HTTP client. Failing here stops startup while
/// stderr is still visible.
pub fn start(
    path: &str,
) -> Result<(StorageManager, App<'static>, Arc<HttpManager>), Box<dyn Error>> {
    let (storage, app) = open(path)?;
    let http = HttpManager::new()?;
    Ok((storage, app, Arc::new(http)))
}

/// Opens (or creates) the database at `path` and restores the app from it, with a default
/// environment and workspace on first run. Cookies saved without a host by older versions
/// are removed, and the status line names them so they can be re-added.
///
/// Any load failure stops startup: falling back to defaults would hide a corrupt database,
/// and the next save would overwrite what is left of it.
pub fn open(path: &str) -> Result<(StorageManager, App<'static>), Box<dyn Error>> {
    let storage = StorageManager::new(path)?;
    let mut app = App::new(load_workspace(&storage)?, load_environments(&storage)?);
    app.clock = unix_now();
    app.cookie_jar = storage.load_cookie_jar()?.without_expired(app.clock);
    let legacy = storage.take_legacy_cookie_names()?;
    if !legacy.is_empty() {
        app.status_message = Some(legacy_cookies_message(&legacy));
    }
    Ok((storage, app))
}

/// Status line for cookies dropped by the move to host-bound cookies: they were saved with
/// no host, so there is no safe host to send them to.
fn legacy_cookies_message(names: &[String]) -> String {
    format!(
        "🍪 Removed {} saved cookie(s) with no host ({}). Cookies are now sent only to the host that set them; re-add with Ctrl+G as `host name=value`.",
        names.len(),
        names.join(", ")
    )
}

/// The saved environments, or a saved "Local Dev" one when there are none yet.
fn load_environments(storage: &StorageManager) -> Result<Vec<Environment>, StorageError> {
    let saved = storage.get_all_environments()?;
    if !saved.is_empty() {
        return Ok(saved);
    }
    let default_env = Environment {
        accept_invalid_certs: false,
        id: "env_default_1".into(),
        name: "Local Dev".into(),
        variables: vec![EnvVariable {
            key: "base_url".into(),
            value: "http://localhost:8080".into(),
            enabled: true,
        }],
    };
    // A failure stops startup like any other storage error; printing it here would be
    // wiped when the TUI takes over the terminal.
    storage.save_environment(&default_env)?;
    Ok(vec![default_env])
}

/// The saved workspace, or a sample one (not saved until the first edit) when none is saved.
fn load_workspace(storage: &StorageManager) -> Result<Collection, StorageError> {
    Ok(storage
        .get_collection(ROOT_WORKSPACE_ID)?
        .unwrap_or_else(sample_workspace))
}

fn sample_workspace() -> Collection {
    Collection {
        id: ROOT_WORKSPACE_ID.to_string(),
        name: "My Workspace".into(),
        description: None,
        items: vec![CollectionItem::Folder(Folder {
            id: "f_1".into(),
            name: "User API".into(),
            items: vec![CollectionItem::Request(ApiRequest {
                id: "1".into(),
                name: "Get JSON data".into(),
                url: "{{base_url}}/posts/1".into(),
                method: HttpMethod::GET,
                headers: Default::default(),
                query_params: Default::default(),
                body: RequestBody {
                    body_type: BodyType::None,
                    content: None,
                },
            })],
        })],
    }
}

/// Where effects go: the database, the network worker and the clipboard.
pub struct Shell<'a> {
    pub storage: &'a StorageManager,
    pub worker: mpsc::Sender<WorkMessage>,
    pub copy: fn(String) -> Result<(), String>,
}

impl Shell<'_> {
    /// Performs one effect's I/O. The inner result is the I/O's own success or failure, for
    /// [`input::after`]; the outer error means the network worker has stopped, which is fatal.
    pub async fn perform(
        &self,
        app: &App<'_>,
        io: Io,
    ) -> Result<Result<(), String>, Box<dyn Error>> {
        let result = match io {
            Io::SaveCollection => self.storage.save_collection(&app.root_collection),
            Io::SaveEnvironment(env) => self.storage.save_environment(&env),
            Io::SaveCookies => self.storage.save_cookie_jar(&app.cookie_jar),
            Io::CopyToClipboard(text) => return Ok((self.copy)(text)),
            Io::SendRequest(req, env) => return self.send(*req, env, app.cookie_jar.clone()).await,
        };
        Ok(result.map_err(|e| errors::chain(&e)))
    }

    async fn send(
        &self,
        req: ApiRequest,
        env: Option<Environment>,
        jar: CookieJar,
    ) -> Result<Result<(), String>, Box<dyn Error>> {
        let message = WorkMessage::RunRequest(req, env, jar);
        self.worker
            .send(message)
            .await
            .map(Ok)
            .map_err(|_| "network worker stopped".into())
    }

    /// Performs `effects` in order, recording each result in `app`.
    pub async fn run_effects(
        &self,
        app: &mut App<'_>,
        effects: Vec<Effect>,
    ) -> Result<(), Box<dyn Error>> {
        for effect in effects {
            let result = self.perform(app, effect.io).await?;
            input::after(app, effect.then, result);
        }
        Ok(())
    }
}

/// The event loop: draw, apply at most one key press or paste from `next_input`, then apply
/// every finished network message, until the app asks to exit.
pub async fn run<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App<'_>,
    shell: &Shell<'_>,
    worker_messages: &mut mpsc::Receiver<UiMessage>,
    mut next_input: impl FnMut() -> io::Result<Option<UserInput>>,
) -> Result<(), Box<dyn Error>> {
    while !matches!(app.current_screen, CurrentScreen::Exiting) {
        terminal.draw(|f| ui::render(f, app))?;
        if let Some(input) = next_input()? {
            app.clock = unix_now();
            let effects = input::handle(app, input);
            shell.run_effects(app, effects).await?;
        }
        while let Ok(message) = worker_messages.try_recv() {
            app.clock = unix_now();
            let effects = input::on_ui_message(app, message);
            shell.run_effects(app, effects).await?;
        }
    }
    Ok(())
}

/// The key press or paste in a terminal event; `None` for mouse, resize and focus events.
pub fn user_input(event: Event) -> Option<UserInput> {
    match event {
        Event::Key(key) => Some(UserInput::Key(key)),
        Event::Paste(text) => Some(UserInput::Paste(text)),
        _ => None,
    }
}

/// The terminal refused to turn bracketed paste on or off.
#[derive(Debug)]
pub struct PasteModeError {
    /// "turn on" or "turn off".
    action: &'static str,
    source: io::Error,
}

impl fmt::Display for PasteModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bracketed paste: {}", self.action, self.source)
    }
}

impl Error for PasteModeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// Turns on bracketed paste in the terminal `out` writes to, so a paste arrives as one
/// [`Event::Paste`] instead of as keystrokes.
pub fn enable_paste(out: &mut impl io::Write) -> Result<(), PasteModeError> {
    execute!(out, EnableBracketedPaste).map_err(|source| PasteModeError {
        action: "turn on",
        source,
    })
}

/// Turns bracketed paste off, so the shell the app returns to gets pasted text as usual.
pub fn disable_paste(out: &mut impl io::Write) -> Result<(), PasteModeError> {
    execute!(out, DisableBracketedPaste).map_err(|source| PasteModeError {
        action: "turn off",
        source,
    })
}

/// A future that runs one request.
pub type Execution = Pin<Box<dyn Future<Output = Result<ApiResponse, String>> + Send>>;

/// Runs requests with `http`, for [`run_worker`].
pub fn http_executor(
    http: Arc<HttpManager>,
) -> impl Fn(ApiRequest, Option<Environment>, CookieJar) -> Execution + Clone + Send + 'static {
    move |req, env, jar| {
        let http = Arc::clone(&http);
        Box::pin(async move {
            http.execute(req, env.as_ref(), &jar)
                .await
                .map_err(|e| errors::chain(&e))
        })
    }
}

/// The network worker: for each request it receives, reports it started, runs it with
/// `execute` concurrently with the others, and reports the result. Stops when the UI side of
/// `requests` closes.
///
/// A send to the UI fails only once the UI has dropped its receiver, i.e. the app is shutting
/// down. Nobody is left to show results then, so the worker stops instead of running more.
pub async fn run_worker<F>(
    mut requests: mpsc::Receiver<WorkMessage>,
    results: mpsc::Sender<UiMessage>,
    execute: F,
) where
    F: Fn(ApiRequest, Option<Environment>, CookieJar) -> Execution + Clone + Send + 'static,
{
    while let Some(WorkMessage::RunRequest(req, env, jar)) = requests.recv().await {
        let id = req.id.clone();
        if results
            .send(UiMessage::RequestStarted(id.clone()))
            .await
            .is_err()
        {
            return;
        }
        let (results, execute) = (results.clone(), execute.clone());
        tokio::spawn(async move {
            let result = execute(req, env, jar).await;
            // Err means the UI is gone (see above); this task ends either way.
            results
                .send(UiMessage::RequestCompleted(id, result))
                .await
                .ok();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use std::collections::HashMap;

    /// A database directory that is deleted when dropped.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("reqtuitui-shell-{}", uuid::Uuid::new_v4())))
        }
        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn copy_ok(_: String) -> Result<(), String> {
        Ok(())
    }

    fn copy_fails(_: String) -> Result<(), String> {
        Err("no display".into())
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn sample_request(id: &str) -> ApiRequest {
        let CollectionItem::Folder(folder) = &sample_workspace().items[0] else {
            unreachable!()
        };
        let CollectionItem::Request(req) = &folder.items[0] else {
            unreachable!()
        };
        ApiRequest {
            id: id.to_string(),
            ..req.clone()
        }
    }

    fn response(body: &str) -> ApiResponse {
        ApiResponse {
            status_code: 200,
            headers: Vec::new(),
            body: body.to_string(),
            duration_ms: 1,
            url: "http://localhost/".to_string(),
        }
    }

    #[test]
    fn first_open_creates_default_environment_and_sample_workspace() {
        let dir = TempDir::new();
        let (storage, app) = open(dir.path()).unwrap();
        assert_eq!(app.environments[0].name, "Local Dev");
        assert_eq!(
            storage.get_all_environments().unwrap().len(),
            1,
            "default env is saved"
        );
        assert_eq!(app.root_collection.name, "My Workspace");
        assert!(storage.get_collection(ROOT_WORKSPACE_ID).unwrap().is_none());
        assert!(app.cookie_jar.cookies().is_empty());
        assert!(
            app.clock > 0,
            "the clock is read before expired cookies are dropped"
        );
    }

    #[test]
    fn reopen_restores_saved_state() {
        let dir = TempDir::new();
        {
            let (storage, mut app) = open(dir.path()).unwrap();
            app.root_collection.name = "Mine".into();
            storage.save_collection(&app.root_collection).unwrap();
            let mut extra = app.environments[0].clone();
            extra.id = "e2".into();
            storage.save_environment(&extra).unwrap();
            let jar = CookieJar::from_lines(["example.com sid=1"], 0).unwrap();
            storage.save_cookie_jar(&jar).unwrap();
        }
        let (_storage, app) = open(dir.path()).unwrap();
        assert_eq!(app.root_collection.name, "Mine");
        assert_eq!(app.environments.len(), 2);
        assert_eq!(app.cookie_jar.to_lines(0), ["example.com sid=1; Path=/"]);
    }

    #[test]
    fn open_removes_cookies_saved_without_a_host_and_names_them() {
        let dir = TempDir::new();
        {
            // The format older versions wrote: a name → value map with no host.
            let db = sled::open(dir.path()).unwrap();
            db.open_tree("collections")
                .unwrap()
                .insert("global_cookies", br#"{"sid":"1"}"#.to_vec())
                .unwrap();
            db.flush().unwrap();
        }

        let (storage, app) = open(dir.path()).unwrap();
        assert_eq!(
            app.status_message.as_deref(),
            Some(legacy_cookies_message(&["sid".into()]).as_str())
        );
        assert!(app.cookie_jar.cookies().is_empty());
        drop(storage);

        let (_storage, app) = open(dir.path()).unwrap();
        assert_ne!(
            app.status_message.as_deref(),
            Some(legacy_cookies_message(&[]).as_str()),
            "with nothing left to remove, the status line says nothing about it"
        );
    }

    #[test]
    fn the_legacy_cookie_message_counts_and_names_what_was_removed() {
        assert_eq!(
            legacy_cookies_message(&["a".into(), "sid".into()]),
            "🍪 Removed 2 saved cookie(s) with no host (a, sid). Cookies are now sent only to the host that set them; re-add with Ctrl+G as `host name=value`."
        );
    }

    #[test]
    fn start_opens_the_database_and_builds_the_client() {
        let dir = TempDir::new();
        let (storage, app, _http) = start(dir.path()).unwrap();
        assert_eq!(app.root_collection.name, "My Workspace");
        assert_eq!(storage.get_all_environments().unwrap().len(), 1);
    }

    #[test]
    fn start_fails_when_open_does() {
        let dir = TempDir::new();
        let _first = open(dir.path()).unwrap();
        assert!(start(dir.path()).is_err());
    }

    #[test]
    fn open_fails_on_a_corrupt_workspace_instead_of_replacing_it() {
        let dir = TempDir::new();
        {
            let db = sled::open(dir.path()).unwrap();
            db.open_tree("collections")
                .unwrap()
                .insert(ROOT_WORKSPACE_ID, b"not json".to_vec())
                .unwrap();
            db.flush().unwrap();
        }

        let err = open(dir.path())
            .err()
            .expect("a corrupt workspace must not load");

        assert!(
            err.to_string()
                .starts_with("load collection \"root_workspace\": "),
            "{err}"
        );
    }

    #[test]
    fn open_fails_when_database_is_locked() {
        let dir = TempDir::new();
        let _first = open(dir.path()).unwrap();
        assert!(
            open(dir.path()).is_err(),
            "sled allows one process per database"
        );
    }

    #[tokio::test]
    async fn perform_saves_copies_and_sends() {
        let dir = TempDir::new();
        let (storage, mut app) = open(dir.path()).unwrap();
        let (worker, mut requests) = mpsc::channel(4);
        let shell = Shell {
            storage: &storage,
            worker,
            copy: copy_ok,
        };

        app.root_collection.name = "Saved".into();
        assert_eq!(
            shell.perform(&app, Io::SaveCollection).await.unwrap(),
            Ok(())
        );
        let saved = storage.get_collection(ROOT_WORKSPACE_ID).unwrap().unwrap();
        assert_eq!(saved.name, "Saved");

        let mut env = app.environments[0].clone();
        env.name = "Renamed".into();
        assert_eq!(
            shell.perform(&app, Io::SaveEnvironment(env)).await.unwrap(),
            Ok(())
        );
        assert_eq!(storage.get_all_environments().unwrap()[0].name, "Renamed");

        app.cookie_jar = CookieJar::from_lines(["example.com c=1"], 0).unwrap();
        assert_eq!(shell.perform(&app, Io::SaveCookies).await.unwrap(), Ok(()));
        assert_eq!(storage.load_cookie_jar().unwrap(), app.cookie_jar);

        let copied = shell
            .perform(&app, Io::CopyToClipboard("x".into()))
            .await
            .unwrap();
        assert_eq!(copied, Ok(()));

        let send = Io::SendRequest(Box::new(sample_request("s1")), None);
        assert_eq!(shell.perform(&app, send).await.unwrap(), Ok(()));
        // `try_recv`, not `recv`: `perform` has returned, so the request is already queued,
        // and a send that never happened fails here instead of waiting forever.
        let WorkMessage::RunRequest(sent, _, jar) = requests.try_recv().expect("request sent");
        assert_eq!(sent.id, "s1");
        assert_eq!(jar, app.cookie_jar, "the worker gets a snapshot of the jar");
    }

    #[tokio::test]
    async fn perform_reports_copy_failure_and_stopped_worker() {
        let dir = TempDir::new();
        let (storage, app) = open(dir.path()).unwrap();
        let (worker, requests) = mpsc::channel(1);
        drop(requests);
        let shell = Shell {
            storage: &storage,
            worker,
            copy: copy_fails,
        };
        let copied = shell
            .perform(&app, Io::CopyToClipboard("x".into()))
            .await
            .unwrap();
        assert_eq!(copied, Err("no display".to_string()));
        let send = Io::SendRequest(Box::new(sample_request("s1")), None);
        assert!(
            shell.perform(&app, send).await.is_err(),
            "a stopped worker is fatal"
        );
    }

    #[tokio::test]
    async fn run_effects_records_results_and_stops_on_fatal_error() {
        let dir = TempDir::new();
        let (storage, mut app) = open(dir.path()).unwrap();
        let (worker, requests) = mpsc::channel(1);
        let shell = Shell {
            storage: &storage,
            worker,
            copy: copy_fails,
        };
        app.active_response = Some(response("body"));
        let effects = input::step(&mut app, key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        shell.run_effects(&mut app, effects).await.unwrap();
        assert_eq!(
            app.status_message.as_deref(),
            Some("Copy failed: no display")
        );

        drop(requests);
        let effects = input::step(&mut app, key(KeyCode::Down, KeyModifiers::NONE));
        assert!(effects.is_empty());
        app.expanded_folders.insert("f_1".into());
        app.selected_node_idx = 1;
        let effects = input::step(&mut app, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(shell.run_effects(&mut app, effects).await.is_err());
    }

    #[tokio::test]
    async fn run_loop_applies_keys_and_worker_messages_until_quit() {
        let dir = TempDir::new();
        let (storage, mut app) = open(dir.path()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let (results, mut messages) = mpsc::channel(4);
        let shell = Shell {
            storage: &storage,
            worker,
            copy: copy_ok,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        // A finished request arrives for row 1, and the user creates a request, then quits.
        app.active_request_id = Some("1".into());
        results
            .send(UiMessage::RequestCompleted(
                "1".into(),
                Ok(response("pong")),
            ))
            .await
            .unwrap();
        let mut keys = vec![
            Some(UserInput::Key(key(KeyCode::Char('q'), KeyModifiers::NONE))),
            None,
            // A paste in the sidebar types nothing: its `q` would otherwise quit here.
            Some(UserInput::Paste("q".into())),
            Some(UserInput::Key(key(
                KeyCode::Char('n'),
                KeyModifiers::CONTROL,
            ))),
        ];
        // Running out of keys is an error, so a `q` that stops quitting fails the test
        // instead of looping forever.
        run(&mut terminal, &mut app, &shell, &mut messages, || {
            keys.pop()
                .ok_or_else(|| io::Error::other("the test ran out of keys before the app quit"))
        })
        .await
        .unwrap();

        assert!(matches!(app.current_screen, CurrentScreen::Exiting));
        assert_eq!(app.responses["1"].body, "pong");
        let saved = storage.get_collection(ROOT_WORKSPACE_ID).unwrap().unwrap();
        assert_eq!(saved.items.len(), 2, "Ctrl+N's new request was saved");
    }

    #[tokio::test]
    async fn run_loop_stops_on_key_source_error() {
        let dir = TempDir::new();
        let (storage, mut app) = open(dir.path()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let (_results, mut messages) = mpsc::channel(1);
        let shell = Shell {
            storage: &storage,
            worker,
            copy: copy_ok,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let result = run(&mut terminal, &mut app, &shell, &mut messages, || {
            Err(io::Error::other("tty gone"))
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "tty gone");
    }

    #[test]
    fn user_input_keeps_keys_and_pastes() {
        let k = key(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(user_input(Event::Key(k)), Some(UserInput::Key(k)));
        assert_eq!(
            user_input(Event::Paste("a\nb".into())),
            Some(UserInput::Paste("a\nb".into()))
        );
        assert_eq!(user_input(Event::FocusGained), None);
    }

    /// A terminal that takes no output.
    struct Closed;

    impl io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("terminal closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn paste_mode_is_turned_on_and_off_with_the_terminal_codes() {
        let mut out = Vec::new();
        enable_paste(&mut out).unwrap();
        disable_paste(&mut out).unwrap();
        assert_eq!(out, b"\x1b[?2004h\x1b[?2004l");
    }

    #[test]
    fn a_terminal_that_refuses_paste_mode_is_an_error() {
        let on = enable_paste(&mut Closed).unwrap_err();
        assert_eq!(on.to_string(), "turn on bracketed paste: terminal closed");
        let off = disable_paste(&mut Closed).unwrap_err();
        assert_eq!(off.to_string(), "turn off bracketed paste: terminal closed");
    }

    #[test]
    fn a_paste_mode_error_names_the_change_and_keeps_its_cause() {
        let e = PasteModeError {
            action: "turn on",
            source: io::Error::other("not a tty"),
        };
        assert_eq!(e.to_string(), "turn on bracketed paste: not a tty");
        assert_eq!(e.source().unwrap().to_string(), "not a tty");
    }

    fn echo(req: ApiRequest, _env: Option<Environment>, _jar: CookieJar) -> Execution {
        Box::pin(async move {
            if req.url.contains("fail") {
                Err("refused".to_string())
            } else {
                Ok(response(&req.id))
            }
        })
    }

    #[tokio::test]
    async fn worker_reports_start_and_result_for_each_request() {
        let (to_worker, requests) = mpsc::channel(4);
        let (results, mut from_worker) = mpsc::channel(8);
        let worker = tokio::spawn(run_worker(requests, results, echo));

        let mut failing = sample_request("b");
        failing.url = "http://fail".into();
        for req in [sample_request("a"), failing] {
            to_worker
                .send(WorkMessage::RunRequest(req, None, CookieJar::default()))
                .await
                .unwrap();
        }
        drop(to_worker);
        worker.await.unwrap();

        let mut started = vec![];
        let mut completed = HashMap::new();
        while let Some(message) = from_worker.recv().await {
            match message {
                UiMessage::RequestStarted(id) => started.push(id),
                UiMessage::RequestCompleted(id, result) => {
                    completed.insert(id, result.map(|r| r.body));
                }
            }
        }
        assert_eq!(started, ["a", "b"]);
        assert_eq!(completed["a"], Ok("a".to_string()));
        assert_eq!(completed["b"], Err("refused".to_string()));
    }

    #[tokio::test]
    async fn worker_stops_once_the_ui_is_gone() {
        let (to_worker, requests) = mpsc::channel(1);
        let (results, from_worker) = mpsc::channel(1);
        drop(from_worker);
        let worker = tokio::spawn(run_worker(requests, results, echo));

        to_worker
            .send(WorkMessage::RunRequest(
                sample_request("a"),
                None,
                CookieJar::default(),
            ))
            .await
            .unwrap();

        // The worker returns although `to_worker` is still open.
        tokio::time::timeout(std::time::Duration::from_secs(5), worker)
            .await
            .expect("worker kept running after the UI closed")
            .unwrap();
    }

    #[tokio::test]
    async fn http_executor_reports_connection_errors() {
        let execute = http_executor(Arc::new(HttpManager::new().unwrap()));
        let mut req = sample_request("x");
        req.url = "http://127.0.0.1:1/".into(); // nothing listens on port 1
        assert!(execute(req, None, CookieJar::default()).await.is_err());
    }
}
