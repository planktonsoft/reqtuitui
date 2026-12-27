mod app;
mod auth;
mod block_run;
mod body_files;
mod body_text;
mod client_cert;
mod config;
mod cookies;
mod curl_export;
mod digest;
mod directives;
mod dynamic;
mod engine;
mod env_file;
mod errors;
mod export;
mod export_cli;
mod external_editor;
mod formatter;
mod globals;
mod graphql;
mod handler;
mod headers;
mod history;
mod history_store;
mod http_file;
mod import_cli;
mod importer;
mod in_place;
mod input;
mod json_filter;
mod json_tree;
mod key_check;
mod key_events;
mod keymap;
mod keys_cli;
mod line_search;
mod list;
mod list_cli;
mod live_socket;
mod live_stream;
mod load;
mod load_cli;
mod mcp;
mod mcp_cli;
mod models;
mod mouse;
mod oauth;
mod oha_export;
mod openapi;
mod parser;
mod postman;
mod prerequest;
mod query;
mod remote;
mod remote_cli;
mod remote_serve;
mod remote_socket;
mod request_paths;
mod response_viewer;
mod reuse;
mod run;
mod run_cli;
mod save_name;
mod save_response;
mod save_to;
mod send;
mod send_cli;
mod sent_url;
mod shell;
#[cfg(test)]
mod skill_docs;
mod storage;
mod stream;
#[cfg(test)]
mod test_support;
mod theme;
mod tree_search;
mod ui;
mod user_keys;
mod variables;
mod vim;
mod vim_edit;
mod websocket;
mod websocket_client;
#[cfg(windows)]
mod windows;
mod workspace;
mod workspace_dir;

use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event;
use tokio::sync::mpsc;

use crate::app::{UiMessage, WorkMessage};
use crate::input::UserInput;
use crate::shell::Shell;

const DB_PATH: &str = ".reqtuitui_db";
/// Requests are the `.http` files in this folder of the directory the app is started in,
/// so other `.http` files in a project (fixtures, docs) stay out of the sidebar.
pub(crate) const WORKSPACE_ROOT: &str = "http";

/// How long to wait for a key before redrawing and checking for finished requests.
const TICK: Duration = Duration::from_millis(50);

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = subcommand(&args).await {
        return code;
    }
    errors::exit_code(run().await, &mut io::stderr())
}

/// The exit status of the command `args` name, if it is one that runs without the terminal
/// UI: `run` sends requests for CI, `send` sends one and prints its response, `export`
/// prints one as an oha command, `load` sends one at a fixed rate and reports, `mcp` serves
/// `list` and `send` to a coding agent, `remote` lets one drive an open window, `list`
/// lists the requests and environments for a person or agent choosing what to send,
/// `import` imports a Postman collection or an OpenAPI description into ./http, `keys`
/// checks which keys the terminal sends, `--version` prints which release this is.
async fn subcommand(args: &[String]) -> Option<ExitCode> {
    let (first, rest) = args.split_first()?;
    match first.as_str() {
        "run" => Some(run_cli::main(rest).await),
        "send" => Some(send_cli::main(rest).await),
        "export" => Some(export_cli::main(rest).await),
        "load" => Some(load_cli::main(rest).await),
        _ => agent_subcommand(first, rest).await,
    }
}

/// The exit status of the command `first` names, if it is one for coding agents or one
/// that sends nothing.
async fn agent_subcommand(first: &str, rest: &[String]) -> Option<ExitCode> {
    match first {
        "mcp" => Some(mcp_cli::main(rest).await),
        "remote" => Some(remote_cli::main(rest).await),
        _ => offline_subcommand(first, rest),
    }
}

/// The exit status of the command `first` names, if it is one that sends nothing.
fn offline_subcommand(first: &str, rest: &[String]) -> Option<ExitCode> {
    let places = import_cli::Places {
        root: Path::new(WORKSPACE_ROOT),
        db: Path::new(DB_PATH),
    };
    match first {
        "list" => Some(list_cli::main(rest)),
        "import" => Some(import_cli::main(rest, &places)),
        "keys" => Some(keys_cli::main(rest)),
        "-V" | "--version" => Some(errors::exit_code(
            print_version(&mut io::stdout()),
            &mut io::stderr(),
        )),
        _ => None,
    }
}

/// Prints the program's name and version to `out`, as Cargo and most commands do.
fn print_version(out: &mut impl io::Write) -> Result<(), Box<dyn std::error::Error>> {
    writeln!(out, "reqtuitui {}", env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("write the version: {e}").into())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let started = shell::start(shell::Places {
        db: DB_PATH.to_string(),
        root: std::path::PathBuf::from(WORKSPACE_ROOT),
        project: std::env::current_dir(),
        data: dirs::data_dir(),
        config: dirs::config_dir().map(|dir| dir.join(config::FOLDER)),
    })?;
    let (storage, mut app, workspace, http) = (
        started.storage,
        started.app,
        started.workspace,
        started.http,
    );

    let (to_worker, worker_requests) = mpsc::channel::<WorkMessage>(100);
    let (worker_results, mut from_worker) = mpsc::channel::<UiMessage>(100);
    let executor = shell::http_executor(Arc::clone(&http));
    listen_for_agents(worker_results.clone(), executor.clone());
    let sockets = shell::http_sockets(http);
    tokio::spawn(shell::run_worker(
        worker_requests,
        worker_results,
        executor,
        sockets,
    ));

    // Panics if the terminal can't be set up; also restores the terminal on any later panic.
    let mut terminal = ratatui::init();
    // The probe asks the terminal and waits for its answer. One that never answers doesn't
    // speak the kitty protocol either, so that error means "no", and F5 still sends.
    let kitty_keys = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    let modes = LiveModes {
        kitty_keys,
        mouse: Arc::new(AtomicBool::new(app.mouse)),
    };
    let for_editor = modes.clone();
    let edit = move |text: &str, extension: &str| edit_in_editor(for_editor.now(), text, extension);
    let capture_mouse = |on: bool| shell::capture_mouse(&mut io::stdout(), &modes.mouse, on);
    let shell = Shell {
        storage: &storage,
        workspace: &workspace,
        history: &started.history,
        worker: to_worker,
        copy: copy_to_clipboard,
        edit: &edit,
        capture_mouse: &capture_mouse,
    };

    let result = run_with_input_modes(
        &mut terminal,
        &mut app,
        &shell,
        &mut from_worker,
        modes.clone(),
    )
    .await;
    ratatui::restore();
    result
}

/// Has the window listen for agents driving it from outside (`reqtuitui remote`), telling
/// it on `ui` what they ask and send with `execute`. A window that can't listen still
/// works, and its status line says why agents can't reach it.
#[cfg(any(unix, windows))]
fn listen_for_agents(ui: mpsc::Sender<UiMessage>, execute: impl remote_serve::Executor) {
    let project = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(|e| format!("find the current directory: {e}"));
    let place = project
        .clone()
        .and_then(|project| remote_cli::place_for(&project));
    let root = project.unwrap_or_default().join(WORKSPACE_ROOT);
    let root = root.canonicalize().unwrap_or(root);
    let window = remote_serve::Window { ui, root, execute };
    tokio::spawn(remote_serve::listen(place, window));
}

/// No window listens for agents on this platform yet.
#[cfg(not(any(unix, windows)))]
fn listen_for_agents(_ui: mpsc::Sender<UiMessage>, _execute: impl remote_serve::Executor) {}

/// The input modes as they are now: the mouse can be turned on and off while the app runs,
/// and what the editor, the exit and a panic turn off must be what is on at the time.
#[derive(Clone)]
struct LiveModes {
    kitty_keys: bool,
    mouse: Arc<AtomicBool>,
}

impl LiveModes {
    fn now(&self) -> shell::InputModes {
        shell::InputModes {
            kitty_keys: self.kitty_keys,
            mouse: self.mouse.load(Ordering::Relaxed),
        }
    }
}

/// `text` as edited in the user's editor, which gets the terminal while it runs. The editor
/// is looked up first, so a missing one is reported without the screen flashing.
fn edit_in_editor(modes: shell::InputModes, text: &str, extension: &str) -> Result<String, String> {
    let editor = external_editor::command(|name| std::env::var(name).ok())?;
    shell::handed_over(&mut io::stdout(), modes, &mut set_raw_mode, || {
        external_editor::edit(text, extension, &editor, &std::env::temp_dir(), |command| {
            command.status()
        })
    })
}

/// Turns the terminal's raw mode on or off.
fn set_raw_mode(on: bool) -> io::Result<()> {
    if on {
        crossterm::terminal::enable_raw_mode()
    } else {
        crossterm::terminal::disable_raw_mode()
    }
}

/// Runs the app with its input modes on, turning them off again even when the run fails; a
/// run error is the one reported.
async fn run_with_input_modes(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut app::App<'_>,
    shell: &Shell<'_>,
    from_worker: &mut mpsc::Receiver<UiMessage>,
    modes: LiveModes,
) -> Result<(), Box<dyn std::error::Error>> {
    turn_off_input_modes_on_panic(modes.clone());
    shell::enable_input_modes(&mut io::stdout(), modes.now())?;
    let started = Instant::now();
    let ran = shell::run(terminal, app, shell, from_worker, || read_input(started)).await;
    ran.and(shell::disable_input_modes(&mut io::stdout(), modes.now()).map_err(Into::into))
}

/// Makes a panic turn the input modes off before the panic hook already set runs, which is
/// `ratatui::init`'s: it restores the rest of the terminal.
fn turn_off_input_modes_on_panic(modes: LiveModes) {
    let restore = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Already panicking: if the terminal will not take this, nothing is left to try.
        shell::disable_input_modes(&mut io::stdout(), modes.now()).ok();
        restore(info);
    }));
}

/// The next key press, paste, click or scroll, timed from `started`, or `None` if there was
/// none within one tick or the event was none of these.
fn read_input(started: Instant) -> io::Result<Option<UserInput>> {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    event::poll(TICK)
        .and_then(|ready| ready.then(event::read).transpose())
        .map(|event| event.and_then(|event| shell::user_input(event, ms)))
}

fn copy_to_clipboard(text: String) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map_err(|e| format!("system clipboard: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn list_reads_the_folder_the_app_keeps_requests_in() {
        assert_eq!(list::DEFAULT_PATH, WORKSPACE_ROOT);
    }

    #[tokio::test]
    async fn run_send_and_import_are_commands_and_anything_else_starts_the_app() {
        assert_eq!(
            subcommand(&words(&["run", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["send", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["export", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["load", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["mcp", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["remote", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["list", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["import", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        assert_eq!(
            subcommand(&words(&["keys", "--help"])).await,
            Some(ExitCode::SUCCESS)
        );
        for flag in ["-V", "--version"] {
            assert_eq!(subcommand(&words(&[flag])).await, Some(ExitCode::SUCCESS));
        }
        assert_eq!(subcommand(&words(&[])).await, None);
        assert_eq!(subcommand(&words(&["runner"])).await, None);
    }

    #[test]
    fn the_version_is_the_name_and_the_packages_version_on_one_line() {
        let mut out = vec![];
        print_version(&mut out).unwrap();
        let expected = concat!("reqtuitui ", env!("CARGO_PKG_VERSION"), "\n");
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }

    #[test]
    fn a_version_that_cannot_be_written_is_an_error_naming_the_operation() {
        let mut full: &mut [u8] = &mut [];
        let error = print_version(&mut full).unwrap_err().to_string();
        assert!(error.starts_with("write the version: "), "{error}");
    }
}
