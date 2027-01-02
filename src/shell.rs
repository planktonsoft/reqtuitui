//! The thin shell around the pure core in `input.rs`: it opens the database, runs the event
//! loop, performs the core's [`Effect`]s against storage, the clipboard and the network worker,
//! and runs that worker.
//!
//! Everything that needs a real terminal or the network is passed in (a key source, a
//! `Terminal` backend, an executor), so the loop and the worker run under test as well.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::{Terminal, backend::Backend, layout::Position};
use tokio::sync::mpsc;

use crate::app::{App, CurrentScreen, LiveNews, Pending, UiMessage, WorkMessage};
use crate::config;
use crate::cookies::{CookieJar, unix_now};
use crate::curl_export;
use crate::dynamic;
use crate::engine::HttpManager;
use crate::engine::{Streamed, Tap};
use crate::env_file::{self, EnvFiles};
use crate::errors;
use crate::handler::{self, HandlerOutcome, Scope};
use crate::history_store::{self, HistoryStore};
use crate::input::{self, Effect, Io, Output, UserInput};
use crate::key_events;
use crate::live_socket::{Command, Ending, Happened};
use crate::models::{
    ApiRequest, ApiResponse, BodyType, Collection, CollectionItem, EnvVariable, Environment,
    Folder, HttpMethod, RequestBody,
};
use crate::mouse::{Gesture, Mouse};
use crate::prerequest;
use crate::save_response;
use crate::sign_in_flow::Asker;
use crate::storage::{StorageError, StorageManager};
use crate::stream;
use crate::ui;
use crate::value_lists::Variables;
use crate::workspace::{self, LoadError, Snapshot};
use crate::workspace_dir::{self, SaveError, Workspace, WorkspaceIoError};

/// What `start` gives the app: the database, the app restored and themed, the workspace directory,
/// the request history and the HTTP client.
pub struct Started {
    pub storage: StorageManager,
    pub app: App<'static>,
    pub workspace: Workspace,
    pub history: HistoryStore,
    pub http: Arc<HttpManager>,
}

/// Where the app finds what it needs: the database, the folder of `.http` files, the
/// project (the directory the app starts in), the user's data directory, which holds
/// the request history, and reqtuitui's config folder, which holds the settings and the
/// user's themes. The project and data directory are as looked up, so a failed lookup is
/// reported here; a missing config folder means no settings.
pub struct Places {
    pub db: String,
    pub root: PathBuf,
    pub project: io::Result<PathBuf>,
    pub data: Option<PathBuf>,
    pub config: Option<PathBuf>,
}

/// Everything the app needs from outside before the terminal is taken over: the database,
/// the requests, the app restored from both, the request history and the HTTP client.
/// Failing here stops startup while stderr is still visible.
pub fn start(places: Places) -> Result<Started, Box<dyn Error>> {
    // First, so a bad setting stops the app before it opens anything.
    let settings = config::load(places.config.as_deref(), &|name| std::env::var(name).ok())?;
    let (storage, mut app, workspace) = open(&places.db, &places.root)?;
    app.set_theme(settings.theme);
    app.keymap = settings.keymap;
    app.mouse = settings.mouse;
    let history = open_history(places.project, places.data)?;
    let http = Arc::new(HttpManager::new()?);
    Ok(Started {
        storage,
        app,
        workspace,
        history,
        http,
    })
}

/// Opens (or creates) the database at `db`, reads the `.http` files under `root`, and
/// restores the app from both, with a default environment and a sample workspace on first
/// run. Cookies saved without a host by older versions are removed, and the status line
/// names them so they can be re-added; requests that can't be read are named there too.
///
/// Any other load failure stops startup: falling back to defaults would hide a corrupt
/// database, and the next save would overwrite what is left of it.
pub fn open(
    db: &str,
    root: &Path,
) -> Result<(StorageManager, App<'static>, Workspace), Box<dyn Error>> {
    let storage = StorageManager::new(db)?;
    let (app, workspace) = restore(&storage, root)?;
    Ok((storage, app, workspace))
}

/// The app and workspace [`open`] restores from the open `storage` and the `.http` files
/// under `root`.
fn restore(
    storage: &StorageManager,
    root: &Path,
) -> Result<(App<'static>, Workspace), Box<dyn Error>> {
    let (tree, snapshot, unread) = load_workspace(root)?;
    let env_files = read_env_files(root)?;
    let workspace = Workspace::new(root.to_path_buf(), snapshot, env_files.clone());
    let (tree, moved) = with_old_workspace(storage, &workspace, tree)?;
    let (envs, envs_moved) = environments(storage, &workspace, &env_files, root)?;
    let mut app = App::new(tree, envs);
    let legacy = restore_cookies(storage, &mut app)?;
    let unread_globals = restore_globals(storage, &mut app);
    let news = startup_status(&legacy, &unread, moved_message(moved, envs_moved));
    app.status_message = joined([news, unread_globals]).or(app.status_message.take());
    Ok((app, workspace))
}

/// `lines` that are there, in one status line; none when none is there.
fn joined(lines: [Option<String>; 2]) -> Option<String> {
    lines
        .into_iter()
        .flatten()
        .reduce(|a, b| format!("{a} {b}"))
}

/// What moved from the database at startup, in one status line.
fn moved_message(requests: Option<String>, environments: Option<String>) -> Option<String> {
    joined([requests, environments])
}

/// Puts the saved cookie jar, less its expired cookies, in `app`, giving the names of the
/// cookies older versions saved without a host, which it removes.
fn restore_cookies(storage: &StorageManager, app: &mut App) -> Result<Vec<String>, StorageError> {
    app.clock = unix_now();
    app.cookie_jar = storage.load_cookie_jar()?.without_expired(app.clock);
    storage.take_legacy_cookie_names()
}

/// Puts the project's saved globals in `app`. Globals that can't be read don't stop the
/// app, which starts with none: the status line it gives says so, with the cause.
fn restore_globals(storage: &StorageManager, app: &mut App) -> Option<String> {
    match storage.load_globals() {
        Ok(globals) => {
            app.globals = globals;
            None
        }
        Err(e) => Some(format!("❌ Globals not read, starting with none: {e}")),
    }
}

/// `tree`, or the workspace older versions saved in the database, moved to files, with
/// the status line the move leaves.
fn with_old_workspace(
    storage: &StorageManager,
    workspace: &Workspace,
    tree: Collection,
) -> Result<(Collection, Option<String>), Box<dyn Error>> {
    match old_workspace(storage, workspace)? {
        Some(old) => {
            let moved = move_to_files(storage, workspace, &old)?;
            Ok((old, Some(moved)))
        }
        None => Ok((tree, None)),
    }
}

/// The workspace older versions saved in the database, if the directory has no `.http`
/// files to take its place.
fn old_workspace(
    storage: &StorageManager,
    workspace: &Workspace,
) -> Result<Option<Collection>, StorageError> {
    match workspace.is_empty() {
        true => storage.get_collection(workspace::ROOT_ID),
        false => Ok(None),
    }
}

/// The status line to start with, if startup has something to say; the most important
/// news last wins.
fn startup_status(
    legacy_cookies: &[String],
    unread: &[LoadError],
    moved: Option<String>,
) -> Option<String> {
    let cookies = (!legacy_cookies.is_empty()).then(|| legacy_cookies_message(legacy_cookies));
    let unread = (!unread.is_empty()).then(|| unread_requests_message(unread));
    moved.or(unread).or(cookies)
}

/// Saves `old`, the workspace from the database, as `.http` files, then removes it from the
/// database, so it moves once. Ok is the status line to show.
///
/// A tree files can't hold yet (two folders with one name, say) is not a startup error: the
/// app opens on the database's tree with the reason in the status line, and the next save
/// that succeeds writes the files; the database then keeps an unused copy. A write that
/// fails is an error.
fn move_to_files(
    storage: &StorageManager,
    workspace: &Workspace,
    old: &Collection,
) -> Result<String, Box<dyn Error>> {
    match workspace.save(old) {
        Ok(()) => {
            storage.remove_collection(workspace::ROOT_ID)?;
            Ok("📦 Requests moved from the database to .http files in ./http.".into())
        }
        Err(SaveError::Render(e)) => Ok(format!(
            "❗ Requests not moved to .http files yet: {e}. Fix it here, then save."
        )),
        Err(e @ SaveError::Io(_)) => Err(e.into()),
    }
}

/// Status line for requests left out of the tree. They stay in their files untouched.
fn unread_requests_message(unread: &[LoadError]) -> String {
    let list: Vec<String> = unread.iter().map(ToString::to_string).collect();
    format!(
        "❗ {} request(s) not loaded, left in their files as they are: {}",
        unread.len(),
        list.join("; ")
    )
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

/// `path` from the current folder, so a client certificate path copied into a curl
/// command works from any folder.
pub(crate) fn absolute(path: &Path) -> Result<PathBuf, Box<dyn Error>> {
    std::path::absolute(path)
        .map_err(|e| format!("find the absolute path of {}: {e}", path.display()).into())
}

/// The env files under `root`, read.
fn read_env_files(root: &Path) -> Result<EnvFiles, Box<dyn Error>> {
    let (shared, private) = workspace_dir::read_env_files(root)?;
    Ok(env_file::parse(shared.as_deref(), private.as_deref())?)
}

/// The environments in the env files. With none there, those older versions saved in the
/// database are moved to the files once, with the status line the move leaves; with none
/// anywhere, a "Local Dev" one, not saved until it is edited.
fn environments(
    storage: &StorageManager,
    workspace: &Workspace,
    files: &EnvFiles,
    root: &Path,
) -> Result<(Vec<Environment>, Option<String>), Box<dyn Error>> {
    if *files != EnvFiles::default() {
        let dir = absolute(root)?;
        let envs = files.environments_in(&dir, &dir);
        let envs = crate::client_cert::with_variables(envs, |name| std::env::var(name).ok());
        return Ok((envs, None));
    }
    let old = storage.get_all_environments()?;
    if old.is_empty() {
        return Ok((vec![local_dev()], None));
    }
    let moved = all_private(old);
    workspace.save_environments(&moved)?;
    storage.remove_environments()?;
    Ok((moved, Some(ENVIRONMENTS_MOVED.into())))
}

const ENVIRONMENTS_MOVED: &str = "🔐 Environments moved to ./http/http-client.env.json, with every value in the git-ignored http-client.private.env.json; move values that aren't secret above '# private' to share them.";

/// `envs` with every variable private and the name as the id. Older versions had no
/// secret flag, so a value could be a token: it must not land in a file that is committed.
fn all_private(envs: Vec<Environment>) -> Vec<Environment> {
    envs.into_iter()
        .map(|env| Environment {
            id: env.name.clone(),
            variables: env
                .variables
                .into_iter()
                .map(|v| EnvVariable { private: true, ..v })
                .collect(),
            ..env
        })
        .collect()
}

fn local_dev() -> Environment {
    Environment {
        client_certificate: None,
        structured: Default::default(),
        auth: Default::default(),
        accept_invalid_certs: false,
        id: "Local Dev".into(),
        name: "Local Dev".into(),
        variables: vec![EnvVariable {
            key: "base_url".into(),
            value: "http://localhost:8080".into(),
            enabled: true,
            private: false,
        }],
    }
}

/// The requests in the `.http` files under `root`, or a sample workspace (not saved until
/// the first edit) when there are none.
fn load_workspace(root: &Path) -> Result<(Collection, Snapshot, Vec<LoadError>), WorkspaceIoError> {
    let files = workspace_dir::scan(root)?;
    if files.is_empty() {
        return Ok((sample_workspace(), Snapshot::default(), vec![]));
    }
    Ok(workspace::load(WORKSPACE_NAME, files))
}

/// The tree's root name. The root folder is the workspace directory, `./http`.
const WORKSPACE_NAME: &str = "My Workspace";

fn sample_workspace() -> Collection {
    Collection {
        id: workspace::ROOT_ID.to_string(),
        name: WORKSPACE_NAME.into(),
        description: None,
        items: vec![CollectionItem::Folder(Folder {
            id: "f_1".into(),
            name: "User API".into(),
            items: vec![CollectionItem::Request(ApiRequest {
                in_place: Default::default(),
                imports: vec![],
                id: "1".into(),
                name: "Get JSON data".into(),
                url: "{{base_url}}/posts/1".into(),
                method: HttpMethod::GET,
                headers: Default::default(),
                response_handlers: vec![],
                pre_request: vec![],
                body: RequestBody {
                    body_type: BodyType::None,
                    content: None,
                },
                save_to: None,
                directives: Default::default(),
            })],
        })],
    }
}

/// The history of `project`, in the user's `data` directory. The project is canonical, so
/// one folder reached through a symlink has one history.
fn open_history(
    project: io::Result<PathBuf>,
    data: Option<PathBuf>,
) -> Result<HistoryStore, Box<dyn Error>> {
    let project = project
        .and_then(|dir| dir.canonicalize())
        .map_err(|e| format!("find the current directory: {e}"))?;
    let data = data.ok_or("find the user's data directory for request history")?;
    let dir = history_store::project_dir(&data, &project);
    Ok(HistoryStore::open(&dir, &project)?)
}

/// `result` with its error as the full chain of causes, for the status line.
fn chained<T, E: Error + 'static>(result: Result<T, E>) -> Result<T, String> {
    result.map_err(|e| errors::chain(&e))
}

/// `envs` with `env` in place of the one with its id, or added after them.
fn with_saved(envs: &[Environment], env: Environment) -> Vec<Environment> {
    let mut all = envs.to_vec();
    match all.iter_mut().find(|e| e.id == env.id) {
        Some(old) => *old = env,
        None => all.push(env),
    }
    all
}

/// Where effects go: the database, the workspace directory, the request history, the
/// network worker and the clipboard.
pub struct Shell<'a> {
    pub storage: &'a StorageManager,
    pub workspace: &'a Workspace,
    pub history: &'a HistoryStore,
    pub worker: mpsc::Sender<WorkMessage>,
    pub copy: fn(String) -> Result<(), String>,
    /// Opens a web page in the user's browser.
    pub open: fn(&str) -> Result<(), String>,
    /// Edits `text` in the user's editor, with the terminal handed over to it, as a file
    /// ending in the given extension.
    pub edit: &'a dyn Fn(&str, &str) -> Result<String, String>,
    /// Has the terminal report the mouse to the app, or keep it for selecting text.
    pub capture_mouse: &'a dyn Fn(bool) -> Result<(), String>,
}

/// Writes `bytes` to the file at `path`, byte for byte. A file already there is replaced only
/// when `replace` is set; otherwise it is left alone and the result says so. Creating the
/// file only if it is new is one step, so a file that appears meanwhile is never overwritten.
fn write_file(path: &Path, bytes: &[u8], replace: bool) -> Result<Output, String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if replace {
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    match options.open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(Output::Exists),
        Err(e) => Err(format!("open {}: {e}", path.display())),
        Ok(mut file) => file
            .write_all(bytes)
            .map(|()| Output::Nothing)
            .map_err(|e| format!("write {}: {e}", path.display())),
    }
}

/// The message that hands `io`, an effect for the network worker, to it; a request goes
/// with a snapshot of the cookie jar.
fn worker_message(app: &App<'_>, io: Io) -> WorkMessage {
    match io {
        Io::SendRequest(req, env) => {
            let scope = input::handler_scope(app, &req.id);
            WorkMessage::RunRequest(req, env, app.cookie_jar.clone(), scope)
        }
        Io::RunHandlers {
            id,
            handlers,
            response,
            scope,
        } => WorkMessage::RunHandlers {
            id,
            handlers,
            response,
            scope,
        },
        Io::RunPreRequest {
            pending,
            seen,
            globals,
        } => WorkMessage::PreRequest {
            pending,
            seen,
            globals,
        },
        other => live_message(other),
    }
}

/// The message that hands `io`, an effect on an open socket or a stream, to the worker.
fn live_message(io: Io) -> WorkMessage {
    match io {
        Io::OpenSocket {
            serial,
            request,
            env,
        } => WorkMessage::OpenSocket {
            serial,
            request,
            env,
        },
        Io::SocketCommand {
            id,
            serial,
            command,
        } => WorkMessage::SocketCommand {
            id,
            serial,
            command,
        },
        Io::StopStream { id, serial } => WorkMessage::StopStream { id, serial },
        other => unreachable!("not a worker effect: {other:?}"),
    }
}

impl Shell<'_> {
    /// Performs one effect's I/O. The inner result is the I/O's own success or failure, for
    /// [`input::after`]; the outer error means the network worker has stopped, which is fatal.
    pub async fn perform(
        &self,
        app: &App<'_>,
        io: Io,
    ) -> Result<Result<Output, String>, Box<dyn Error>> {
        let done = |result: Result<(), String>| Ok(result.map(Output::from));
        match io {
            Io::SaveCollection | Io::SaveEnvironment(_) | Io::SaveCookies | Io::SaveGlobals => {
                done(self.save_io(app, io))
            }
            Io::CopyToClipboard(_) | Io::CopyFilledCurl { .. } => done(self.copy_io(app, io)),
            Io::SendRequest(..)
            | Io::OpenSocket { .. }
            | Io::SocketCommand { .. }
            | Io::StopStream { .. }
            | Io::RunHandlers { .. }
            | Io::RunPreRequest { .. } => self.work_io(app, io).await,
            Io::RecordHistory(..) | Io::LoadHistory(_) => Ok(self.history_io(io)),
            Io::EditText { .. } | Io::CaptureMouse(_) | Io::OpenBrowser(_) => {
                Ok(self.terminal_io(io))
            }
            Io::WriteFile { .. } | Io::SaveResponse { .. } => Ok(file_io(io)),
        }
    }

    /// Hands an effect to the worker, except a request whose environment's key is locked:
    /// then says so, and sends nothing.
    async fn work_io(
        &self,
        app: &App<'_>,
        io: Io,
    ) -> Result<Result<Output, String>, Box<dyn Error>> {
        if let Io::SendRequest(_, Some(env)) | Io::OpenSocket { env: Some(env), .. } = &io
            && let Some(lock) = locked(env)
        {
            return Ok(Ok(Output::Locked(lock)));
        }
        Ok(self.send(worker_message(app, io)).await?.map(Output::from))
    }

    /// Performs an effect on the terminal or the desktop around it: handing the terminal to
    /// the user's editor, taking or letting go of the mouse, or opening a page.
    fn terminal_io(&self, io: Io) -> Result<Output, String> {
        match io {
            Io::EditText { text, extension } => (self.edit)(&text, extension).map(Output::Text),
            Io::CaptureMouse(on) => (self.capture_mouse)(on).map(Output::from),
            Io::OpenBrowser(url) => (self.open)(&url).map(Output::from),
            other => unreachable!("not a terminal effect: {other:?}"),
        }
    }

    /// Saves what an effect names: the collection, an environment, the cookie jar or the
    /// globals.
    fn save_io(&self, app: &App<'_>, io: Io) -> Result<(), String> {
        match io {
            Io::SaveCollection => chained(self.workspace.save(&app.root_collection)),
            Io::SaveEnvironment(env) => {
                let envs = with_saved(&app.environments, env);
                chained(self.workspace.save_environments(&envs))
            }
            Io::SaveCookies => chained(self.storage.save_cookie_jar(&app.cookie_jar)),
            Io::SaveGlobals => chained(self.storage.save_globals(&app.globals)),
            other => unreachable!("not a save effect: {other:?}"),
        }
    }

    /// Copies an effect's text to the clipboard. A filled curl command is built here, as
    /// the jar's cookies depend on the clock.
    fn copy_io(&self, app: &App<'_>, io: Io) -> Result<(), String> {
        let text = match io {
            Io::CopyToClipboard(text) => text,
            Io::CopyFilledCurl {
                request,
                env,
                insecure,
            } => {
                // curl can't draw values, so the copy carries one of each. They are drawn
                // first, as a send does, so env values and Basic auth carry them too.
                let (request, env) = dynamic::for_send(*request, env, &mut dynamic::Live::now())?;
                let mut filled =
                    curl_export::filled(request, env.as_ref(), &app.cookie_jar, unix_now());
                filled.url = crate::sent_url::sent(&filled.url);
                let name = filled.name.clone();
                let sent =
                    crate::export::over_http(filled).map_err(|why| format!("{name}: {why}"))?;
                let certificate = env.as_ref().and_then(|env| env.client_certificate.as_ref());
                curl_export::command(&sent, insecure, certificate)
            }
            other => unreachable!("not a copy effect: {other:?}"),
        };
        (self.copy)(text)
    }

    /// Performs an effect on the request history.
    fn history_io(&self, io: Io) -> Result<Output, String> {
        match io {
            Io::RecordHistory(key, entry) => {
                chained(self.history.record(&key, &entry)).map(Output::from)
            }
            Io::LoadHistory(key) => chained(self.history.load(&key)).map(Output::History),
            other => unreachable!("not a history effect: {other:?}"),
        }
    }

    async fn send(&self, message: WorkMessage) -> Result<Result<(), String>, Box<dyn Error>> {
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
            apply_input(terminal, app, shell, input).await?;
        }
        while let Ok(message) = worker_messages.try_recv() {
            app.clock = unix_now();
            let effects = input::on_ui_message(app, message);
            shell.run_effects(app, effects).await?;
        }
    }
    Ok(())
}

/// Performs the effects of one key press or paste.
async fn apply_input<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App<'_>,
    shell: &Shell<'_>,
    input: UserInput,
) -> Result<(), Box<dyn Error>> {
    app.clock = unix_now();
    let effects = input::handle(app, input);
    let redraw = effects.iter().any(|effect| effect.io.takes_the_terminal());
    shell.run_effects(app, effects).await?;
    if redraw {
        // Another program drew on the screen; the next draw must repaint all of it, not
        // only what changed since the app last drew.
        terminal.clear()?;
    }
    Ok(())
}

/// The key press, paste, click or scroll in a terminal event, which came at `ms`
/// milliseconds; `None` for a key's release, for the mouse's other moves, and for resize and
/// focus events.
pub fn user_input(event: Event, ms: u64) -> Option<UserInput> {
    match event {
        Event::Key(key) if key_events::acts_on(key.kind) => Some(UserInput::Key(key)),
        Event::Paste(text) => Some(UserInput::Paste(text)),
        Event::Mouse(event) => gesture(event).map(|gesture| {
            UserInput::Mouse(Mouse {
                gesture,
                at: Position::new(event.column, event.row),
                ms,
            })
        }),
        _ => None,
    }
}

/// What the app acts on in a mouse event: a left click or a turn of the wheel. Drags,
/// releases, moves and the other buttons are dropped, so a drag can't run anything.
pub fn gesture(event: MouseEvent) -> Option<Gesture> {
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => Some(Gesture::Click),
        MouseEventKind::ScrollUp => Some(Gesture::ScrollUp),
        MouseEventKind::ScrollDown => Some(Gesture::ScrollDown),
        _ => None,
    }
}

/// The terminal refused to turn one of the app's input modes on or off.
#[derive(Debug)]
pub struct InputModeError {
    /// "turn on" or "turn off".
    action: &'static str,
    /// Which mode: "bracketed paste" or "kitty key reporting".
    mode: &'static str,
    source: io::Error,
}

impl fmt::Display for InputModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.action, self.mode, self.source)
    }
}

impl Error for InputModeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// The input modes the app runs the terminal in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputModes {
    /// Whether to turn on the kitty keyboard protocol, which reports Ctrl+Enter apart from
    /// Enter; only terminals that support it get it.
    pub kitty_keys: bool,
    /// Whether the terminal reports the mouse to the app.
    pub mouse: bool,
}

const PASTE: &str = "bracketed paste";
const KITTY_KEYS: &str = "kitty key reporting";
const MOUSE: &str = "mouse capture";

/// The kitty protocol flags the app asks for: only telling modified keys apart. More would
/// change how plain typing arrives.
const KEY_FLAGS: KeyboardEnhancementFlags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;

/// Sets up the terminal `out` writes to for the app's input.
///
/// Bracketed paste is always turned on, so a paste arrives as one [`Event::Paste`] instead of
/// as keystrokes; the kitty keyboard protocol only when `modes` asks for it.
pub fn enable_input_modes(
    out: &mut impl io::Write,
    modes: InputModes,
) -> Result<(), InputModeError> {
    let on = |mode| {
        move |source| InputModeError {
            action: "turn on",
            mode,
            source,
        }
    };
    execute!(out, EnableBracketedPaste).map_err(on(PASTE))?;
    if modes.kitty_keys {
        execute!(out, PushKeyboardEnhancementFlags(KEY_FLAGS)).map_err(on(KITTY_KEYS))?;
    }
    if modes.mouse {
        execute!(out, EnableMouseCapture).map_err(on(MOUSE))?;
    }
    Ok(())
}

/// Turns the modes [`enable_input_modes`] turned on back off, in reverse order, so the shell
/// the app returns to gets keys and pasted text as usual.
pub fn disable_input_modes(
    out: &mut impl io::Write,
    modes: InputModes,
) -> Result<(), InputModeError> {
    let off = |mode| {
        move |source| InputModeError {
            action: "turn off",
            mode,
            source,
        }
    };
    // Each mode is turned off even when the one before was refused, so a refused pop
    // can't leave bracketed paste on in the shell; the first refusal is reported.
    let mouse = if modes.mouse {
        execute!(out, DisableMouseCapture).map_err(off(MOUSE))
    } else {
        Ok(())
    };
    let keys = if modes.kitty_keys {
        execute!(out, PopKeyboardEnhancementFlags).map_err(off(KITTY_KEYS))
    } else {
        Ok(())
    };
    let paste = execute!(out, DisableBracketedPaste).map_err(off(PASTE));
    mouse.and(keys).and(paste)
}

/// Sets whether the terminal `out` writes to reports the mouse to the app (`on`) or keeps it
/// for selecting text; `mouse` holds the setting the terminal last took.
pub fn capture_mouse(out: &mut impl io::Write, mouse: &AtomicBool, on: bool) -> Result<(), String> {
    let (set, turn) = match on {
        true => (execute!(out, EnableMouseCapture), "turn on"),
        false => (execute!(out, DisableMouseCapture), "turn off"),
    };
    set.map_err(|e| format!("{turn} {MOUSE}: {e}"))?;
    mouse.store(on, Ordering::Relaxed);
    Ok(())
}

/// Runs `program` with the terminal handed over to it, then takes the terminal back: the
/// app's input modes, alternate screen and raw mode (switched with `raw_mode`) are off while
/// `program` runs, as a program started from a shell expects them. The terminal is taken
/// back even when handing it over failed partway, so the app's screen and keys return.
pub fn handed_over(
    out: &mut impl io::Write,
    modes: InputModes,
    raw_mode: &mut impl FnMut(bool) -> io::Result<()>,
    program: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let given = give_terminal(out, modes, raw_mode);
    let ran = given.and_then(|()| program());
    take_terminal(out, modes, raw_mode).and(ran)
}

/// Turns off what the app turned on, in the reverse order [`take_terminal`] turns it on.
fn give_terminal(
    out: &mut impl io::Write,
    modes: InputModes,
    raw_mode: &mut impl FnMut(bool) -> io::Result<()>,
) -> Result<(), String> {
    const DOING: &str = "hand the terminal over";
    disable_input_modes(out, modes).map_err(failed(DOING))?;
    // Shown, since the app hides it and not every program shows it again.
    execute!(out, LeaveAlternateScreen, Show).map_err(failed(DOING))?;
    raw_mode(false).map_err(failed(DOING))
}

/// Turns on again what [`give_terminal`] turned off. The cursor is hidden as the app left
/// it, since the program may have shown it and the app's drawing assumes it is hidden.
fn take_terminal(
    out: &mut impl io::Write,
    modes: InputModes,
    raw_mode: &mut impl FnMut(bool) -> io::Result<()>,
) -> Result<(), String> {
    const DOING: &str = "take the terminal back";
    raw_mode(true).map_err(failed(DOING))?;
    execute!(out, EnterAlternateScreen, Hide).map_err(failed(DOING))?;
    enable_input_modes(out, modes).map_err(failed(DOING))
}

/// The lock on `env`'s client certificate key, read from its files now. Checked here, ahead
/// of the worker, so the app can ask for the passphrase rather than report a failed send.
fn locked(env: &Environment) -> Option<crate::client_cert::Lock> {
    crate::client_cert::lock(env, |path| std::fs::read(path).ok())
}

/// An error turned into `doing`, a colon, and the error with its causes.
fn failed<E: Error + 'static>(doing: &'static str) -> impl Fn(E) -> String {
    move |e| format!("{doing}: {}", errors::chain(&e))
}

/// A future that runs one request.
pub type Execution = Pin<Box<dyn Future<Output = Result<ApiResponse, String>> + Send>>;

/// Runs requests with `http`, for [`run_worker`]. A request that needs someone to sign in
/// asks through `ui`, or fails when there is none.
pub fn http_executor(
    http: Arc<HttpManager>,
    ui: Option<mpsc::Sender<UiMessage>>,
) -> impl Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Clone + Send + Sync + 'static
{
    move |req, env, jar, tap| {
        let http = Arc::clone(&http);
        let asker = asker(&ui, &req);
        Box::pin(async move {
            // Drawn here, as each request goes out, so a load's every send and a run's
            // every request get values of their own.
            let (req, env) = dynamic::for_send(req, env, &mut dynamic::Live::now())?;
            let sent = async {
                let req = http.with_tokens(req, env.as_ref(), asker.as_ref()).await?;
                http.execute_tapped(req, env.as_ref(), &jar, tap).await
            };
            sent.await.map_err(|e| errors::chain(&e))
        })
    }
}

/// Asks through `ui` for `req`, if there is anyone to ask.
fn asker(ui: &Option<mpsc::Sender<UiMessage>>, req: &ApiRequest) -> Option<Asker> {
    ui.as_ref().map(|ui| Asker {
        ui: ui.clone(),
        request: req.id.clone(),
    })
}

/// What holding a socket open comes to: how it ended.
pub type SocketRun = Pin<Box<dyn Future<Output = Ending> + Send>>;

/// Holds sockets open with `http`, for [`run_worker`]: a failure to open or to go on is
/// an ending that says why, as the command line says it. One that needs someone to sign in
/// asks through `ui`, as [`http_executor`] does.
pub fn http_sockets(
    http: Arc<HttpManager>,
    ui: Option<mpsc::Sender<UiMessage>>,
) -> impl Fn(
    ApiRequest,
    Option<Environment>,
    mpsc::Receiver<Command>,
    mpsc::Sender<Happened>,
) -> SocketRun
+ Clone
+ Send
+ 'static {
    move |req, env, commands, seen| {
        let http = Arc::clone(&http);
        let asker = asker(&ui, &req);
        Box::pin(async move {
            let held = async {
                let (req, env) = dynamic::for_send(req, env, &mut dynamic::Live::now())?;
                let req = (http.with_tokens(req, env.as_ref(), asker.as_ref()).await)
                    .map_err(|e| errors::chain(&e))?;
                (http.live(req, env.as_ref(), commands, seen).await).map_err(|e| errors::chain(&e))
            };
            held.await.unwrap_or_else(Ending::Failed)
        })
    }
}

/// The network worker: for each request it receives, reports it started, runs it with
/// `execute` concurrently with the others, and reports the result; for each set of response
/// handlers, runs them off the async threads and reports what they did; holds each socket
/// open with `open`, passing on the user's commands and reporting what happens on it.
/// Stops when the UI side of `requests` closes, which closes every socket.
///
/// A send to the UI fails only once the UI has dropped its receiver, i.e. the app is shutting
/// down. Nobody is left to show results then, so the worker stops instead of running more.
pub async fn run_worker<F, O>(
    mut requests: mpsc::Receiver<WorkMessage>,
    results: mpsc::Sender<UiMessage>,
    execute: F,
    open: O,
) where
    F: Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Clone + Send + 'static,
    O: Fn(
            ApiRequest,
            Option<Environment>,
            mpsc::Receiver<Command>,
            mpsc::Sender<Happened>,
        ) -> SocketRun
        + Clone
        + Send
        + 'static,
{
    let (mut sockets, mut streams) = (Sockets::default(), Streams::default());
    while let Some(message) = requests.recv().await {
        let ui_gone = match message {
            WorkMessage::RunRequest(req, env, jar, scope) => {
                let tap = streams.tap(&results, &req, scope);
                run_request(&results, execute.clone(), *req, env, jar, tap).await
            }
            WorkMessage::StopStream { id, serial } => {
                streams.stop(&id, serial);
                false
            }
            WorkMessage::OpenSocket {
                serial,
                request,
                env,
            } => {
                let commands = sockets.open(&request.id, serial);
                let seen = Seen::new(results.clone(), request.id.clone(), serial);
                let sender = seen.sender();
                tokio::spawn(seen.hold(open(*request, env, commands, sender)));
                false
            }
            WorkMessage::SocketCommand {
                id,
                serial,
                command,
            } => {
                sockets.command(&id, serial, command).await;
                false
            }
            other => {
                spawn_scripts(&results, other);
                false
            }
        };
        if ui_gone {
            return;
        }
    }
}

/// Reports request `req` started, then runs it with `execute` on a task of its own, its
/// stream read as `tap` says, and reports its result; true if the UI is gone.
async fn run_request<F>(
    results: &mpsc::Sender<UiMessage>,
    execute: F,
    req: ApiRequest,
    env: Option<Environment>,
    jar: CookieJar,
    tap: Tap,
) -> bool
where
    F: Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Send + 'static,
{
    let id = req.id.clone();
    if results
        .send(UiMessage::RequestStarted(id.clone()))
        .await
        .is_err()
    {
        return true;
    }
    let results = results.clone();
    tokio::spawn(async move {
        let result = execute(req, env, jar, tap).await;
        // Err means the UI is gone (see above); this task ends either way.
        results
            .send(UiMessage::RequestCompleted(id, result))
            .await
            .ok();
    });
    false
}

/// Runs response handlers or pre-request scripts off the async threads, reporting what
/// they did.
fn spawn_scripts(results: &mpsc::Sender<UiMessage>, message: WorkMessage) {
    let results = results.clone();
    match message {
        WorkMessage::RunHandlers {
            id,
            handlers,
            response,
            scope,
        } => {
            tokio::spawn(async move {
                let outcome = run_handlers(handlers, *response, scope).await;
                results.send(UiMessage::HandlersRan(id, outcome)).await.ok();
            });
        }
        WorkMessage::PreRequest {
            pending,
            seen,
            globals,
        } => {
            tokio::spawn(async move {
                let (pending, outcome) = read_then_run(pending, *seen, globals).await;
                let ran = UiMessage::PreRequestRan(pending, outcome);
                results.send(ran).await.ok();
            });
        }
        _ => unreachable!("only scripts are spawned here"),
    }
}

/// How to stop each request's latest send's stream, with the number of that send.
#[derive(Default)]
struct Streams {
    sent: u64,
    stops: HashMap<String, (u64, mpsc::UnboundedSender<stream::Ending>)>,
}

impl Streams {
    /// The tap for a new send of `req`: a stream it answers with is read until it ends,
    /// you stop it, or its handlers, watching with `scope`, are done with it; its news
    /// goes to the UI as it comes.
    fn tap(&mut self, results: &mpsc::Sender<UiMessage>, req: &ApiRequest, scope: Scope) -> Tap {
        self.sent += 1;
        let serial = self.sent;
        let (stop, stopped) = mpsc::unbounded_channel();
        self.stops.insert(req.id.clone(), (serial, stop.clone()));
        let (news, mut heard) = mpsc::unbounded_channel();
        let (results, id) = (results.clone(), req.id.clone());
        let handlers = req.response_handlers.clone();
        tokio::spawn(async move {
            // Started with the first news, as most responses don't stream.
            let mut feed = None;
            while let Some(streamed) = heard.recv().await {
                let feed =
                    feed.get_or_insert_with(|| watching(&handlers, scope.clone(), stop.clone()));
                // Err: the handlers are done watching, which the reading hears of.
                feed.send(Streamed::clone(&streamed)).ok();
                let news = UiMessage::Live {
                    id: id.clone(),
                    serial,
                    news: LiveNews::Stream(streamed),
                };
                // Err: the UI is gone; the reading ends with the app.
                results.send(news).await.ok();
            }
        });
        Tap {
            limit: None,
            news: Some(news),
            stop: Some(stopped),
        }
    }

    /// Stops request `id`'s stream if it is still its send `serial`. A stream that has
    /// ended is done with, so a stop it can't take is dropped.
    fn stop(&self, id: &str, serial: u64) {
        if let Some((_, stop)) = self.stops.get(id).filter(|(sent, _)| *sent == serial) {
            stop.send(stream::Ending::Stopped).ok();
        }
    }
}

/// The open sockets' command lines, by request, with the send each belongs to.
#[derive(Default)]
struct Sockets(HashMap<String, (u64, mpsc::Sender<Command>)>);

impl Sockets {
    /// A new command line for request `id`'s send `serial`. The line of an earlier send of
    /// it is dropped, which closes that socket.
    fn open(&mut self, id: &str, serial: u64) -> mpsc::Receiver<Command> {
        let (sender, commands) = mpsc::channel(16);
        self.0.insert(id.to_string(), (serial, sender));
        commands
    }

    /// Hands `command` to request `id`'s socket if it is still its send `serial`. A socket
    /// that has ended reports that itself, so a command it can't take is dropped.
    async fn command(&self, id: &str, serial: u64, command: Command) {
        if let Some((_, sender)) = self.0.get(id).filter(|(open, _)| *open == serial) {
            sender.send(command).await.ok();
        }
    }
}

/// Where news of request `id`'s socket, opened by its send `serial`, goes: the UI.
struct Seen {
    results: mpsc::Sender<UiMessage>,
    id: String,
    serial: u64,
    sender: mpsc::Sender<Happened>,
    news: mpsc::Receiver<Happened>,
}

impl Seen {
    fn new(results: mpsc::Sender<UiMessage>, id: String, serial: u64) -> Self {
        let (sender, news) = mpsc::channel(64);
        Self {
            results,
            id,
            serial,
            sender,
            news,
        }
    }

    /// Where the socket's task tells what happens.
    fn sender(&self) -> mpsc::Sender<Happened> {
        self.sender.clone()
    }

    /// Passes on what happens on the socket while `run` holds it, then how it ended.
    async fn hold(self, run: SocketRun) {
        let Self {
            results,
            id,
            serial,
            sender,
            mut news,
        } = self;
        // Only the task's own sender may keep the news open, so the news ends with it.
        drop(sender);
        let tell = |happened| UiMessage::Live {
            id: id.clone(),
            serial,
            news: LiveNews::Socket(happened),
        };
        let forward = async {
            while let Some(happened) = news.recv().await {
                // Err: the UI is gone; the socket closes once its commands drop.
                results.send(tell(happened)).await.ok();
            }
        };
        let (ending, ()) = tokio::join!(run, forward);
        results.send(tell(Happened::Ended(ending))).await.ok();
    }
}

/// The outcome of `pending`'s pre-request scripts, run on `seen` from `globals` once the
/// `<@` files its body names are read into `pending`; or why a file could not be read.
async fn read_then_run(
    mut pending: Pending,
    seen: prerequest::Seen,
    globals: Variables,
) -> (Pending, Result<prerequest::Outcome, String>) {
    let request = match inline_body_files(&pending.request) {
        Ok(request) => request,
        Err(why) => return (pending, Err(why)),
    };
    let scripts = request.pre_request.clone();
    pending.request = Box::new(request);
    (pending, Ok(run_scripts(scripts, seen, globals).await))
}

/// Writes a response's body to a file: one the user named in the save popup, or the one a
/// request's `>>` line names.
fn file_io(io: Io) -> Result<Output, String> {
    match io {
        Io::WriteFile {
            path,
            bytes,
            replace,
        } => {
            // dirs knows the home folder on every platform; Windows sets no HOME.
            let path = save_response::resolve(&path, dirs::home_dir().as_deref());
            write_file(&path, &bytes, replace)
        }
        Io::SaveResponse { save, bytes } => save_response(&save, &bytes).map(Output::Text),
        other => unreachable!("not a file effect: {other:?}"),
    }
}

/// Saves `bytes`, a response's body, where `save` says (see [`crate::save_to::target`]),
/// making any folders it needs: the path written, or why it couldn't be.
pub fn save_response(save: &crate::models::SaveTo, bytes: &[u8]) -> Result<String, String> {
    let path = crate::save_to::target(save, |p| std::path::Path::new(p).exists())?;
    let parent = std::path::Path::new(&path).parent();
    if let Some(dir) = parent.filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, bytes).map_err(|e| format!("write {path}: {e}"))?;
    Ok(path)
}

/// The script in the file at `path`, a path [`crate::request_paths::rebase_request`] left
/// relative to the working directory. Read on every run, so an edited file runs as it is.
pub fn read_script_file(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("read: {e}"))
}

/// `request` with each `<@ path` line of its body replaced by that file's text, so its
/// `{{variables}}` are filled in with the body's; or the file that can't be read. Paths
/// are as [`crate::request_paths::rebase_request`] left them, relative to the working directory.
pub fn inline_body_files(request: &ApiRequest) -> Result<ApiRequest, String> {
    let mut request = request.clone();
    if let Some(body) = &request.body.content {
        let read = |path: &str| std::fs::read_to_string(path).map_err(|e| format!("read: {e}"));
        let body = crate::body_files::inlined(body, read).map_err(|e| crate::errors::chain(&e))?;
        request.body.content = Some(body);
    }
    Ok(request)
}

/// What `request`'s pre-request scripts did before its send `at` (from 0), run on a blocking thread as the engine is
/// synchronous; nothing when it has none. They see `globals`, and the request filled in as
/// far as `globals`, earlier responses (`response_of`) and `env` go. Past
/// [`HANDLER_SECONDS`] they are reported as timed out, which stops the request.
pub async fn run_pre_request(
    request: &ApiRequest,
    at: usize,
    globals: &Variables,
    response_of: &(dyn Fn(&str) -> Result<ApiResponse, String> + Sync),
    env: Option<&Environment>,
) -> prerequest::Outcome {
    if request.pre_request.is_empty() {
        return prerequest::Outcome::none();
    }
    // `tryGetSubstituted` sees what the send fills ahead of the environment.
    let names = crate::in_place::names(globals, &request.in_place, &Default::default(), env);
    let substitute = |text: &str| prerequest::substitute(text, &names, at, response_of, env);
    let seen = prerequest::seen(request, &substitute, env, at);
    run_scripts(request.pre_request.clone(), seen, globals.clone()).await
}

/// What pre-request `scripts` did for `seen`, from `globals`, run as
/// [`run_pre_request`] runs them.
pub async fn run_scripts(
    scripts: Vec<crate::models::Handler>,
    seen: prerequest::Seen,
    globals: Variables,
) -> prerequest::Outcome {
    let work = tokio::task::spawn_blocking(move || {
        prerequest::run_all(&scripts, &read_script_file, &seen, &globals)
    });
    match tokio::time::timeout(Duration::from_secs(HANDLER_SECONDS), work).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => prerequest::Outcome::stopped(format!("crashed: {e}")),
        Err(_) => {
            prerequest::Outcome::stopped(format!("did not finish within {HANDLER_SECONDS} s"))
        }
    }
}

/// How long response handlers may run before their outcome is given up on.
const HANDLER_SECONDS: u64 = 10;

/// What `handlers` did for `response`, run on a blocking thread as the engine is
/// synchronous. Past [`HANDLER_SECONDS`] they are reported as timed out and what they did
/// is not used; the engine's loop limits stop a runaway script well before that in
/// practice, so the thread is not left spinning.
pub async fn run_handlers(
    handlers: Vec<crate::models::Handler>,
    response: ApiResponse,
    scope: Scope,
) -> HandlerOutcome {
    let work = tokio::task::spawn_blocking(move || {
        handler::run_all(&handlers, &read_script_file, &response, &scope)
    });
    match tokio::time::timeout(Duration::from_secs(HANDLER_SECONDS), work).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => handler::stopped(format!("crashed: {e}")),
        Err(_) => handler::timed_out(HANDLER_SECONDS),
    }
}

/// A tap that reads a stream for at most `limit` and ends it once `handlers`, run with
/// `scope` as they will be once it has ended, are done with it: every one that
/// subscribed with `onEachLine` has unsubscribed.
pub fn watched(handlers: &[crate::models::Handler], scope: Scope, limit: Option<Duration>) -> Tap {
    let (stop, stopped) = mpsc::unbounded_channel();
    Tap {
        limit,
        news: Some(watching(handlers, scope, stop)),
        stop: Some(stopped),
    }
}

/// Where to send a stream's news for `handlers`, run with `scope`, to watch it: once
/// they are done with it they send on `stop`. They watch on a thread of their own, as the
/// engine is synchronous; what they do there is thrown away.
fn watching(
    handlers: &[crate::models::Handler],
    scope: Scope,
    stop: mpsc::UnboundedSender<stream::Ending>,
) -> mpsc::UnboundedSender<Streamed> {
    // A file that can't be read watches nothing here; running the handlers afterwards
    // reports it.
    let scripts: Vec<String> = (handlers.iter())
        .filter_map(|handler| match handler {
            crate::models::Handler::Script(script) => Some(script.clone()),
            crate::models::Handler::File(path) => read_script_file(path).ok(),
        })
        .collect();
    let (news, heard) = mpsc::unbounded_channel();
    tokio::task::spawn_blocking(move || watch(&scripts, &scope, heard, &stop));
    news
}

/// Feeds what `heard` hears to `scripts`, sending on `stop` once they are done with it.
fn watch(
    scripts: &[String],
    scope: &Scope,
    mut heard: mpsc::UnboundedReceiver<Streamed>,
    stop: &mpsc::UnboundedSender<stream::Ending>,
) {
    let Some(Streamed::Began(head)) = heard.blocking_recv() else {
        return;
    };
    let Some(mut watch) = handler::LineWatch::start(scripts, &head, scope) else {
        return;
    };
    while let Some(Streamed::Line(line)) = heard.blocking_recv() {
        if !watch.line(&line.text) {
            // The reading may have ended meanwhile, and nobody is left to stop.
            stop.send(stream::Ending::Unsubscribed).ok();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_folder_is_made_absolute_from_the_current_one() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(absolute(Path::new("http")).unwrap(), here.join("http"));
        assert_eq!(absolute(&here.join("w")).unwrap(), here.join("w"));
    }

    use crate::test_support::unlocked;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use std::collections::{BTreeMap, HashMap};

    /// A database and a workspace directory, deleted when dropped.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-shell-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("ws")).unwrap();
            Self(dir)
        }
        /// The database.
        fn path(&self) -> String {
            self.0.join("db").to_str().unwrap().to_string()
        }
        /// The directory holding the `.http` files.
        fn ws(&self) -> std::path::PathBuf {
            self.0.join("ws")
        }
        fn history(&self) -> HistoryStore {
            HistoryStore::open(&self.0.join("history"), &self.0).unwrap()
        }
        fn places(&self) -> Places {
            Places {
                db: self.path(),
                root: self.ws(),
                project: Ok(self.0.clone()),
                data: Some(self.0.join("data")),
                config: Some(self.0.join("config")),
            }
        }
        fn http_files(&self) -> std::collections::BTreeMap<String, String> {
            workspace_dir::scan(&self.ws()).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_write_keeps_a_file_in_the_way_unless_told_to_replace_it() {
        let dir = TempDir::new();
        let file = dir.0.join("out.bin");
        let bytes = [0x00, 0xFF, b'\n', 0x89];
        assert_eq!(write_file(&file, &bytes, false), Ok(Output::Nothing));
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "byte for byte");

        assert_eq!(write_file(&file, b"new", false), Ok(Output::Exists));
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "left alone");
        assert_eq!(write_file(&file, b"new", true), Ok(Output::Nothing));
        assert_eq!(std::fs::read(&file).unwrap(), b"new", "replaced whole");

        let missing = dir.0.join("no-such-folder").join("x");
        let err = write_file(&missing, b"x", false).unwrap_err();
        // The OS's own words for it, which differ between platforms.
        let not_there = std::fs::File::open(&missing).unwrap_err().to_string();
        assert!(err.ends_with(&not_there), "keeps the cause: {err}");
        assert!(
            err.starts_with(&format!("open {}: ", missing.display())),
            "names the operation and the file: {err}"
        );
    }

    fn open_ok(url: &str) -> Result<(), String> {
        match url.starts_with("https://") {
            true => Ok(()),
            false => Err(format!("{url} is no page")),
        }
    }

    fn copy_ok(_: String) -> Result<(), String> {
        Ok(())
    }

    fn no_edit(_: &str, _: &str) -> Result<String, String> {
        Err("no editor in tests".into())
    }

    fn mouse_ok(_: bool) -> Result<(), String> {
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
            stream: None,
            messages: None,
            status_code: 200,
            headers: Vec::new(),
            body: body.to_string(),
            duration_ms: 1,
            url: "http://localhost/".to_string(),
            raw: None,
        }
    }

    #[test]
    fn first_open_creates_default_environment_and_sample_workspace() {
        let dir = TempDir::new();
        let (storage, app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
        assert_eq!(app.environments[0].name, "Local Dev");
        assert!(storage.get_all_environments().unwrap().is_empty());
        assert!(
            !dir.ws().join(env_file::SHARED_FILE).exists(),
            "the default environment is saved on the first edit"
        );
        assert_eq!(app.root_collection.name, "My Workspace");
        assert!(
            dir.http_files().is_empty(),
            "the sample is saved on the first edit"
        );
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
            let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
            let CollectionItem::Folder(folder) = &mut app.root_collection.items[0] else {
                panic!("the sample's folder")
            };
            folder.name = "Mine".into();
            workspace.save(&app.root_collection).unwrap();
            let mut extra = app.environments[0].clone();
            extra.name = "e2".into();
            extra.id = "e2".into();
            let envs = [app.environments[0].clone(), extra];
            workspace.save_environments(&envs).unwrap();
            let jar = CookieJar::from_lines(["example.com sid=1"], 0).unwrap();
            storage.save_cookie_jar(&jar).unwrap();
        }
        let (_storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();
        assert!(
            matches!(&app.root_collection.items[0], CollectionItem::Folder(f) if f.name == "Mine")
        );
        assert_eq!(app.environments.len(), 2);
        assert_eq!(app.cookie_jar.to_lines(0), ["example.com sid=1; Path=/"]);
    }

    #[test]
    fn reopen_restores_the_projects_globals_and_not_another_projects() {
        let dir = TempDir::new();
        let saved = BTreeMap::from([("token".into(), "t-1".into())]);
        {
            let (storage, app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            assert!(app.globals.is_empty(), "none before any were saved");
            storage.save_globals(&saved).unwrap();
        }
        let (_storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();
        assert_eq!(app.globals, saved);
        let other = TempDir::new();
        let (_storage, app, _workspace) = open(&other.path(), &other.ws()).unwrap();
        assert!(app.globals.is_empty(), "another project has its own");
    }

    #[test]
    fn globals_that_cant_be_read_leave_the_app_running_with_none_and_say_why() {
        let dir = TempDir::new();
        let storage = StorageManager::new(&dir.path()).unwrap();
        let collections = storage.raw_collections();
        collections.insert("globals", b"not json".to_vec()).unwrap();
        let (app, _workspace) = restore(&storage, &dir.ws()).unwrap();
        assert!(app.globals.is_empty());
        let status = app.status_message.unwrap_or_default();
        assert!(
            status.starts_with("❌ Globals not read, starting with none: load globals"),
            "{status}"
        );
    }

    #[test]
    fn a_globals_read_failure_still_shows_beside_other_startup_news() {
        let dir = TempDir::new();
        let storage = StorageManager::new(&dir.path()).unwrap();
        let collections = storage.raw_collections();
        collections.insert("globals", b"not json".to_vec()).unwrap();
        collections
            .insert("global_cookies", br#"{"sid":"1"}"#.to_vec())
            .unwrap();
        let (app, _workspace) = restore(&storage, &dir.ws()).unwrap();
        let status = app.status_message.unwrap_or_default();
        assert!(status.contains("sid"), "the cookie news: {status}");
        assert!(
            status.contains(" ❌ Globals not read, starting with none: "),
            "{status}"
        );
    }

    #[test]
    fn open_removes_cookies_saved_without_a_host_and_names_them() {
        let dir = TempDir::new();
        let storage = StorageManager::new(&dir.path()).unwrap();
        storage
            .raw_collections()
            .insert("global_cookies", br#"{"sid":"1"}"#.to_vec())
            .unwrap();

        let (app, _workspace) = restore(&storage, &dir.ws()).unwrap();
        assert_eq!(
            app.status_message.as_deref(),
            Some(legacy_cookies_message(&["sid".into()]).as_str())
        );
        assert!(app.cookie_jar.cookies().is_empty());
        drop(storage);

        let (_storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();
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
        let started = start(dir.places()).unwrap();
        assert_eq!(started.app.root_collection.name, "My Workspace");
        assert_eq!(started.app.environments.len(), 1);
        let project = dir.0.canonicalize().unwrap();
        let history = history_store::project_dir(&dir.0.join("data"), &project);
        let named = std::fs::read_to_string(history.join("project")).unwrap();
        assert_eq!(named.trim_end(), project.to_string_lossy());
    }

    #[test]
    fn start_fails_without_a_project_or_a_data_directory() {
        let dir = TempDir::new();
        let no_cwd = Places {
            project: Err(io::Error::other("gone")),
            ..dir.places()
        };
        let err = start(no_cwd).err().unwrap().to_string();
        assert_eq!(err, "find the current directory: gone");
        // The first start opened the database before failing; sled may still hold its lock.
        let no_data = || Places {
            data: None,
            ..dir.places()
        };
        let err = unlocked(|| start(no_data())).err().unwrap().to_string();
        assert_eq!(err, "find the user's data directory for request history");
    }

    #[test]
    fn start_fails_on_a_bad_setting_and_themes_the_app_from_a_good_one() {
        let dir = TempDir::new();
        let config = dir.0.join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join(config::FILE), "them = \"light\"").unwrap();
        let err = start(dir.places()).err().unwrap().to_string();
        assert!(err.contains("unknown field `them`"), "{err}");
        std::fs::write(config.join(config::FILE), "theme = \"light\"").unwrap();
        let started = start(dir.places()).unwrap();
        assert_eq!(started.app.theme.json_key, ratatui::style::Color::Blue);
    }

    #[test]
    fn start_fails_when_open_does() {
        let dir = TempDir::new();
        let _first = open(&dir.path(), &dir.ws()).unwrap();
        assert!(start(dir.places()).is_err());
    }

    #[test]
    fn open_fails_on_a_corrupt_workspace_instead_of_replacing_it() {
        let dir = TempDir::new();
        let storage = StorageManager::new(&dir.path()).unwrap();
        storage
            .raw_collections()
            .insert(workspace::ROOT_ID, b"not json".to_vec())
            .unwrap();

        let err = restore(&storage, &dir.ws())
            .err()
            .expect("a corrupt workspace must not load");

        assert!(
            err.to_string()
                .starts_with("load collection \"root_workspace\": "),
            "{err}"
        );
    }

    #[test]
    fn the_databases_old_workspace_moves_to_files_once() {
        let dir = TempDir::new();
        let old = {
            let (storage, app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            storage.save_collection(&app.root_collection).unwrap();
            app.root_collection
        };

        let (storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();

        assert_eq!(
            app.status_message.as_deref(),
            Some("📦 Requests moved from the database to .http files in ./http.")
        );
        assert_eq!(app.root_collection.items.len(), old.items.len());
        assert!(dir.http_files().contains_key("User API/User API.http"));
        assert!(
            storage
                .get_collection(workspace::ROOT_ID)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_missing_workspace_folder_opens_the_sample_and_the_first_save_creates_it() {
        let dir = TempDir::new();
        let root = dir.ws().join("http");
        let (storage, app, workspace) = open(&dir.path(), &root).unwrap();
        assert_eq!(app.root_collection.name, "My Workspace");
        assert!(!root.exists());

        let (worker, _requests) = mpsc::channel(1);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };
        assert_eq!(
            shell.perform(&app, Io::SaveCollection).await.unwrap(),
            Ok(Output::Nothing)
        );

        assert!(root.join("User API/User API.http").exists());
    }

    fn old_environment(name: &str, accept_invalid_certs: bool) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            id: format!("uuid-{name}"),
            name: name.into(),
            variables: vec![EnvVariable {
                key: "token".into(),
                value: "s3cret".into(),
                enabled: true,
                private: false,
            }],
            accept_invalid_certs,
        }
    }

    #[test]
    fn the_databases_environments_move_to_the_private_env_file_once() {
        let dir = TempDir::new();
        {
            let (storage, _app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            storage
                .save_environment(&old_environment("dev", true))
                .unwrap();
        }
        let (storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();
        assert_eq!(app.status_message.as_deref(), Some(ENVIRONMENTS_MOVED));
        assert!(storage.get_all_environments().unwrap().is_empty());
        let dev = &app.environments[0];
        assert_eq!((dev.id.as_str(), dev.accept_invalid_certs), ("dev", true));
        assert!(dev.variables[0].private);

        let read = |name: &str| std::fs::read_to_string(dir.ws().join(name)).unwrap();
        assert!(!read(env_file::SHARED_FILE).contains("s3cret"));
        assert!(read(env_file::PRIVATE_FILE).contains("s3cret"));
        assert_eq!(read(".gitignore"), "http-client.private.env.json\n");
        drop(storage);

        let (_storage, again, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();
        assert_eq!(again.environments, app.environments);
        assert_ne!(again.status_message.as_deref(), Some(ENVIRONMENTS_MOVED));
    }

    #[cfg(unix)]
    #[test]
    fn the_private_env_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let file = dir.ws().join(env_file::PRIVATE_FILE);
        std::fs::create_dir_all(dir.ws()).unwrap();
        std::fs::write(&file, "{}").unwrap(); // made by hand, readable by all
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let (_storage, app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let mut env = app.environments[0].clone();
        env.variables[0].private = true;
        workspace.save_environments(&[env]).unwrap();
        let mode = std::fs::metadata(file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn env_files_win_over_the_database_and_a_broken_one_stops_startup() {
        let dir = TempDir::new();
        {
            let (storage, _app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            storage
                .save_environment(&old_environment("old", false))
                .unwrap();
        }
        std::fs::create_dir_all(dir.ws()).unwrap();
        let shared = dir.ws().join(env_file::SHARED_FILE);
        std::fs::write(&shared, r#"{"mine": {"a": "1"}}"#).unwrap();
        {
            let (storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();
            let names: Vec<_> = app.environments.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, ["mine"]);
            assert_eq!(
                storage.get_all_environments().unwrap().len(),
                1,
                "left alone"
            );
        }
        std::fs::write(&shared, "{").unwrap();
        let err = unlocked(|| open(&dir.path(), &dir.ws()))
            .err()
            .expect("a broken file stops startup");
        assert!(errors::chain(err.as_ref()).starts_with("read http-client.env.json: "));
    }

    #[test]
    fn saving_an_environment_replaces_the_one_with_its_id_or_adds_it() {
        let a = old_environment("a", false);
        let mut a2 = a.clone();
        a2.accept_invalid_certs = true;
        let b = old_environment("b", false);
        assert_eq!(with_saved(std::slice::from_ref(&a), a2.clone()), [a2]);
        assert_eq!(with_saved(std::slice::from_ref(&a), b.clone()), [a, b]);
    }

    #[test]
    fn http_files_win_over_the_databases_old_workspace() {
        let dir = TempDir::new();
        {
            let (storage, app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            storage.save_collection(&app.root_collection).unwrap();
        }
        std::fs::write(dir.ws().join("requests.http"), "### Mine\nGET /mine\n").unwrap();

        let (storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();

        assert!(
            matches!(&app.root_collection.items[..], [CollectionItem::Request(r)] if r.name == "Mine")
        );
        assert!(
            storage
                .get_collection(workspace::ROOT_ID)
                .unwrap()
                .is_some(),
            "left alone"
        );
        assert_eq!(dir.http_files().len(), 1);
    }

    #[test]
    fn an_old_workspace_files_cannot_hold_opens_from_the_database() {
        let dir = TempDir::new();
        {
            let (storage, mut app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            let twin = app.root_collection.items[0].clone();
            app.root_collection.items.push(twin);
            storage.save_collection(&app.root_collection).unwrap();
        }

        let (storage, app, _workspace) = unlocked(|| open(&dir.path(), &dir.ws())).unwrap();

        assert_eq!(
            app.status_message.as_deref(),
            Some(
                "❗ Requests not moved to .http files yet: two folders would be saved as \"User API\". Fix it here, then save."
            )
        );
        assert_eq!(app.root_collection.items.len(), 2);
        assert!(dir.http_files().is_empty());
        assert!(
            storage
                .get_collection(workspace::ROOT_ID)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_failed_move_to_files_stops_startup() {
        let dir = TempDir::new();
        {
            let (storage, app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();
            storage.save_collection(&app.root_collection).unwrap();
        }
        // A file where the folder's directory must go.
        std::fs::write(dir.ws().join("User API"), "in the way").unwrap();

        let err = unlocked(|| open(&dir.path(), &dir.ws()))
            .err()
            .expect("the write fails");

        assert!(err.to_string().starts_with("create directory "), "{err}");
    }

    #[test]
    fn requests_that_cannot_be_read_are_named_and_the_rest_load() {
        let dir = TempDir::new();
        std::fs::write(
            dir.ws().join("api.http"),
            "### A\nTRACE /a\n### B\nGET /b\n",
        )
        .unwrap();

        let (_storage, app, _workspace) = open(&dir.path(), &dir.ws()).unwrap();

        assert_eq!(
            app.status_message.as_deref(),
            Some(
                "❗ 1 request(s) not loaded, left in their files as they are: api.http request 1: method \"TRACE\" is not supported"
            )
        );
        let CollectionItem::Folder(api) = &app.root_collection.items[0] else {
            panic!()
        };
        assert_eq!(api.items.len(), 1);
    }

    #[test]
    fn open_fails_when_database_is_locked() {
        let dir = TempDir::new();
        let _first = open(&dir.path(), &dir.ws()).unwrap();
        assert!(
            open(&dir.path(), &dir.ws()).is_err(),
            "sled allows one process per database"
        );
    }

    #[tokio::test]
    async fn perform_records_and_reads_request_history() {
        let dir = TempDir::new();
        let (storage, app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let history = dir.history();
        let (worker, _requests) = mpsc::channel(1);
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };
        let key = crate::history::HistoryKey {
            folders: vec!["User API".into()],
            name: "Get JSON data".into(),
        };
        let entry = crate::history::entry(HttpMethod::GET, &response("pong"), 9);
        let record = Io::RecordHistory(key.clone(), Box::new(entry.clone()));
        assert_eq!(
            shell.perform(&app, record).await.unwrap(),
            Ok(Output::Nothing)
        );
        let read = shell.perform(&app, Io::LoadHistory(key)).await.unwrap();
        assert_eq!(read, Ok(Output::History(vec![entry])));
    }

    #[tokio::test]
    async fn perform_writes_a_response_to_the_path_typed() {
        let dir = TempDir::new();
        let (storage, app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };
        let file = dir.0.join("r.bin");
        let write = |replace| Io::WriteFile {
            path: file.to_str().unwrap().into(),
            bytes: Arc::from(&b"\x00\xff"[..]),
            replace,
        };
        assert_eq!(
            shell.perform(&app, write(false)).await.unwrap(),
            Ok(Output::Nothing)
        );
        assert_eq!(
            shell.perform(&app, write(false)).await.unwrap(),
            Ok(Output::Exists)
        );
        assert_eq!(
            shell.perform(&app, write(true)).await.unwrap(),
            Ok(Output::Nothing)
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"\x00\xff");
    }

    #[tokio::test]
    async fn perform_saves_copies_and_sends() {
        let dir = TempDir::new();
        let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, mut requests) = mpsc::channel(4);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };

        assert_eq!(
            shell.perform(&app, Io::SaveCollection).await.unwrap(),
            Ok(Output::Nothing)
        );
        assert!(dir.http_files()["User API/User API.http"].contains("### Get JSON data"));

        app.root_collection
            .items
            .push(app.root_collection.items[0].clone());
        let refused = shell.perform(&app, Io::SaveCollection).await.unwrap();
        assert_eq!(
            refused,
            Err("two folders would be saved as \"User API\"".into())
        );
        app.root_collection.items.pop();

        let mut env = app.environments[0].clone();
        env.name = "Renamed".into();
        assert_eq!(
            shell.perform(&app, Io::SaveEnvironment(env)).await.unwrap(),
            Ok(Output::Nothing)
        );
        let shared = std::fs::read_to_string(dir.ws().join(env_file::SHARED_FILE)).unwrap();
        assert!(shared.contains("\"Renamed\"") && !shared.contains("Local Dev"));

        app.cookie_jar = CookieJar::from_lines(["example.com c=1"], 0).unwrap();
        assert_eq!(
            shell.perform(&app, Io::SaveCookies).await.unwrap(),
            Ok(Output::Nothing)
        );
        assert_eq!(storage.load_cookie_jar().unwrap(), app.cookie_jar);

        app.globals = BTreeMap::from([("token".into(), "t-1".into())]);
        assert_eq!(
            shell.perform(&app, Io::SaveGlobals).await.unwrap(),
            Ok(Output::Nothing)
        );
        assert_eq!(storage.load_globals().unwrap(), app.globals);

        let copied = shell
            .perform(&app, Io::CopyToClipboard("x".into()))
            .await
            .unwrap();
        assert_eq!(copied, Ok(Output::Nothing));

        let page = |url: &str| Io::OpenBrowser(url.to_string());
        let opened = shell.perform(&app, page("https://idp")).await.unwrap();
        assert_eq!(opened, Ok(Output::Nothing));
        let refused = shell.perform(&app, page("no")).await.unwrap();
        assert_eq!(refused, Err("no is no page".into()));

        let send = Io::SendRequest(Box::new(sample_request("s1")), None);
        assert_eq!(
            shell.perform(&app, send).await.unwrap(),
            Ok(Output::Nothing)
        );
        // `try_recv`, not `recv`: `perform` has returned, so the request is already queued,
        // and a send that never happened fails here instead of waiting forever.
        let Ok(WorkMessage::RunRequest(sent, _, jar, _)) = requests.try_recv() else {
            panic!("request not sent");
        };
        assert_eq!(sent.id, "s1");
        assert_eq!(jar, app.cookie_jar, "the worker gets a snapshot of the jar");

        // A key that wants a passphrase holds the send; once given, it goes.
        let p12 = std::path::Path::new("tests/client_cert/me.p12");
        let mut dev = app.environments[0].clone();
        dev.client_certificate = Some(crate::client_cert::ClientCertificate {
            certificate: p12.to_string_lossy().into_owned(),
            key: None,
            passphrase: None,
        });
        let send =
            |env: &Environment| Io::SendRequest(Box::new(sample_request("s2")), Some(env.clone()));
        let Ok(Output::Locked(lock)) = shell.perform(&app, send(&dev)).await.unwrap() else {
            panic!("expected the send held");
        };
        assert_eq!(
            (lock.environment.as_str(), lock.wrong),
            (dev.name.as_str(), false)
        );
        assert!(requests.try_recv().is_err(), "nothing reached the worker");
        if let Some(cert) = dev.client_certificate.as_mut() {
            cert.passphrase = Some(crate::client_cert::Passphrase::new("s3cret"));
        }
        assert_eq!(
            shell.perform(&app, send(&dev)).await.unwrap(),
            Ok(Output::Nothing)
        );
        let Ok(WorkMessage::RunRequest(sent, _, _, _)) = requests.try_recv() else {
            panic!("request not sent");
        };
        assert_eq!(sent.id, "s2");

        // A socket waits for the key as a send does; its commands go as they are.
        dev.client_certificate.as_mut().unwrap().passphrase = None;
        let open = |env: &Environment| Io::OpenSocket {
            serial: 3,
            request: Box::new(sample_request("s3")),
            env: Some(env.clone()),
        };
        let held = shell.perform(&app, open(&dev)).await.unwrap();
        assert!(matches!(held, Ok(Output::Locked(_))), "{held:?}");
        assert!(requests.try_recv().is_err(), "nothing reached the worker");
        let opened = shell.perform(&app, open(&app.environments[0])).await;
        assert_eq!(opened.unwrap(), Ok(Output::Nothing));
        let Ok(WorkMessage::OpenSocket {
            serial: 3, request, ..
        }) = requests.try_recv()
        else {
            panic!("socket not opened");
        };
        assert_eq!(request.id, "s3");
        let close = Io::SocketCommand {
            id: "s3".into(),
            serial: 3,
            command: crate::live_socket::Command::Close,
        };
        assert_eq!(
            shell.perform(&app, close).await.unwrap(),
            Ok(Output::Nothing)
        );
        let Ok(WorkMessage::SocketCommand {
            id,
            serial,
            command,
        }) = requests.try_recv()
        else {
            panic!("command not sent");
        };
        assert_eq!((id.as_str(), serial), ("s3", 3));
        assert_eq!(command, crate::live_socket::Command::Close);

        let run = Io::RunHandlers {
            id: "s1".into(),
            handlers: vec![crate::models::Handler::Script("1".into())],
            response: Box::new(response("s1")),
            scope: Scope {
                globals: BTreeMap::from([("a".into(), "1".into())]),
                ..Scope::default()
            },
        };
        assert_eq!(shell.perform(&app, run).await.unwrap(), Ok(Output::Nothing));
        let Ok(WorkMessage::RunHandlers { id, scope, .. }) = requests.try_recv() else {
            panic!("handlers not sent");
        };
        assert_eq!((id.as_str(), scope.globals.len()), ("s1", 1));
    }

    thread_local! {
        static COPIED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn copy_records(text: String) -> Result<(), String> {
        COPIED.with(|copied| copied.borrow_mut().push(text));
        Ok(())
    }

    #[tokio::test]
    async fn perform_copies_curl_filled_from_the_environment_and_the_jar() {
        let dir = TempDir::new();
        let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_records,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };
        app.cookie_jar = CookieJar::from_lines(["example.com sid=1"], 0).unwrap();
        let mut request = sample_request("c1");
        // A filled value in the query goes out encoded, as a send sends it.
        request.url = "{{base}}/a?id={{id}}&w=a b".into();
        request.headers = [("X-Id".into(), "{{id}}".into())].into();
        let env = crate::models::Environment {
            client_certificate: None,
            structured: Default::default(),
            accept_invalid_certs: true,
            auth: Default::default(),
            id: "e".into(),
            name: "Dev".into(),
            variables: vec![
                crate::models::EnvVariable {
                    key: "base".into(),
                    value: "https://example.com".into(),
                    enabled: true,
                    private: false,
                },
                crate::models::EnvVariable {
                    key: "id".into(),
                    value: "n={{$randomInt 7 8}}".into(),
                    enabled: true,
                    private: false,
                },
            ],
        };
        let copy = Io::CopyFilledCurl {
            request: Box::new(request),
            env: Some(env),
            insecure: true,
        };
        assert_eq!(
            shell.perform(&app, copy).await.unwrap(),
            Ok(Output::Nothing)
        );
        let copied = COPIED.with(|copied| copied.borrow().clone());
        let [text] = copied.as_slice() else {
            panic!("expected one copy, got {copied:?}");
        };
        for want in [
            "'https://example.com/a?id=n%3D7&w=a+b'",
            "-H 'Cookie: sid=1'",
            "-H 'X-Id: n=7'",
            "-k",
        ] {
            assert!(text.contains(want), "{want} missing from {text}");
        }
    }

    #[tokio::test]
    async fn perform_reports_copy_failure_and_stopped_worker() {
        let dir = TempDir::new();
        let (storage, app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, requests) = mpsc::channel(1);
        drop(requests);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_fails,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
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
        let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, requests) = mpsc::channel(1);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_fails,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };
        app.active_response = Some(response("body"));
        let effects = input::step(&mut app, key(KeyCode::Char('k'), KeyModifiers::CONTROL));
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
        let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let (results, mut messages) = mpsc::channel(4);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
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
        let saved = dir.http_files().into_values().collect::<String>();
        assert!(
            saved.contains("### New Request"),
            "Ctrl+N's new request was saved"
        );
    }

    #[tokio::test]
    async fn run_loop_stops_on_key_source_error() {
        let dir = TempDir::new();
        let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let (_results, mut messages) = mpsc::channel(1);
        let history = dir.history();
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &no_edit,
            capture_mouse: &mouse_ok,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let result = run(&mut terminal, &mut app, &shell, &mut messages, || {
            Err(io::Error::other("tty gone"))
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "tty gone");
    }

    /// A test terminal that counts how often the whole screen is cleared.
    struct CountingClears {
        screen: TestBackend,
        clears: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Backend for CountingClears {
        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
        {
            self.screen.draw(content)
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            self.screen.hide_cursor()
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            self.screen.show_cursor()
        }
        fn get_cursor_position(&mut self) -> io::Result<ratatui::layout::Position> {
            self.screen.get_cursor_position()
        }
        fn set_cursor_position<P: Into<ratatui::layout::Position>>(
            &mut self,
            position: P,
        ) -> io::Result<()> {
            self.screen.set_cursor_position(position)
        }
        fn clear(&mut self) -> io::Result<()> {
            self.screen.clear()
        }
        fn clear_region(&mut self, clear_type: ratatui::backend::ClearType) -> io::Result<()> {
            if clear_type == ratatui::backend::ClearType::All {
                self.clears.set(self.clears.get() + 1);
            }
            self.screen.clear_region(clear_type)
        }
        fn size(&self) -> io::Result<ratatui::layout::Size> {
            self.screen.size()
        }
        fn window_size(&mut self) -> io::Result<ratatui::backend::WindowSize> {
            self.screen.window_size()
        }
        fn flush(&mut self) -> io::Result<()> {
            self.screen.flush()
        }
    }

    #[tokio::test]
    async fn the_screen_is_drawn_whole_after_the_editor_had_it() {
        let dir = TempDir::new();
        let (storage, mut app, workspace) = open(&dir.path(), &dir.ws()).unwrap();
        let (worker, _requests) = mpsc::channel(1);
        let (_results, mut messages) = mpsc::channel(1);
        let history = dir.history();
        let edits = std::cell::RefCell::new(vec![]);
        let edit = |text: &str, extension: &str| {
            edits.borrow_mut().push(format!("{text}.{extension}"));
            Ok("edited".to_string())
        };
        let shell = Shell {
            storage: &storage,
            workspace: &workspace,
            history: &history,
            worker,
            copy: copy_ok,
            open: open_ok,
            edit: &edit,
            capture_mouse: &mouse_ok,
        };
        let clears = std::rc::Rc::new(std::cell::Cell::new(0));
        let backend = CountingClears {
            screen: TestBackend::new(80, 24),
            clears: clears.clone(),
        };
        let mut terminal = Terminal::new(backend).unwrap();
        app.focus = crate::app::Focus::BodyEditor;
        app.body_input = tui_textarea::TextArea::from(["before"]);
        let mut keys = vec![
            Some(UserInput::Key(key(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            ))),
            Some(UserInput::Key(key(KeyCode::F(6), KeyModifiers::NONE))),
        ];
        run(&mut terminal, &mut app, &shell, &mut messages, || {
            keys.pop()
                .ok_or_else(|| io::Error::other("the test ran out of keys before the app quit"))
        })
        .await
        .unwrap();

        assert_eq!(*edits.borrow(), ["before.txt"]);
        assert_eq!(app.body_input.lines(), ["edited"]);
        assert_eq!(
            clears.get(),
            1,
            "cleared after the edit only, not after Ctrl+C"
        );
    }

    /// A terminal that logs each flushed write as one entry, beside other steps.
    struct Logged<'l>(&'l std::cell::RefCell<Vec<String>>, Vec<u8>);

    impl io::Write for Logged<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.1.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            let written = String::from_utf8_lossy(&std::mem::take(&mut self.1)).into_owned();
            self.0.borrow_mut().push(written);
            Ok(())
        }
    }

    /// Runs [`handed_over`] with `raw_mode` failing for `refuse_raw`, logging every step.
    fn hand_over(
        modes: InputModes,
        refuse_raw: Option<bool>,
        program: Result<String, String>,
    ) -> (Result<String, String>, Vec<String>) {
        let log = std::cell::RefCell::new(vec![]);
        let mut out = Logged(&log, vec![]);
        let mut raw_mode = |on: bool| {
            log.borrow_mut().push(format!("raw {on}"));
            if refuse_raw == Some(on) {
                Err(io::Error::other("no tty"))
            } else {
                Ok(())
            }
        };
        let result = handed_over(&mut out, modes, &mut raw_mode, || {
            log.borrow_mut().push("editor".into());
            program
        });
        (result, log.into_inner())
    }

    // Escape codes the writer gets: on Windows crossterm turns mouse capture on and off
    // through the console API instead, and has no kitty key flags there (nor does the app
    // ask for them, as `supports_keyboard_enhancement` says no).
    #[cfg(not(windows))]
    #[test]
    fn the_editor_gets_the_terminal_as_a_shell_leaves_it_and_the_app_takes_it_back() {
        let (result, log) = hand_over(
            InputModes {
                kitty_keys: true,
                mouse: false,
            },
            None,
            Ok("t".into()),
        );
        assert_eq!(result, Ok("t".into()));
        assert_eq!(
            log,
            [
                "\x1b[<1u",
                "\x1b[?2004l",
                "\x1b[?1049l\x1b[?25h",
                "raw false",
                "editor",
                "raw true",
                "\x1b[?1049h\x1b[?25l",
                "\x1b[?2004h",
                "\x1b[>1u",
            ]
        );
    }

    #[test]
    fn the_editors_own_failure_is_passed_on_after_the_terminal_is_back() {
        let (result, log) = hand_over(
            InputModes {
                kitty_keys: false,
                mouse: false,
            },
            None,
            Err("vi".into()),
        );
        assert_eq!(result, Err("vi".into()));
        assert_eq!(log.last().map(String::as_str), Some("\x1b[?2004h"));
    }

    #[test]
    fn a_terminal_that_cannot_be_handed_over_runs_no_editor_and_is_taken_back() {
        let plain = InputModes {
            kitty_keys: false,
            mouse: false,
        };
        let (result, log) = hand_over(plain, Some(false), Ok("t".into()));
        assert_eq!(result, Err("hand the terminal over: no tty".into()));
        assert!(!log.contains(&"editor".to_string()), "{log:?}");
        assert_eq!(log.last().map(String::as_str), Some("\x1b[?2004h"));
    }

    #[test]
    fn a_terminal_that_cannot_be_taken_back_is_the_error() {
        let plain = InputModes {
            kitty_keys: false,
            mouse: false,
        };
        let (result, log) = hand_over(plain, Some(true), Ok("t".into()));
        assert_eq!(result, Err("take the terminal back: no tty".into()));
        assert_eq!(log.last().map(String::as_str), Some("raw true"));
    }

    #[test]
    fn user_input_keeps_keys_and_pastes() {
        let k = key(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(user_input(Event::Key(k), 0), Some(UserInput::Key(k)));
        assert_eq!(
            user_input(Event::Paste("a\nb".into()), 0),
            Some(UserInput::Paste("a\nb".into()))
        );
        assert_eq!(user_input(Event::FocusGained, 0), None);
        let released = KeyEvent::new_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            crossterm::event::KeyEventKind::Release,
        );
        assert_eq!(
            user_input(Event::Key(released), 0),
            None,
            "Windows reports releases"
        );
    }

    #[test]
    fn user_input_keeps_left_clicks_and_the_wheel_only() {
        let at = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 7,
                row: 3,
                modifiers: KeyModifiers::NONE,
            })
        };
        let mouse = |gesture| {
            Some(UserInput::Mouse(Mouse {
                gesture,
                at: Position::new(7, 3),
                ms: 42,
            }))
        };
        let left = MouseButton::Left;
        assert_eq!(
            user_input(at(MouseEventKind::Down(left)), 42),
            mouse(Gesture::Click)
        );
        assert_eq!(
            user_input(at(MouseEventKind::ScrollUp), 42),
            mouse(Gesture::ScrollUp)
        );
        assert_eq!(
            user_input(at(MouseEventKind::ScrollDown), 42),
            mouse(Gesture::ScrollDown)
        );
        for dropped in [
            MouseEventKind::Up(left),
            MouseEventKind::Drag(left),
            MouseEventKind::Moved,
            MouseEventKind::Down(MouseButton::Right),
            MouseEventKind::Down(MouseButton::Middle),
            MouseEventKind::ScrollLeft,
        ] {
            assert_eq!(user_input(at(dropped), 42), None, "{dropped:?}");
        }
    }

    // Escape codes the writer gets: on Windows crossterm turns mouse capture on and off
    // through the console API instead, and has no kitty key flags there (nor does the app
    // ask for them, as `supports_keyboard_enhancement` says no).
    #[cfg(not(windows))]
    #[test]
    fn the_mouse_is_taken_and_let_go_and_recorded_only_when_the_terminal_took_it() {
        let mouse = AtomicBool::new(false);
        let mut out = Vec::new();
        capture_mouse(&mut out, &mouse, true).unwrap();
        let mut want = Vec::new();
        execute!(want, EnableMouseCapture).unwrap();
        assert_eq!(out, want);
        assert!(mouse.load(Ordering::Relaxed));
        let mut out = Vec::new();
        capture_mouse(&mut out, &mouse, false).unwrap();
        let mut want = Vec::new();
        execute!(want, DisableMouseCapture).unwrap();
        assert_eq!(out, want);
        assert!(!mouse.load(Ordering::Relaxed));
        assert_eq!(
            capture_mouse(&mut Refusing(0), &mouse, true),
            Err("turn on mouse capture: terminal closed".into())
        );
        assert!(!mouse.load(Ordering::Relaxed), "not taken, so still off");
        mouse.store(true, Ordering::Relaxed);
        assert_eq!(
            capture_mouse(&mut Refusing(0), &mouse, false),
            Err("turn off mouse capture: terminal closed".into())
        );
        assert!(mouse.load(Ordering::Relaxed), "not taken, so still on");
    }

    // Escape codes the writer gets: on Windows crossterm turns mouse capture on and off
    // through the console API instead, and has no kitty key flags there (nor does the app
    // ask for them, as `supports_keyboard_enhancement` says no).
    #[cfg(not(windows))]
    #[test]
    fn mouse_capture_goes_on_last_and_comes_off_first() {
        let both = InputModes {
            kitty_keys: true,
            mouse: true,
        };
        let mut out = Vec::new();
        enable_input_modes(&mut out, both).unwrap();
        let on = out.len();
        let mut capture = Vec::new();
        execute!(capture, EnableMouseCapture).unwrap();
        assert!(out.ends_with(&capture));
        disable_input_modes(&mut out, both).unwrap();
        let mut release = Vec::new();
        execute!(release, DisableMouseCapture).unwrap();
        assert!(out[on..].starts_with(&release));
        assert!(out.ends_with(b"\x1b[<1u\x1b[?2004l"));
        let refused = disable_input_modes(&mut Refusing(0), both).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "turn off mouse capture: terminal closed"
        );
        let refused = enable_input_modes(&mut Refusing(on - capture.len()), both).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "turn on mouse capture: terminal closed"
        );
    }

    #[test]
    fn input_modes_are_turned_on_and_off_with_the_terminal_codes() {
        let plain = InputModes {
            kitty_keys: false,
            mouse: false,
        };
        let mut out = Vec::new();
        enable_input_modes(&mut out, plain).unwrap();
        disable_input_modes(&mut out, plain).unwrap();
        assert_eq!(out, b"\x1b[?2004h\x1b[?2004l");
    }

    // Escape codes the writer gets: on Windows crossterm turns mouse capture on and off
    // through the console API instead, and has no kitty key flags there (nor does the app
    // ask for them, as `supports_keyboard_enhancement` says no).
    #[cfg(not(windows))]
    #[test]
    fn kitty_keys_go_on_after_paste_and_come_off_before_it() {
        let kitty = InputModes {
            kitty_keys: true,
            mouse: false,
        };
        let mut out = Vec::new();
        enable_input_modes(&mut out, kitty).unwrap();
        disable_input_modes(&mut out, kitty).unwrap();
        assert_eq!(out, b"\x1b[?2004h\x1b[>1u\x1b[<1u\x1b[?2004l");
    }

    /// A terminal that takes `allowed` bytes and refuses any more.
    #[cfg(not(windows))]
    struct Refusing(usize);

    #[cfg(not(windows))]
    impl io::Write for Refusing {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.0.checked_sub(buf.len()) {
                Some(left) => {
                    self.0 = left;
                    Ok(buf.len())
                }
                None => Err(io::Error::other("terminal closed")),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A terminal that refuses only the kitty flags' pop.
    #[cfg(not(windows))]
    #[derive(Default)]
    struct RefusingPop(Vec<u8>);

    #[cfg(not(windows))]
    impl io::Write for RefusingPop {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.ends_with(b"<1u") {
                return Err(io::Error::other("pop refused"));
            }
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // Escape codes the writer gets: on Windows crossterm turns mouse capture on and off
    // through the console API instead, and has no kitty key flags there (nor does the app
    // ask for them, as `supports_keyboard_enhancement` says no).
    #[cfg(not(windows))]
    #[test]
    fn a_refused_pop_still_turns_bracketed_paste_off() {
        let mut out = RefusingPop::default();
        let refused = disable_input_modes(
            &mut out,
            InputModes {
                kitty_keys: true,
                mouse: false,
            },
        );
        assert_eq!(
            refused.unwrap_err().to_string(),
            "turn off kitty key reporting: pop refused"
        );
        assert_eq!(out.0, b"\x1b[?2004l");
    }

    // Escape codes the writer gets: on Windows crossterm turns mouse capture on and off
    // through the console API instead, and has no kitty key flags there (nor does the app
    // ask for them, as `supports_keyboard_enhancement` says no).
    #[cfg(not(windows))]
    #[test]
    fn a_terminal_that_refuses_a_mode_is_an_error_naming_it() {
        let kitty = InputModes {
            kitty_keys: true,
            mouse: false,
        };
        let paste_on = "\x1b[?2004h".len();
        let kitty_off = "\x1b[<1u".len();
        let cases = [
            (
                enable_input_modes(&mut Refusing(0), kitty),
                "turn on bracketed paste",
            ),
            (
                enable_input_modes(&mut Refusing(paste_on), kitty),
                "turn on kitty key reporting",
            ),
            (
                disable_input_modes(&mut Refusing(0), kitty),
                "turn off kitty key reporting",
            ),
            (
                disable_input_modes(&mut Refusing(kitty_off), kitty),
                "turn off bracketed paste",
            ),
        ];
        for (result, want) in cases {
            assert_eq!(
                result.unwrap_err().to_string(),
                format!("{want}: terminal closed")
            );
        }
    }

    #[test]
    fn an_input_mode_error_names_the_change_and_keeps_its_cause() {
        let e = InputModeError {
            action: "turn on",
            mode: PASTE,
            source: io::Error::other("not a tty"),
        };
        assert_eq!(e.to_string(), "turn on bracketed paste: not a tty");
        assert_eq!(e.source().unwrap().to_string(), "not a tty");
    }

    fn echo(req: ApiRequest, _env: Option<Environment>, _jar: CookieJar, _tap: Tap) -> Execution {
        Box::pin(async move {
            if req.url.contains("fail") {
                Err("refused".to_string())
            } else {
                Ok(response(&req.id))
            }
        })
    }

    /// A socket that answers each message with itself and ends when told to close, or as
    /// closed by the server when its commands are dropped; one to a `fail` URL never opens.
    #[tokio::test]
    async fn a_stop_reaches_only_the_send_it_was_for() {
        let (results, _ui) = mpsc::channel(8);
        let mut streams = Streams::default();
        let request = sample_request("s");
        let _first = streams.tap(&results, &request, Scope::default());
        let mut second = streams.tap(&results, &request, Scope::default());
        let mut stop = second.stop.take().unwrap();
        streams.stop("s", 1);
        assert!(stop.try_recv().is_err(), "the first send's stop");
        streams.stop("s", 2);
        assert_eq!(stop.try_recv(), Ok(stream::Ending::Stopped));
    }

    #[tokio::test]
    async fn the_worker_passes_a_streams_news_on_and_stops_it_when_asked() {
        let pieces = &["data: 1\n", "data: 2\n"];
        let endless = Duration::from_secs(30);
        let url = crate::test_support::trickling("text/event-stream", pieces, endless).await;
        let (to_worker, requests) = mpsc::channel(8);
        let (results, mut from_worker) = mpsc::channel(64);
        let execute = http_executor(Arc::new(HttpManager::new().unwrap()), None);
        let worker = tokio::spawn(run_worker(requests, results, execute, parrot));
        let mut request = sample_request("s");
        request.url = url;
        request.response_handlers = vec![crate::models::Handler::Script(
            "response.body.onEachLine(() => {});".into(),
        )];
        let send = WorkMessage::RunRequest(
            Box::new(request),
            None,
            CookieJar::default(),
            Default::default(),
        );
        to_worker.send(send).await.unwrap();
        let mut lines = vec![];
        let completed = crate::test_support::within(async {
            while let Some(message) = from_worker.recv().await {
                match message {
                    UiMessage::Live {
                        id,
                        serial,
                        news: LiveNews::Stream(Streamed::Line(line)),
                    } => {
                        lines.push(line.text);
                        if lines.len() == 2 {
                            // A send that isn't the latest is not stopped.
                            let stale = WorkMessage::StopStream {
                                id: id.clone(),
                                serial: serial + 1,
                            };
                            to_worker.send(stale).await.unwrap();
                            to_worker
                                .send(WorkMessage::StopStream { id, serial })
                                .await
                                .unwrap();
                        }
                    }
                    UiMessage::RequestCompleted(_, result) => return result,
                    _ => {}
                }
            }
            panic!("the worker stopped first");
        })
        .await
        .unwrap();
        assert_eq!(lines, ["data: 1", "data: 2"]);
        let record = completed.stream.unwrap();
        assert_eq!(record.ending, stream::Ending::Stopped);
        drop(to_worker);
        worker.await.unwrap();
    }

    fn parrot(
        req: ApiRequest,
        _env: Option<Environment>,
        mut commands: mpsc::Receiver<Command>,
        seen: mpsc::Sender<Happened>,
    ) -> SocketRun {
        use crate::live_socket::Handshake;
        use crate::websocket::{Direction, Message};
        Box::pin(async move {
            if req.url.contains("fail") {
                return Ending::Failed("refused".into());
            }
            let handshake = Handshake {
                url: req.url.clone(),
                status: 101,
                headers: vec![],
            };
            seen.send(Happened::Opened(handshake)).await.unwrap();
            while let Some(command) = commands.recv().await {
                let text = match command {
                    Command::Send(text) => text,
                    Command::Close => return Ending::ByYou,
                };
                let back = Message::new(Direction::Received, text);
                seen.send(Happened::Message(back)).await.unwrap();
            }
            Ending::ByServer {
                code: None,
                reason: "dropped".into(),
            }
        })
    }

    #[tokio::test]
    async fn the_worker_holds_each_socket_and_passes_on_its_commands_and_news() {
        use crate::live_socket::Handshake;
        use crate::websocket::{Direction, Message};
        let (to_worker, requests) = mpsc::channel(8);
        let (results, mut from_worker) = mpsc::channel(16);
        let worker = tokio::spawn(run_worker(requests, results, echo, parrot));
        let open = |serial, url: &str| {
            let mut request = sample_request("a");
            request.url = url.into();
            WorkMessage::OpenSocket {
                serial,
                request: Box::new(request),
                env: None,
            }
        };
        let command = |serial, command| WorkMessage::SocketCommand {
            id: "a".into(),
            serial,
            command,
        };
        let say = |text: &str| Command::Send(text.into());
        for message in [
            open(1, "ws://h/"),
            command(1, say("hi")),
            // An earlier send's command, or one to a request with no socket, goes nowhere.
            command(9, say("stale")),
            // Sending again drops the first socket's commands, which ends it.
            open(2, "ws://h/"),
            command(2, Command::Close),
            open(3, "ws://fail/"),
        ] {
            to_worker.send(message).await.unwrap();
        }
        drop(to_worker);
        worker.await.unwrap();

        let mut news: HashMap<u64, Vec<Happened>> = HashMap::new();
        while let Some(message) = from_worker.recv().await {
            let UiMessage::Live {
                id,
                serial,
                news: LiveNews::Socket(happened),
            } = message
            else {
                panic!("only sockets were opened");
            };
            assert_eq!(id, "a");
            news.entry(serial).or_default().push(happened);
        }
        let opened = Happened::Opened(Handshake {
            url: "ws://h/".into(),
            status: 101,
            headers: vec![],
        });
        let back = Happened::Message(Message::new(Direction::Received, "hi"));
        let dropped = Happened::Ended(Ending::ByServer {
            code: None,
            reason: "dropped".into(),
        });
        assert_eq!(news[&1], [opened.clone(), back, dropped]);
        assert_eq!(news[&2], [opened, Happened::Ended(Ending::ByYou)]);
        let refused = Happened::Ended(Ending::Failed("refused".into()));
        assert_eq!(news[&3], [refused]);
    }

    #[tokio::test]
    async fn worker_reports_start_and_result_for_each_request() {
        let (to_worker, requests) = mpsc::channel(4);
        let (results, mut from_worker) = mpsc::channel(8);
        let worker = tokio::spawn(run_worker(requests, results, echo, parrot));

        let mut failing = sample_request("b");
        failing.url = "http://fail".into();
        for req in [sample_request("a"), failing] {
            to_worker
                .send(WorkMessage::RunRequest(
                    Box::new(req),
                    None,
                    CookieJar::default(),
                    Default::default(),
                ))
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
                UiMessage::HandlersRan(..)
                | UiMessage::PreRequestRan(..)
                | UiMessage::Agent(_)
                | UiMessage::SignIn(_)
                | UiMessage::Live { .. } => panic!("only requests were sent"),
            }
        }
        assert_eq!(started, ["a", "b"]);
        assert_eq!(completed["a"], Ok("a".to_string()));
        assert_eq!(completed["b"], Err("refused".to_string()));
    }

    #[tokio::test]
    async fn only_an_executor_with_a_ui_asks_for_a_sign_in() {
        let config = serde_json::json!({
            "Type": "OAuth2", "Grant Type": "Authorization Code", "Client ID": "app",
            "Auth URL": "https://idp/auth", "Token URL": "https://idp/token",
        });
        let env = Environment {
            client_certificate: None,
            structured: Default::default(),
            id: "dev".into(),
            name: "dev".into(),
            variables: vec![],
            accept_invalid_certs: false,
            auth: [("api".to_string(), config.as_object().unwrap().clone())].into(),
        };
        let mut request = sample_request("r1");
        let header = "Bearer {{$auth.token(\"api\")}}".to_string();
        request.headers.insert("Authorization".into(), header);
        for (asks, why) in [
            (true, "the sign-in was cancelled"),
            (false, "send the request from the app to sign in"),
        ] {
            let http = Arc::new(HttpManager::new().unwrap());
            let (ui, mut heard) = mpsc::channel(4);
            let send = http_executor(http, asks.then_some(ui));
            let sent = send(
                request.clone(),
                Some(env.clone()),
                CookieJar::default(),
                Tap::default(),
            );
            let sent = tokio::time::timeout(Duration::from_secs(10), async {
                // Dropping the ask is what cancelling does.
                let cancel = async {
                    while heard.recv().await.is_some() {}
                    std::future::pending::<()>().await
                };
                tokio::select! {
                    sent = sent => sent,
                    () = cancel => unreachable!("it never ends"),
                }
            });
            let failed = sent.await.unwrap().unwrap_err();
            assert!(failed.ends_with(why), "{failed}");
        }
    }

    #[tokio::test]
    async fn worker_runs_handlers_and_reports_what_they_did() {
        let (to_worker, requests) = mpsc::channel(4);
        let (results, mut from_worker) = mpsc::channel(8);
        let worker = tokio::spawn(run_worker(requests, results, echo, parrot));
        to_worker
            .send(WorkMessage::RunHandlers {
                id: "a".into(),
                handlers: vec![crate::models::Handler::Script(
                    "client.global.set('body', response.body)".into(),
                )],
                response: Box::new(response("a")),
                scope: Scope::default(),
            })
            .await
            .unwrap();
        drop(to_worker);
        worker.await.unwrap();
        let Some(UiMessage::HandlersRan(id, outcome)) = from_worker.recv().await else {
            panic!("no outcome");
        };
        assert_eq!(id, "a");
        assert_eq!(
            outcome.changes,
            [handler::GlobalChange::Set {
                name: "body".into(),
                value: "a".into()
            }]
        );
    }

    #[tokio::test]
    async fn worker_runs_pre_request_scripts_and_hands_back_the_request() {
        let (to_worker, requests) = mpsc::channel(4);
        let (results, mut from_worker) = mpsc::channel(8);
        let worker = tokio::spawn(run_worker(requests, results, echo, parrot));
        let mut request = sample_request("a");
        request.pre_request = vec![crate::models::Handler::Script(
            "request.variables.set('v', request.url.getRaw())".into(),
        )];
        let seen = prerequest::seen(&request, &|t| t.to_string(), None, 0);
        let pending = crate::app::Pending {
            request: Box::new(request.clone()),
            env: None,
            purpose: crate::app::Purpose::Send,
            at: 0,
            in_block: false,
            written: Box::new(request),
        };
        to_worker
            .send(WorkMessage::PreRequest {
                pending,
                seen: Box::new(seen),
                globals: BTreeMap::new(),
            })
            .await
            .unwrap();
        drop(to_worker);
        worker.await.unwrap();
        let Some(UiMessage::PreRequestRan(pending, Ok(outcome))) = from_worker.recv().await else {
            panic!("no outcome");
        };
        assert_eq!(pending.request.id, "a");
        assert_eq!(outcome.variables["v"], pending.request.url);
    }

    #[tokio::test]
    async fn the_worker_reads_filled_body_files_in_before_the_scripts_run() {
        let path = std::env::temp_dir().join(format!("reqtuitui-filled-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, "{\"to\": \"{{who}}\"}").unwrap();
        let path = path.to_str().unwrap().to_string();
        let pending = |body: String| {
            let mut request = sample_request("a");
            request.body.content = Some(format!("a\n{body}\nz"));
            crate::app::Pending {
                request: Box::new(request.clone()),
                env: None,
                purpose: crate::app::Purpose::Send,
                at: 0,
                in_block: false,
                written: Box::new(request),
            }
        };
        let seen = || prerequest::seen(&sample_request("a"), &|t| t.to_string(), None, 0);
        let (read, outcome) =
            read_then_run(pending(format!("<@ {path}")), seen(), BTreeMap::new()).await;
        assert_eq!(
            read.request.body.content.unwrap(),
            "a\n{\"to\": \"{{who}}\"}\nz"
        );
        assert_eq!(outcome, Ok(prerequest::Outcome::none()));
        let raw = format!("< {path}");
        let (kept, _) = read_then_run(pending(raw.clone()), seen(), BTreeMap::new()).await;
        assert_eq!(
            kept.request.body.content.unwrap(),
            format!("a\n{raw}\nz"),
            "raw files go to the engine"
        );
        std::fs::remove_file(&path).unwrap();
        let (_, gone) = read_then_run(pending(format!("<@ {path}")), seen(), BTreeMap::new()).await;
        let gone = gone.unwrap_err();
        assert!(
            gone.starts_with(&format!("body file \"{path}\": ")),
            "{gone}"
        );
    }

    #[tokio::test]
    async fn a_request_without_pre_request_scripts_runs_none() {
        let seen = prerequest::seen(&sample_request("a"), &|t| t.to_string(), None, 0);
        let none = run_scripts(vec![], seen, BTreeMap::new()).await;
        assert_eq!(none, prerequest::Outcome::none());
        let ran = run_pre_request(
            &sample_request("a"),
            0,
            &BTreeMap::new(),
            &|_| Err(String::new()),
            None,
        )
        .await;
        assert_eq!(ran, prerequest::Outcome::none(), "no scripts, nothing run");
    }

    #[tokio::test]
    async fn a_pre_request_script_sees_in_place_variables_substituted() {
        let mut request = sample_request("a");
        request.url = "{{host}}/{{who}}".into();
        request.in_place = vec![("host".into(), "http://file".into())];
        request.pre_request = vec![crate::models::Handler::Script(
            "request.variables.set('seen', request.url.tryGetSubstituted())".into(),
        )];
        let globals = BTreeMap::from([("who".to_string(), "global".into())]);
        let ran = run_pre_request(&request, 0, &globals, &|_| Err(String::new()), None).await;
        assert_eq!(ran.variables["seen"], "http://file/global");
    }

    #[tokio::test]
    async fn worker_stops_once_the_ui_is_gone() {
        let (to_worker, requests) = mpsc::channel(1);
        let (results, from_worker) = mpsc::channel(1);
        drop(from_worker);
        let worker = tokio::spawn(run_worker(requests, results, echo, parrot));

        to_worker
            .send(WorkMessage::RunRequest(
                Box::new(sample_request("a")),
                None,
                CookieJar::default(),
                Default::default(),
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
        let execute = http_executor(Arc::new(HttpManager::new().unwrap()), None);
        let mut req = sample_request("x");
        req.url = "http://127.0.0.1:1/".into(); // nothing listens on port 1
        assert!(
            execute(req, None, CookieJar::default(), Tap::default())
                .await
                .is_err()
        );
    }
}
