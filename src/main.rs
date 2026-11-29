mod app;
mod engine;
mod errors;
mod formatter;
mod importer;
mod input;
mod models;
mod parser;
mod response_viewer;
mod shell;
mod storage;
mod ui;
mod vim;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, KeyEvent};
use tokio::sync::mpsc;

use crate::app::{UiMessage, WorkMessage};
use crate::engine::HttpManager;
use crate::shell::Shell;

const DB_PATH: &str = ".reqtuitui_db";

/// How long to wait for a key before redrawing and checking for finished requests.
const TICK: Duration = Duration::from_millis(50);

/// Runs the app and, on failure, prints the error with its full cause chain on stderr and
/// exits non-zero. Returning the error from `main` instead would print its `Debug` form,
/// which buries the message in struct fields.
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("reqtuitui: {}", errors::chain(e.as_ref()));
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (storage, mut app) = shell::open(DB_PATH)?;

    let (to_worker, worker_requests) = mpsc::channel::<WorkMessage>(100);
    let (worker_results, mut from_worker) = mpsc::channel::<UiMessage>(100);
    let executor = shell::http_executor(Arc::new(HttpManager::new()?));
    tokio::spawn(shell::run_worker(worker_requests, worker_results, executor));

    let shell = Shell {
        storage: &storage,
        worker: to_worker,
        copy: copy_to_clipboard,
    };

    // Panics if the terminal can't be set up; also restores the terminal on any later panic.
    let mut terminal = ratatui::init();
    let result = shell::run(&mut terminal, &mut app, &shell, &mut from_worker, read_key).await;
    ratatui::restore();
    result
}

/// The next key press, or `None` if there was none within one tick or the event wasn't a key.
fn read_key() -> io::Result<Option<KeyEvent>> {
    event::poll(TICK)
        .and_then(|ready| ready.then(event::read).transpose())
        .map(|event| event.and_then(shell::key_event))
}

fn copy_to_clipboard(text: String) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text))
        .map_err(|e| e.to_string())
}
